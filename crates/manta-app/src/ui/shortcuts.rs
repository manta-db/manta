//! App keyboard shortcuts: the actions, their key bindings, and which chords stay app-wide
//! while an agent terminal has focus.
//!
//! The shell's root element carries the [`WORKSPACE`] key context and the terminal the
//! [`TERMINAL`] one. GPUI resolves key bindings before any element's `on_key_down`, so a chord
//! bound in [`WORKSPACE`] would never reach the terminal. Chords that terminals, readline or
//! tmux use (Ctrl+K/N/O/B, Esc) are therefore bound in `Workspace && !Terminal` and fall
//! through to the terminal when it has focus; only the Ctrl+Shift chords of
//! [`allowed_in_terminal`] are bound in plain [`WORKSPACE`]. Ctrl+Shift+C/V are not bound at
//! all, so they stay the terminal's copy and paste.

use gpui_kit::{App, InteractiveElement, KeyBinding, Keystroke};

gpui_kit::actions!(
    manta,
    [
        /// Opens the command palette (Ctrl+K, Ctrl+Shift+P).
        OpenPalette,
        /// Opens the palette filtered to tables (Ctrl+O).
        OpenTable,
        /// Opens an empty Query tab in the active database (Ctrl+N).
        NewQuery,
        /// Shows the approvals (Ctrl+Shift+A).
        OpenApprovals,
        /// Opens the Export dialog for the active Table or Query tab (Ctrl+Shift+X, Cmd+Shift+X on macOS).
        ExportData,
        /// Opens the Import file picker for the active database (Ctrl+Shift+I, Cmd+Shift+I on macOS).
        ImportFile,
        /// Opens the ER Diagram tab for the active database (Ctrl+Shift+D, Cmd+Shift+D on macOS).
        OpenErDiagram,
        /// Refreshes the active ER Diagram tab (Ctrl+R, Cmd+R on macOS).
        RefreshErDiagram,
        /// Opens the Compare & Sync tab for the active database (Ctrl+Shift+Y, Cmd+Shift+Y on macOS).
        OpenCompareSync,
        /// Collapses or reopens the unified Explorer sidebar (Ctrl+B).
        ToggleExplorer,
        /// Opens or closes the unified right dock (Ctrl+Shift+B).
        ToggleRightDock,
        /// Opens the Connection Hub view (Palette / Switcher).
        OpenConnectionHub,
        /// Toggles compact grid density (Palette / Toolbar menu).
        ToggleCompactDensity,
        /// Opens the Settings dialog (Ctrl+,, Cmd+, on macOS).
        OpenSettings,
        /// Opens the Keyboard Shortcuts reference dialog (Ctrl+/, Cmd+/ on macOS).
        OpenShortcuts,
        /// Closes the palette or the "+" menu (Esc).
        CloseOverlay,
        /// Moves a list highlight up (palette, "+" menu).
        SelectPrev,
        /// Moves a list highlight down (palette, "+" menu).
        SelectNext,
        /// Runs the highlighted entry (palette, "+" menu).
        ConfirmSelection,
        /// Saves the Query tab's text as a saved query (Ctrl+S, Cmd+S on macOS).
        SaveQuery,
        /// Writes the Query tab's text to a `.sql` file it then saves to (Save ▾ menu).
        SaveQueryToFile,
        /// Opens a `.sql` file in a Query tab (Save ▾ menu).
        OpenSqlFile,
        /// Runs the selection or statement at cursor in the Query tab (Ctrl+Enter, Cmd+Enter on macOS).
        RunQuery,
        /// Runs every statement in the Query tab as a script (Ctrl+Shift+Enter, Cmd+Shift+Enter on macOS).
        RunAllQueries,
        /// Formats the selection or entire SQL editor (Ctrl+Shift+L, Cmd+Shift+L on macOS).
        FormatQuery,
        /// Explains the Query tab's statement (Ctrl+E, Cmd+E on macOS).
        ExplainQuery,
        /// Explains it with ANALYZE, running it read-only (Ctrl+Shift+E, Cmd+Shift+E on macOS).
        ExplainAnalyzeQuery,
        /// Shows or hides the Query tab's History drawer (Ctrl+Shift+H, Cmd+Y on macOS).
        ToggleHistory,
        /// Deletes the selected History entry (Delete).
        DeleteHistoryRun,
        /// Copies the selected History entry's SQL (Ctrl+C, Cmd+C on macOS).
        CopyHistoryRun,
        /// Peeks at the foreign-key target of the selected cell (Ctrl+Enter, Cmd+Enter on macOS).
        PeekReference,
        /// Toggles the Cell Inspector drawer for the selected cell (Space).
        ToggleInspector,
        /// Commits staged edits in the Table grid or Cell Inspector (Ctrl+S, Cmd+S on macOS).
        CommitStaged,
        /// Copies the selected cell in the Table grid (Ctrl+C, Cmd+C on macOS).
        CopyGridCell,
        /// Opens Find & Replace over the Table grid's loaded rows (Ctrl+F, Cmd+F on macOS).
        FindInGrid,
        /// Undoes the last change to the Table grid's staged edits (Ctrl+Z, Cmd+Z on macOS).
        UndoStaged,
        /// Stages deletion of selected row(s) or removes selected draft in the Table grid (Delete, Cmd+Backspace on macOS).
        DeleteGridRows,
        /// Moves the selected cell of the Table grid one row up (Up).
        SelectCellUp,
        /// Moves the selected cell of the Table grid one row down (Down).
        SelectCellDown,
        /// Moves the selected cell of the Table grid one column left (Left).
        SelectCellLeft,
        /// Moves the selected cell of the Table grid one column right (Right).
        SelectCellRight,
    ]
);

/// Key context of the shell's root element.
pub const WORKSPACE: &str = "Workspace";
/// Key context of an agent terminal (set by `manta_terminal::view::TerminalView`).
pub const TERMINAL: &str = manta_terminal::view::KEY_CONTEXT;
/// Key context of the command palette.
pub const COMMAND_PALETTE: &str = "CommandPalette";
/// Key context of the "+" menu's content.
pub const PLUS_MENU: &str = "PlusMenu";
/// Key context of the connection dialog's engine picker (step 1).
pub const ENGINE_PICKER: &str = "EnginePicker";
/// Key context of a Query tab.
pub const QUERY_VIEW: &str = "QueryView";
/// Key context of a Table tab's data grid.
pub const TABLE_GRID: &str = "TableGrid";
/// Key context of a Query tab's result grid.
pub const QUERY_RESULT_GRID: &str = "QueryResultGrid";
/// Key context of a Table tab's cell inspector drawer.
pub const CELL_INSPECTOR: &str = "CellInspector";
/// Key context of an ER Diagram tab.
pub const ER_DIAGRAM: &str = "ErDiagram";
/// Key context of a Compare & Sync tab.
pub const COMPARE_SYNC: &str = "CompareSync";
/// Peek-reference chord of a Table grid.
const PEEK_KEYS: &str = if cfg!(target_os = "macos") {
    "cmd-enter"
} else {
    "ctrl-enter"
};
/// Display label for [`PeekReference`].
pub const PEEK_SHORTCUT_LABEL: &str = if cfg!(target_os = "macos") {
    "Cmd+Enter"
} else {
    "Ctrl+Enter"
};
/// Explain chords of a Query tab. Not Ctrl on macOS, where Ctrl+E is the editor's "end of line".
const EXPLAIN_KEYS: &str = if cfg!(target_os = "macos") {
    "cmd-e"
} else {
    "ctrl-e"
};
const EXPLAIN_ANALYZE_KEYS: &str = if cfg!(target_os = "macos") {
    "cmd-shift-e"
} else {
    "ctrl-shift-e"
};
/// Export chord. Bound app-wide (not in a view's context) so it works whichever part of the
/// tab holds focus; the shell routes it to the active Table or Query tab. Not an
/// [`allowed_in_terminal`] chord, so an agent tab never sees it.
const EXPORT_KEYS: &str = if cfg!(target_os = "macos") {
    "cmd-shift-x"
} else {
    "ctrl-shift-x"
};
const IMPORT_KEYS: &str = if cfg!(target_os = "macos") {
    "cmd-shift-i"
} else {
    "ctrl-shift-i"
};
/// Open ER Diagram chord. Not an [`allowed_in_terminal`] chord, so an agent tab never sees it.
const ER_DIAGRAM_KEYS: &str = if cfg!(target_os = "macos") {
    "cmd-shift-d"
} else {
    "ctrl-shift-d"
};
/// Display label for [`OpenErDiagram`].
pub const ER_DIAGRAM_SHORTCUT_LABEL: &str = if cfg!(target_os = "macos") {
    "Cmd+Shift+D"
} else {
    "Ctrl+Shift+D"
};
/// Refresh ER Diagram chord, scoped to an ER Diagram tab.
const REFRESH_ER_KEYS: &str = if cfg!(target_os = "macos") {
    "cmd-r"
} else {
    "ctrl-r"
};
/// Open Compare & Sync chord. Not an [`allowed_in_terminal`] chord, so an agent tab never sees it.
const COMPARE_SYNC_KEYS: &str = if cfg!(target_os = "macos") {
    "cmd-shift-y"
} else {
    "ctrl-shift-y"
};
/// Display label for [`OpenCompareSync`].
pub const COMPARE_SYNC_SHORTCUT_LABEL: &str = if cfg!(target_os = "macos") {
    "Cmd+Shift+Y"
} else {
    "Ctrl+Shift+Y"
};
/// Key context of the History drawer (search field and list).
pub const HISTORY_DRAWER: &str = "HistoryDrawer";
/// Key context of the History list.
pub const HISTORY_LIST: &str = "HistoryList";
/// History chord of a Query tab. Ctrl+Y and Ctrl+H are the editor's Redo and Replace there.
const HISTORY_KEYS: &str = if cfg!(target_os = "macos") {
    "cmd-y"
} else {
    "ctrl-shift-h"
};
const COPY_KEYS: &str = if cfg!(target_os = "macos") {
    "cmd-c"
} else {
    "ctrl-c"
};
/// Display label for [`CopyGridCell`].
pub const COPY_SHORTCUT_LABEL: &str = if cfg!(target_os = "macos") {
    "Cmd+C"
} else {
    "Ctrl+C"
};
/// Display label for [`DeleteGridRows`].
pub const DELETE_SHORTCUT_LABEL: &str = if cfg!(target_os = "macos") {
    "⌘⌫"
} else {
    "Del"
};
/// Save chord of a Query tab.
const SAVE_QUERY_KEYS: &str = if cfg!(target_os = "macos") {
    "cmd-s"
} else {
    "ctrl-s"
};
/// Commit-staged chord of a Table grid and Cell Inspector.
const UNDO_KEYS: &str = if cfg!(target_os = "macos") {
    "cmd-z"
} else {
    "ctrl-z"
};
const FIND_KEYS: &str = if cfg!(target_os = "macos") {
    "cmd-f"
} else {
    "ctrl-f"
};
pub const FIND_TOOLTIP: &str = if cfg!(target_os = "macos") {
    "Find & Replace (⌘F)"
} else {
    "Find & Replace (Ctrl+F)"
};
const COMMIT_STAGED_KEYS: &str = if cfg!(target_os = "macos") {
    "cmd-s"
} else {
    "ctrl-s"
};
/// Peek-reference chord of a Query result grid (Alt+Enter / Opt+Enter on macOS so
/// Ctrl+Enter / Cmd+Enter stays bound to [`RunQuery`] in [`QUERY_VIEW`]).
const QUERY_PEEK_KEYS: &str = "alt-enter";
/// Display label for [`PeekReference`] inside [`QUERY_RESULT_GRID`].
pub const QUERY_PEEK_SHORTCUT_LABEL: &str = if cfg!(target_os = "macos") {
    "Opt+Enter"
} else {
    "Alt+Enter"
};
/// Run-at-cursor chord of a Query tab.
const RUN_KEYS: &str = if cfg!(target_os = "macos") {
    "cmd-enter"
} else {
    "ctrl-enter"
};
/// Run-all chord of a Query tab.
const RUN_ALL_KEYS: &str = if cfg!(target_os = "macos") {
    "cmd-shift-enter"
} else {
    "ctrl-shift-enter"
};
/// Format chord of a Query tab.
const FORMAT_QUERY_KEYS: &str = if cfg!(target_os = "macos") {
    "cmd-shift-l"
} else {
    "ctrl-shift-l"
};
/// Settings dialog chord (bound outside terminals).
const SETTINGS_KEYS: &str = if cfg!(target_os = "macos") {
    "cmd-,"
} else {
    "ctrl-,"
};
/// Display label for [`OpenSettings`].
pub const SETTINGS_SHORTCUT_LABEL: &str = if cfg!(target_os = "macos") {
    "Cmd+,"
} else {
    "Ctrl+,"
};
/// Keyboard Shortcuts dialog chord (bound outside terminals).
const SHORTCUTS_KEYS: &str = if cfg!(target_os = "macos") {
    "cmd-/"
} else {
    "ctrl-/"
};
/// Display label for [`OpenShortcuts`].
pub const SHORTCUTS_SHORTCUT_LABEL: &str = if cfg!(target_os = "macos") {
    "Cmd+/"
} else {
    "Ctrl+/"
};

/// Whether an app chord stays active while a terminal has focus: only Ctrl+Shift+A
/// (approvals), Ctrl+Shift+B (right dock) and Ctrl+Shift+P (palette).
pub fn allowed_in_terminal(ks: &Keystroke) -> bool {
    let m = &ks.modifiers;
    m.control
        && m.shift
        && !m.alt
        && !m.platform
        && !m.function
        && ["a", "b", "p"]
            .iter()
            .any(|k| ks.key.eq_ignore_ascii_case(k))
}

/// An app chord, in the context its terminal gating calls for.
fn app_binding<A: gpui_kit::Action>(keys: &'static str, action: A) -> KeyBinding {
    let keystroke = Keystroke::parse(keys).expect("valid shortcut");
    // A chord the focused terminal keeps for itself is bound outside the terminal only.
    let context = if allowed_in_terminal(&keystroke) {
        WORKSPACE.to_string()
    } else {
        format!("{WORKSPACE} && !{TERMINAL}")
    };
    KeyBinding::new(keys, action, Some(&context))
}

/// Every app binding: the shortcuts, then list navigation inside the palette and "+" menu.
pub fn key_bindings() -> Vec<KeyBinding> {
    vec![
        app_binding("ctrl-k", OpenPalette),
        app_binding("ctrl-shift-p", OpenPalette),
        app_binding("ctrl-o", OpenTable),
        app_binding("ctrl-n", NewQuery),
        app_binding("ctrl-shift-a", OpenApprovals),
        app_binding("ctrl-b", ToggleExplorer),
        app_binding("ctrl-shift-b", ToggleRightDock),
        app_binding(EXPORT_KEYS, ExportData),
        app_binding(IMPORT_KEYS, ImportFile),
        app_binding(ER_DIAGRAM_KEYS, OpenErDiagram),
        app_binding(COMPARE_SYNC_KEYS, OpenCompareSync),
        app_binding(SETTINGS_KEYS, OpenSettings),
        app_binding(SHORTCUTS_KEYS, OpenShortcuts),
        app_binding("escape", CloseOverlay),
        KeyBinding::new("up", SelectPrev, Some(COMMAND_PALETTE)),
        KeyBinding::new("down", SelectNext, Some(COMMAND_PALETTE)),
        KeyBinding::new("enter", ConfirmSelection, Some(COMMAND_PALETTE)),
        KeyBinding::new("escape", CloseOverlay, Some(COMMAND_PALETTE)),
        KeyBinding::new("up", SelectPrev, Some(PLUS_MENU)),
        KeyBinding::new("down", SelectNext, Some(PLUS_MENU)),
        KeyBinding::new("enter", ConfirmSelection, Some(PLUS_MENU)),
        KeyBinding::new("up", SelectPrev, Some(ENGINE_PICKER)),
        KeyBinding::new("down", SelectNext, Some(ENGINE_PICKER)),
        KeyBinding::new("enter", ConfirmSelection, Some(ENGINE_PICKER)),
        KeyBinding::new(SAVE_QUERY_KEYS, SaveQuery, Some(QUERY_VIEW)),
        KeyBinding::new(RUN_KEYS, RunQuery, Some(QUERY_VIEW)),
        KeyBinding::new(RUN_ALL_KEYS, RunAllQueries, Some(QUERY_VIEW)),
        KeyBinding::new(FORMAT_QUERY_KEYS, FormatQuery, Some(QUERY_VIEW)),
        KeyBinding::new(EXPLAIN_KEYS, ExplainQuery, Some(QUERY_VIEW)),
        KeyBinding::new(EXPLAIN_ANALYZE_KEYS, ExplainAnalyzeQuery, Some(QUERY_VIEW)),
        KeyBinding::new(HISTORY_KEYS, ToggleHistory, Some(QUERY_VIEW)),
        KeyBinding::new("up", SelectPrev, Some(HISTORY_DRAWER)),
        KeyBinding::new("down", SelectNext, Some(HISTORY_DRAWER)),
        KeyBinding::new("enter", ConfirmSelection, Some(HISTORY_LIST)),
        KeyBinding::new("delete", DeleteHistoryRun, Some(HISTORY_LIST)),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-backspace", DeleteHistoryRun, Some(HISTORY_LIST)),
        KeyBinding::new(COPY_KEYS, CopyHistoryRun, Some(HISTORY_LIST)),
        KeyBinding::new(PEEK_KEYS, PeekReference, Some(TABLE_GRID)),
        KeyBinding::new("space", ToggleInspector, Some(TABLE_GRID)),
        KeyBinding::new(COMMIT_STAGED_KEYS, CommitStaged, Some(TABLE_GRID)),
        KeyBinding::new(COMMIT_STAGED_KEYS, CommitStaged, Some(CELL_INSPECTOR)),
        KeyBinding::new(COPY_KEYS, CopyGridCell, Some(TABLE_GRID)),
        KeyBinding::new(FIND_KEYS, FindInGrid, Some(TABLE_GRID)),
        KeyBinding::new(UNDO_KEYS, UndoStaged, Some(TABLE_GRID)),
        KeyBinding::new("delete", DeleteGridRows, Some(TABLE_GRID)),
        KeyBinding::new("up", SelectCellUp, Some(TABLE_GRID)),
        KeyBinding::new("down", SelectCellDown, Some(TABLE_GRID)),
        KeyBinding::new("left", SelectCellLeft, Some(TABLE_GRID)),
        KeyBinding::new("right", SelectCellRight, Some(TABLE_GRID)),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-backspace", DeleteGridRows, Some(TABLE_GRID)),
        KeyBinding::new(QUERY_PEEK_KEYS, PeekReference, Some(QUERY_RESULT_GRID)),
        KeyBinding::new("space", ToggleInspector, Some(QUERY_RESULT_GRID)),
        KeyBinding::new(COPY_KEYS, CopyGridCell, Some(QUERY_RESULT_GRID)),
        KeyBinding::new("up", SelectCellUp, Some(QUERY_RESULT_GRID)),
        KeyBinding::new("down", SelectCellDown, Some(QUERY_RESULT_GRID)),
        KeyBinding::new("left", SelectCellLeft, Some(QUERY_RESULT_GRID)),
        KeyBinding::new("right", SelectCellRight, Some(QUERY_RESULT_GRID)),
        KeyBinding::new(REFRESH_ER_KEYS, RefreshErDiagram, Some(ER_DIAGRAM)),
    ]
}

/// Makes `el` swallow every app shortcut, for a modal: they do nothing until it closes. Every
/// modal calls this, so a new app shortcut only needs adding here.
pub fn swallow_app_shortcuts<E: InteractiveElement>(el: E) -> E {
    el.on_action(|_: &OpenPalette, _, _| {})
        .on_action(|_: &OpenTable, _, _| {})
        .on_action(|_: &NewQuery, _, _| {})
        .on_action(|_: &OpenApprovals, _, _| {})
        .on_action(|_: &ToggleExplorer, _, _| {})
        .on_action(|_: &ToggleRightDock, _, _| {})
        .on_action(|_: &OpenConnectionHub, _, _| {})
        .on_action(|_: &ToggleCompactDensity, _, _| {})
        .on_action(|_: &ExportData, _, _| {})
        .on_action(|_: &ImportFile, _, _| {})
        .on_action(|_: &OpenErDiagram, _, _| {})
        .on_action(|_: &OpenCompareSync, _, _| {})
        .on_action(|_: &OpenSettings, _, _| {})
        .on_action(|_: &OpenShortcuts, _, _| {})
}

/// One entry in the Keyboard Shortcuts reference catalog.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShortcutEntry {
    pub action: &'static str,
    pub keys: &'static str,
    pub scope: &'static str,
}

const fn os_chord(macos: &'static str, other: &'static str) -> &'static str {
    if cfg!(target_os = "macos") {
        macos
    } else {
        other
    }
}

/// Complete OS-adapted reference list of Manta keyboard shortcuts.
pub fn shortcut_reference_entries() -> Vec<ShortcutEntry> {
    vec![
        ShortcutEntry {
            action: "Command Palette",
            keys: "Ctrl+K / Ctrl+Shift+P",
            scope: "Global",
        },
        ShortcutEntry {
            action: "Open Table",
            keys: "Ctrl+O",
            scope: "Global",
        },
        ShortcutEntry {
            action: "New Query",
            keys: "Ctrl+N",
            scope: "Global",
        },
        ShortcutEntry {
            action: "Open Approvals",
            keys: "Ctrl+Shift+A",
            scope: "Global",
        },
        ShortcutEntry {
            action: "Toggle Explorer",
            keys: "Ctrl+B",
            scope: "Global",
        },
        ShortcutEntry {
            action: "Toggle Right Dock",
            keys: "Ctrl+Shift+B",
            scope: "Global",
        },
        ShortcutEntry {
            action: "Settings",
            keys: SETTINGS_SHORTCUT_LABEL,
            scope: "Global",
        },
        ShortcutEntry {
            action: "Keyboard Shortcuts",
            keys: SHORTCUTS_SHORTCUT_LABEL,
            scope: "Global",
        },
        ShortcutEntry {
            action: "Export Data",
            keys: os_chord("Cmd+Shift+X", "Ctrl+Shift+X"),
            scope: "Global",
        },
        ShortcutEntry {
            action: "Import File",
            keys: os_chord("Cmd+Shift+I", "Ctrl+Shift+I"),
            scope: "Global",
        },
        ShortcutEntry {
            action: "Open ER Diagram",
            keys: ER_DIAGRAM_SHORTCUT_LABEL,
            scope: "Global",
        },
        ShortcutEntry {
            action: "Open Compare & Sync",
            keys: COMPARE_SYNC_SHORTCUT_LABEL,
            scope: "Global",
        },
        ShortcutEntry {
            action: "Close Overlay / Modal",
            keys: "Esc",
            scope: "Global",
        },
        ShortcutEntry {
            action: "Run Query",
            keys: os_chord("Cmd+Enter", "Ctrl+Enter"),
            scope: "Query",
        },
        ShortcutEntry {
            action: "Run All Queries",
            keys: os_chord("Cmd+Shift+Enter", "Ctrl+Shift+Enter"),
            scope: "Query",
        },
        ShortcutEntry {
            action: "Save Query",
            keys: os_chord("Cmd+S", "Ctrl+S"),
            scope: "Query",
        },
        ShortcutEntry {
            action: "Format SQL",
            keys: os_chord("Cmd+Shift+L", "Ctrl+Shift+L"),
            scope: "Query",
        },
        ShortcutEntry {
            action: "Explain Query",
            keys: os_chord("Cmd+E", "Ctrl+E"),
            scope: "Query",
        },
        ShortcutEntry {
            action: "Explain Analyze",
            keys: os_chord("Cmd+Shift+E", "Ctrl+Shift+E"),
            scope: "Query",
        },
        ShortcutEntry {
            action: "Toggle Query History",
            keys: os_chord("Cmd+Y", "Ctrl+Shift+H"),
            scope: "Query",
        },
        ShortcutEntry {
            action: "Navigate Grid Cells",
            keys: "Arrow Keys",
            scope: "Grid",
        },
        ShortcutEntry {
            action: "Toggle Cell Inspector",
            keys: "Space",
            scope: "Grid",
        },
        ShortcutEntry {
            action: "Copy Cell / Selected Rows",
            keys: COPY_SHORTCUT_LABEL,
            scope: "Grid",
        },
        ShortcutEntry {
            action: "Find & Replace",
            keys: os_chord("Cmd+F", "Ctrl+F"),
            scope: "Grid",
        },
        ShortcutEntry {
            action: "Commit Staged Edits",
            keys: os_chord("Cmd+S", "Ctrl+S"),
            scope: "Grid",
        },
        ShortcutEntry {
            action: "Undo Staged Edit",
            keys: os_chord("Cmd+Z", "Ctrl+Z"),
            scope: "Grid",
        },
        ShortcutEntry {
            action: "Delete Selected Rows",
            keys: DELETE_SHORTCUT_LABEL,
            scope: "Grid",
        },
        ShortcutEntry {
            action: "Peek Foreign Key (Table)",
            keys: PEEK_SHORTCUT_LABEL,
            scope: "Grid",
        },
        ShortcutEntry {
            action: "Peek Foreign Key (Query Result)",
            keys: QUERY_PEEK_SHORTCUT_LABEL,
            scope: "Grid",
        },
        ShortcutEntry {
            action: "Refresh ER Diagram",
            keys: os_chord("Cmd+R", "Ctrl+R"),
            scope: "ER Diagram",
        },
    ]
}

/// Filters [`shortcut_reference_entries`] case-insensitively across `action`, `keys`, and `scope`.
pub fn filter_shortcut_entries(query: &str) -> Vec<ShortcutEntry> {
    let trimmed = query.trim().to_lowercase();
    let entries = shortcut_reference_entries();
    if trimmed.is_empty() {
        return entries;
    }
    let terms: Vec<&str> = trimmed.split_whitespace().collect();
    entries
        .into_iter()
        .filter(|entry| {
            let action = entry.action.to_lowercase();
            let keys = entry.keys.to_lowercase();
            let scope = entry.scope.to_lowercase();
            terms
                .iter()
                .all(|t| action.contains(t) || keys.contains(t) || scope.contains(t))
        })
        .collect()
}

/// Registers [`key_bindings`]; call once at startup.
pub fn bind_keys(cx: &mut App) {
    cx.bind_keys(key_bindings());
}

#[cfg(test)]
mod tests {
    use std::any::Any as _;

    use super::*;

    #[test]
    fn export_chord_is_not_allowed_in_terminal() {
        assert!(!allowed_in_terminal(
            &Keystroke::parse("ctrl-shift-x").unwrap()
        ));
    }

    #[test]
    fn grid_and_inspector_shortcuts_are_bound() {
        let bindings = key_bindings();
        let has_binding = |chord: &'static str, context: &str, action_type: std::any::TypeId| {
            let ks = Keystroke::parse(chord).expect("valid keystroke");
            bindings.iter().any(|b| {
                matches!(b.keystrokes(), [k] if *k.inner() == ks)
                    && b.predicate().is_some_and(|p| p.to_string() == context)
                    && b.action().type_id() == action_type
            })
        };

        assert!(has_binding("space", TABLE_GRID, ToggleInspector.type_id()));

        let commit_chord = if cfg!(target_os = "macos") {
            "cmd-s"
        } else {
            "ctrl-s"
        };
        assert!(has_binding(
            commit_chord,
            TABLE_GRID,
            CommitStaged.type_id()
        ));
        assert!(has_binding(
            commit_chord,
            CELL_INSPECTOR,
            CommitStaged.type_id()
        ));
    }

    #[test]
    fn er_diagram_shortcuts_are_bound_and_not_allowed_in_terminal() {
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
        assert!(!allowed_in_terminal(
            &Keystroke::parse("ctrl-shift-d").unwrap()
        ));
        assert!(!allowed_in_terminal(&Keystroke::parse(open_chord).unwrap()));

        let bindings = key_bindings();
        let open = bindings
            .iter()
            .find(|b| b.action().type_id() == OpenErDiagram.type_id())
            .expect("OpenErDiagram binding");
        assert!(
            matches!(open.keystrokes(), [k] if *k.inner() == Keystroke::parse(open_chord).unwrap())
        );
        assert_eq!(
            open.predicate().unwrap().to_string(),
            format!("{WORKSPACE} && !{TERMINAL}")
        );

        let refresh = bindings
            .iter()
            .find(|b| b.action().type_id() == RefreshErDiagram.type_id())
            .expect("RefreshErDiagram binding");
        assert!(
            matches!(refresh.keystrokes(), [k] if *k.inner() == Keystroke::parse(refresh_chord).unwrap())
        );
        assert_eq!(refresh.predicate().unwrap().to_string(), ER_DIAGRAM);
    }

    #[test]
    fn compare_sync_shortcut_is_bound_and_not_allowed_in_terminal() {
        let open_chord = if cfg!(target_os = "macos") {
            "cmd-shift-y"
        } else {
            "ctrl-shift-y"
        };
        assert!(!allowed_in_terminal(
            &Keystroke::parse("ctrl-shift-y").unwrap()
        ));
        assert!(!allowed_in_terminal(&Keystroke::parse(open_chord).unwrap()));

        let bindings = key_bindings();
        let open = bindings
            .iter()
            .find(|b| b.action().type_id() == OpenCompareSync.type_id())
            .expect("OpenCompareSync binding");
        assert!(
            matches!(open.keystrokes(), [k] if *k.inner() == Keystroke::parse(open_chord).unwrap())
        );
        assert_eq!(
            open.predicate().unwrap().to_string(),
            format!("{WORKSPACE} && !{TERMINAL}")
        );
    }
}
