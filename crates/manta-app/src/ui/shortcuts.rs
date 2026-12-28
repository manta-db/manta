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

use crate::i18n::{mark, tr};
use std::collections::BTreeMap;
use std::rc::Rc;

use gpui_kit::{
    Action, App, Global, InteractiveElement, KeyBinding, KeyBindingContextPredicate, Keystroke,
    OperatingSystem,
};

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
        /// Closes the focused pane (Ctrl+W; not while a terminal has focus).
        ClosePane,
        /// Opens the Connection Hub view (Palette / Switcher).
        OpenConnectionHub,
        /// Toggles compact grid density (Palette / Toolbar menu).
        ToggleCompactDensity,
        /// Opens the Settings dialog (Ctrl+,, Cmd+, on macOS).
        OpenSettings,
        /// Opens Settings › License (Pro gate).
        OpenLicenseSettings,
        /// Opens the Keyboard Shortcuts reference dialog (Ctrl+/, Cmd+/ on macOS).
        OpenShortcuts,
        /// Increases global UI scale by one step (Ctrl+= / Ctrl++, Cmd+= / Cmd++ on macOS).
        ZoomIn,
        /// Decreases global UI scale by one step (Ctrl+-, Cmd+- on macOS).
        ZoomOut,
        /// Resets global UI scale to 100% (Ctrl+0, Cmd+0 on macOS).
        ZoomReset,
        /// Switches to the next tab (Ctrl+Tab, Ctrl+PageDown, Alt+]).
        NextTab,
        /// Switches to the previous tab (Ctrl+Shift+Tab, Ctrl+PageUp, Alt+[).
        PrevTab,
        /// Opens a new tab (Ctrl+Shift+T, Cmd+T on macOS).
        NewTab,
        /// Splits the focused pane to the right (Ctrl+Shift+O, Cmd+D on macOS).
        SplitRight,
        /// Splits the focused pane downward (Ctrl+Shift+J, Cmd+Shift+J on macOS).
        SplitDown,
        /// Closes the active tab (Ctrl+Shift+W, Cmd+Shift+W on macOS).
        CloseTab,
        /// Zooms or unzooms the focused pane (Ctrl+Shift+M, Cmd+Shift+M on macOS).
        ZoomPane,
        /// Renames the active tab (F2).
        RenameTab,
        /// Focuses the pane to the left (Alt+H, Alt+Left).
        FocusPaneLeft,
        /// Focuses the pane to the right (Alt+L, Alt+Right).
        FocusPaneRight,
        /// Focuses the pane above (Alt+K).
        FocusPaneUp,
        /// Focuses the pane below (Alt+J).
        FocusPaneDown,
        /// Swaps the focused pane with its left neighbour (Alt+Shift+H).
        SwapPaneLeft,
        /// Swaps the focused pane with its right neighbour (Alt+Shift+L).
        SwapPaneRight,
        /// Swaps the focused pane with the one above (Alt+Shift+K).
        SwapPaneUp,
        /// Swaps the focused pane with the one below (Alt+Shift+J).
        SwapPaneDown,
        /// Focuses the next agent tab (Alt+Down).
        NextAgent,
        /// Focuses the previous agent tab (Alt+Up).
        PrevAgent,
        /// Switches to tab 1 (Ctrl+1, Cmd+1 on macOS).
        SelectTab1,
        /// Switches to tab 2 (Ctrl+2, Cmd+2 on macOS).
        SelectTab2,
        /// Switches to tab 3 (Ctrl+3, Cmd+3 on macOS).
        SelectTab3,
        /// Switches to tab 4 (Ctrl+4, Cmd+4 on macOS).
        SelectTab4,
        /// Switches to tab 5 (Ctrl+5, Cmd+5 on macOS).
        SelectTab5,
        /// Switches to tab 6 (Ctrl+6, Cmd+6 on macOS).
        SelectTab6,
        /// Switches to tab 7 (Ctrl+7, Cmd+7 on macOS).
        SelectTab7,
        /// Switches to tab 8 (Ctrl+8, Cmd+8 on macOS).
        SelectTab8,
        /// Switches to tab 9 (Ctrl+9, Cmd+9 on macOS).
        SelectTab9,
        /// Closes the palette or the "+" menu (Esc).
        CloseOverlay,
        /// Moves a list highlight up (palette, "+" menu).
        SelectPrev,
        /// Moves a list highlight down (palette, "+" menu).
        SelectNext,
        /// Moves a grid highlight left (engine picker).
        SelectLeft,
        /// Moves a grid highlight right (engine picker).
        SelectRight,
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
        /// Opens Find & Replace over the Table grid's loaded rows, or read-only Find over query
        /// results (Ctrl+F, Cmd+F on macOS).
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
        /// Selects every loaded row of the grid (Ctrl+A, Cmd+A on macOS).
        SelectAllGridCells,
        /// Grows or shrinks the grid's cell range one row up (Shift+Up).
        ExtendSelectionUp,
        /// Grows or shrinks the grid's cell range one row down (Shift+Down).
        ExtendSelectionDown,
        /// Grows or shrinks the grid's cell range one column left (Shift+Left).
        ExtendSelectionLeft,
        /// Grows or shrinks the grid's cell range one column right (Shift+Right).
        ExtendSelectionRight,
    ]
);

/// Key context of the shell's root element.
pub const WORKSPACE: &str = "Workspace";
/// Key context of an agent terminal (set by `manta_terminal::view::TerminalView`).
pub const TERMINAL: &str = manta_terminal::view::KEY_CONTEXT;
/// Key context of gpui-kit text inputs, grid cell editors and the query editor (`Input mode=editor`).
pub const INPUT: &str = "Input";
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
/// Key context of a KeyValue tab.
pub const KEY_VALUE: &str = "KeyValue";
/// Where edits are staged.
const STAGED_EDITS: &str = "TableGrid || KeyValue";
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
const SELECT_ALL_KEYS: &str = if cfg!(target_os = "macos") {
    "cmd-a"
} else {
    "ctrl-a"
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
/// Display label for [`ZoomIn`].
pub const ZOOM_IN_SHORTCUT_LABEL: &str = os_chord("Cmd+=", "Ctrl+=");
/// Display label for [`ZoomOut`].
pub const ZOOM_OUT_SHORTCUT_LABEL: &str = os_chord("Cmd+-", "Ctrl+-");
/// Display label for [`ZoomReset`].
pub const ZOOM_RESET_SHORTCUT_LABEL: &str = os_chord("Cmd+0", "Ctrl+0");

/// Whether an app chord stays active while a terminal has focus:
/// - `Ctrl+Shift+A` (approvals), `Ctrl+Shift+B` (right dock), `Ctrl+Shift+P` (palette)
/// - Zoom shortcuts: `Ctrl+=`/`Ctrl++`/`Ctrl+-`/`Ctrl+0` and macOS `Cmd+=`/`Cmd++`/`Cmd+-`/`Cmd+0`.
/// - Tab and pane chords: tab select/step, new/split/close/zoom, `Alt+H/J/K/L`, `Alt+Shift+H/J/K/L`,
///   `Alt+Left/Right/Up/Down`, `Alt+[`/`Alt+]`. `F2` is not one.
pub fn allowed_in_terminal(ks: &Keystroke) -> bool {
    let m = &ks.modifiers;
    let key = ks.key.as_str();
    if m.function {
        return false;
    }
    if m.alt {
        // Pane focus, swap and agent chords, plus Alt+[ / Alt+] tab stepping.
        if m.control || m.platform {
            return false;
        }
        return if m.shift {
            matches!(key, "h" | "j" | "k" | "l")
        } else {
            matches!(
                key,
                "h" | "j" | "k" | "l" | "left" | "right" | "up" | "down" | "[" | "]"
            )
        };
    }
    let is_terminal_ctrl_shift = m.control
        && m.shift
        && !m.platform
        && ["a", "b", "p", "t", "o", "j", "w", "m"]
            .iter()
            .any(|k| ks.key.eq_ignore_ascii_case(k));
    let is_zoom_chord =
        !m.shift && (m.control ^ m.platform) && matches!(key, "=" | "+" | "-" | "0");
    let is_tab_select = !m.shift
        && (m.control ^ m.platform)
        && matches!(key, "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9");
    let is_tab_step = m.control && !m.platform && matches!(key, "tab" | "pagedown" | "pageup");
    let is_mac_tab_pane = m.platform
        && !m.control
        && if m.shift {
            matches!(key, "j" | "w" | "m")
        } else {
            matches!(key, "t" | "d")
        };
    is_terminal_ctrl_shift || is_zoom_chord || is_tab_select || is_tab_step || is_mac_tab_pane
}

fn host_os() -> OperatingSystem {
    if cfg!(target_os = "macos") {
        OperatingSystem::Mac
    } else if cfg!(target_os = "windows") {
        OperatingSystem::Windows
    } else {
        OperatingSystem::Linux
    }
}

/// Parses a dynamic keystroke string (`"ctrl-shift-k"`) for the current host OS.
pub fn parse_dynamic_keystroke(keys: &str) -> Result<Keystroke, gpui_kit::InvalidKeystrokeError> {
    Keystroke::parse_with_os(keys, host_os())
}

/// The context of an app chord: outside a focused terminal unless [`allowed_in_terminal`], and
/// outside text inputs when `outside_inputs` or when, on macOS, the chord is an Option+key
/// that composes a character there (Opt+L is `@` on a German layout).
pub fn app_context(ks: &Keystroke, outside_inputs: bool, macos: bool) -> String {
    let mut context = WORKSPACE.to_string();
    if !allowed_in_terminal(ks) {
        context = format!("{context} && !{TERMINAL}");
    }
    let m = &ks.modifiers;
    let composes = macos && m.alt && !m.control && !m.platform && ks.key.chars().count() == 1;
    if outside_inputs || composes {
        context = format!("{context} && !{INPUT}");
    }
    context
}

/// An app chord, in the context its terminal gating calls for.
fn app_binding<A: gpui_kit::Action>(keys: &'static str, action: A) -> KeyBinding {
    app_binding_in(keys, action, false)
}

fn app_binding_in<A: gpui_kit::Action>(
    keys: &'static str,
    action: A,
    outside_inputs: bool,
) -> KeyBinding {
    let keystroke = Keystroke::parse(keys).expect("valid shortcut");
    let context = app_context(&keystroke, outside_inputs, cfg!(target_os = "macos"));
    KeyBinding::new(keys, action, Some(&context))
}

/// Returns the effective keystroke string for `id`, falling back to `default` when absent or invalid.
pub fn effective_binding<'a>(
    overrides: &'a BTreeMap<String, String>,
    id: &str,
    default: &'a str,
) -> &'a str {
    overrides
        .get(id)
        .map(String::as_str)
        .filter(|b| parse_dynamic_keystroke(b).is_ok())
        .unwrap_or(default)
}

const fn zoom_chords_for(macos: bool) -> (&'static str, &'static str, &'static str, &'static str) {
    if macos {
        ("cmd-=", "cmd-+", "cmd--", "cmd-0")
    } else {
        ("ctrl-=", "ctrl-+", "ctrl--", "ctrl-0")
    }
}

fn zoom_bindings_for(macos: bool) -> Vec<KeyBinding> {
    let (zoom_in, zoom_in_alt, zoom_out, zoom_reset) = zoom_chords_for(macos);
    vec![
        app_binding(zoom_in, ZoomIn),
        app_binding(zoom_in_alt, ZoomIn),
        app_binding(zoom_out, ZoomOut),
        app_binding(zoom_reset, ZoomReset),
    ]
}

/// Default tab and pane bindings, by customization id.
fn tab_pane_defaults() -> Vec<(&'static str, KeyBinding)> {
    vec![
        (
            "select_tab_1",
            app_binding(os_chord("cmd-1", "ctrl-1"), SelectTab1),
        ),
        (
            "select_tab_2",
            app_binding(os_chord("cmd-2", "ctrl-2"), SelectTab2),
        ),
        (
            "select_tab_3",
            app_binding(os_chord("cmd-3", "ctrl-3"), SelectTab3),
        ),
        (
            "select_tab_4",
            app_binding(os_chord("cmd-4", "ctrl-4"), SelectTab4),
        ),
        (
            "select_tab_5",
            app_binding(os_chord("cmd-5", "ctrl-5"), SelectTab5),
        ),
        (
            "select_tab_6",
            app_binding(os_chord("cmd-6", "ctrl-6"), SelectTab6),
        ),
        (
            "select_tab_7",
            app_binding(os_chord("cmd-7", "ctrl-7"), SelectTab7),
        ),
        (
            "select_tab_8",
            app_binding(os_chord("cmd-8", "ctrl-8"), SelectTab8),
        ),
        (
            "select_tab_9",
            app_binding(os_chord("cmd-9", "ctrl-9"), SelectTab9),
        ),
        ("next_tab", app_binding("ctrl-tab", NextTab)),
        ("next_tab", app_binding("ctrl-pagedown", NextTab)),
        ("next_tab", app_binding("alt-]", NextTab)),
        ("prev_tab", app_binding("ctrl-shift-tab", PrevTab)),
        ("prev_tab", app_binding("ctrl-pageup", PrevTab)),
        ("prev_tab", app_binding("alt-[", PrevTab)),
        (
            "new_tab",
            app_binding(os_chord("cmd-t", "ctrl-shift-t"), NewTab),
        ),
        (
            "split_right",
            app_binding(os_chord("cmd-d", "ctrl-shift-o"), SplitRight),
        ),
        (
            "split_down",
            app_binding(os_chord("cmd-shift-j", "ctrl-shift-j"), SplitDown),
        ),
        (
            "close_tab",
            app_binding(os_chord("cmd-shift-w", "ctrl-shift-w"), CloseTab),
        ),
        (
            "zoom_pane",
            app_binding(os_chord("cmd-shift-m", "ctrl-shift-m"), ZoomPane),
        ),
        // F2 belongs to the text input or grid cell editor that has focus.
        ("rename_tab", app_binding_in("f2", RenameTab, true)),
        ("focus_pane_left", app_binding("alt-h", FocusPaneLeft)),
        ("swap_pane_left", app_binding("alt-shift-h", SwapPaneLeft)),
        ("focus_pane_down", app_binding("alt-j", FocusPaneDown)),
        ("swap_pane_down", app_binding("alt-shift-j", SwapPaneDown)),
        ("focus_pane_up", app_binding("alt-k", FocusPaneUp)),
        ("swap_pane_up", app_binding("alt-shift-k", SwapPaneUp)),
        ("focus_pane_right", app_binding("alt-l", FocusPaneRight)),
        ("swap_pane_right", app_binding("alt-shift-l", SwapPaneRight)),
        ("focus_pane_left", app_binding("alt-left", FocusPaneLeft)),
        ("focus_pane_right", app_binding("alt-right", FocusPaneRight)),
        ("next_agent", app_binding("alt-down", NextAgent)),
        ("prev_agent", app_binding("alt-up", PrevAgent)),
    ]
}

/// The action a tab or pane customization id fires, for overrides.
fn tab_pane_action(id: &str) -> Option<Box<dyn Action>> {
    Some(match id {
        "select_tab_1" => Box::new(SelectTab1),
        "select_tab_2" => Box::new(SelectTab2),
        "select_tab_3" => Box::new(SelectTab3),
        "select_tab_4" => Box::new(SelectTab4),
        "select_tab_5" => Box::new(SelectTab5),
        "select_tab_6" => Box::new(SelectTab6),
        "select_tab_7" => Box::new(SelectTab7),
        "select_tab_8" => Box::new(SelectTab8),
        "select_tab_9" => Box::new(SelectTab9),
        "next_tab" => Box::new(NextTab),
        "prev_tab" => Box::new(PrevTab),
        "new_tab" => Box::new(NewTab),
        "split_right" => Box::new(SplitRight),
        "split_down" => Box::new(SplitDown),
        "close_tab" => Box::new(CloseTab),
        "zoom_pane" => Box::new(ZoomPane),
        "rename_tab" => Box::new(RenameTab),
        "next_agent" => Box::new(NextAgent),
        "prev_agent" => Box::new(PrevAgent),
        "focus_pane_left" => Box::new(FocusPaneLeft),
        "swap_pane_left" => Box::new(SwapPaneLeft),
        "focus_pane_right" => Box::new(FocusPaneRight),
        "swap_pane_right" => Box::new(SwapPaneRight),
        "focus_pane_up" => Box::new(FocusPaneUp),
        "swap_pane_up" => Box::new(SwapPaneUp),
        "focus_pane_down" => Box::new(FocusPaneDown),
        "swap_pane_down" => Box::new(SwapPaneDown),
        _ => return None,
    })
}

/// Every default app binding: the shortcuts, then list navigation inside the palette and "+" menu.
pub fn key_bindings() -> Vec<KeyBinding> {
    let mut bindings = vec![
        app_binding("ctrl-k", OpenPalette),
        app_binding("ctrl-shift-p", OpenPalette),
        app_binding("ctrl-o", OpenTable),
        app_binding("ctrl-n", NewQuery),
        app_binding("ctrl-shift-a", OpenApprovals),
        app_binding("ctrl-b", ToggleExplorer),
        app_binding("ctrl-shift-b", ToggleRightDock),
        app_binding("ctrl-w", ClosePane),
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
        KeyBinding::new("left", SelectLeft, Some(ENGINE_PICKER)),
        KeyBinding::new("right", SelectRight, Some(ENGINE_PICKER)),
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
        KeyBinding::new(COMMIT_STAGED_KEYS, CommitStaged, Some(STAGED_EDITS)),
        KeyBinding::new(COMMIT_STAGED_KEYS, CommitStaged, Some(CELL_INSPECTOR)),
        KeyBinding::new(COPY_KEYS, CopyGridCell, Some(TABLE_GRID)),
        KeyBinding::new(FIND_KEYS, FindInGrid, Some(TABLE_GRID)),
        KeyBinding::new(UNDO_KEYS, UndoStaged, Some(STAGED_EDITS)),
        KeyBinding::new("delete", DeleteGridRows, Some(TABLE_GRID)),
        KeyBinding::new("up", SelectCellUp, Some(TABLE_GRID)),
        KeyBinding::new("down", SelectCellDown, Some(TABLE_GRID)),
        KeyBinding::new("left", SelectCellLeft, Some(TABLE_GRID)),
        KeyBinding::new("right", SelectCellRight, Some(TABLE_GRID)),
        KeyBinding::new(SELECT_ALL_KEYS, SelectAllGridCells, Some(TABLE_GRID)),
        KeyBinding::new("shift-up", ExtendSelectionUp, Some(TABLE_GRID)),
        KeyBinding::new("shift-down", ExtendSelectionDown, Some(TABLE_GRID)),
        KeyBinding::new("shift-left", ExtendSelectionLeft, Some(TABLE_GRID)),
        KeyBinding::new("shift-right", ExtendSelectionRight, Some(TABLE_GRID)),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-backspace", DeleteGridRows, Some(TABLE_GRID)),
        KeyBinding::new(QUERY_PEEK_KEYS, PeekReference, Some(QUERY_RESULT_GRID)),
        KeyBinding::new("space", ToggleInspector, Some(QUERY_RESULT_GRID)),
        KeyBinding::new(COPY_KEYS, CopyGridCell, Some(QUERY_RESULT_GRID)),
        KeyBinding::new(FIND_KEYS, FindInGrid, Some(QUERY_RESULT_GRID)),
        KeyBinding::new("up", SelectCellUp, Some(QUERY_RESULT_GRID)),
        KeyBinding::new("down", SelectCellDown, Some(QUERY_RESULT_GRID)),
        KeyBinding::new("left", SelectCellLeft, Some(QUERY_RESULT_GRID)),
        KeyBinding::new("right", SelectCellRight, Some(QUERY_RESULT_GRID)),
        KeyBinding::new(SELECT_ALL_KEYS, SelectAllGridCells, Some(QUERY_RESULT_GRID)),
        KeyBinding::new("shift-up", ExtendSelectionUp, Some(QUERY_RESULT_GRID)),
        KeyBinding::new("shift-down", ExtendSelectionDown, Some(QUERY_RESULT_GRID)),
        KeyBinding::new("shift-left", ExtendSelectionLeft, Some(QUERY_RESULT_GRID)),
        KeyBinding::new("shift-right", ExtendSelectionRight, Some(QUERY_RESULT_GRID)),
        KeyBinding::new(REFRESH_ER_KEYS, RefreshErDiagram, Some(ER_DIAGRAM)),
    ];
    bindings.extend(zoom_bindings_for(cfg!(target_os = "macos")));
    bindings.extend(tab_pane_defaults().into_iter().map(|(_, b)| b));
    bindings
}

fn load_dynamic_binding(
    keys: &str,
    action: Box<dyn Action>,
    context: Option<&str>,
    cx: &App,
) -> Option<KeyBinding> {
    let pred = context
        .and_then(|c| KeyBindingContextPredicate::parse(c).ok())
        .map(Rc::new);
    KeyBinding::load(keys, action, pred, false, None, cx).ok()
}

fn load_app_override(keys: &str, action: Box<dyn Action>, cx: &App) -> Option<KeyBinding> {
    load_app_override_in(keys, action, false, cx)
}

fn load_app_override_in(
    keys: &str,
    action: Box<dyn Action>,
    outside_inputs: bool,
    cx: &App,
) -> Option<KeyBinding> {
    let ks = parse_dynamic_keystroke(keys).ok()?;
    let context = app_context(&ks, outside_inputs, cfg!(target_os = "macos"));
    load_dynamic_binding(keys, action, Some(&context), cx)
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
        .on_action(|_: &ClosePane, _, _| {})
        .on_action(|_: &OpenConnectionHub, _, _| {})
        .on_action(|_: &ToggleCompactDensity, _, _| {})
        .on_action(|_: &ExportData, _, _| {})
        .on_action(|_: &ImportFile, _, _| {})
        .on_action(|_: &OpenErDiagram, _, _| {})
        .on_action(|_: &OpenCompareSync, _, _| {})
        .on_action(|_: &OpenSettings, _, _| {})
        .on_action(|_: &OpenLicenseSettings, _, _| {})
        .on_action(|_: &OpenShortcuts, _, _| {})
        .on_action(|_: &ZoomIn, _, _| {})
        .on_action(|_: &ZoomOut, _, _| {})
        .on_action(|_: &ZoomReset, _, _| {})
        .on_action(|_: &NextTab, _, _| {})
        .on_action(|_: &PrevTab, _, _| {})
        .on_action(|_: &NewTab, _, _| {})
        .on_action(|_: &SplitRight, _, _| {})
        .on_action(|_: &SplitDown, _, _| {})
        .on_action(|_: &CloseTab, _, _| {})
        .on_action(|_: &ZoomPane, _, _| {})
        .on_action(|_: &RenameTab, _, _| {})
        .on_action(|_: &FocusPaneLeft, _, _| {})
        .on_action(|_: &FocusPaneRight, _, _| {})
        .on_action(|_: &FocusPaneUp, _, _| {})
        .on_action(|_: &FocusPaneDown, _, _| {})
        .on_action(|_: &SwapPaneLeft, _, _| {})
        .on_action(|_: &SwapPaneRight, _, _| {})
        .on_action(|_: &SwapPaneUp, _, _| {})
        .on_action(|_: &SwapPaneDown, _, _| {})
        .on_action(|_: &NextAgent, _, _| {})
        .on_action(|_: &PrevAgent, _, _| {})
        .on_action(|_: &SelectTab1, _, _| {})
        .on_action(|_: &SelectTab2, _, _| {})
        .on_action(|_: &SelectTab3, _, _| {})
        .on_action(|_: &SelectTab4, _, _| {})
        .on_action(|_: &SelectTab5, _, _| {})
        .on_action(|_: &SelectTab6, _, _| {})
        .on_action(|_: &SelectTab7, _, _| {})
        .on_action(|_: &SelectTab8, _, _| {})
        .on_action(|_: &SelectTab9, _, _| {})
}

/// One entry in the Keyboard Shortcuts reference & customization catalog.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShortcutEntry {
    /// Stable customization id (empty when non-rebindable).
    pub id: &'static str,
    /// English; show it with `tr`.
    pub action: &'static str,
    pub keys: &'static str,
    /// English; show it with `tr`.
    pub scope: &'static str,
}

impl ShortcutEntry {
    pub fn rebindable(&self) -> bool {
        !self.id.is_empty()
    }
}

const fn os_chord(macos: &'static str, other: &'static str) -> &'static str {
    if cfg!(target_os = "macos") {
        macos
    } else {
        other
    }
}

/// Formats a GPUI keystroke string (`"ctrl-shift-k"`) into display form (`"Ctrl+Shift+K"`).
pub fn format_binding_label(binding: &str) -> String {
    let (prefix, trailing_dash) = if binding == "-" {
        ("", true)
    } else if let Some(rest) = binding.strip_suffix("--") {
        (rest, true)
    } else {
        (binding, false)
    };
    let mut labels: Vec<String> = prefix
        .split('-')
        .filter(|p| !p.is_empty())
        .map(|part| match part.to_ascii_lowercase().as_str() {
            "ctrl" => "Ctrl".to_string(),
            "cmd" => "Cmd".to_string(),
            "alt" => "Alt".to_string(),
            "shift" => "Shift".to_string(),
            "enter" => "Enter".to_string(),
            "escape" => "Esc".to_string(),
            "space" => "Space".to_string(),
            "backspace" => "Backspace".to_string(),
            "delete" => "Delete".to_string(),
            other if other.len() == 1 => other.to_ascii_uppercase(),
            other => {
                let mut c = other.chars();
                match c.next() {
                    Some(first) => format!("{}{}", first.to_ascii_uppercase(), c.as_str()),
                    None => String::new(),
                }
            }
        })
        .collect();
    if trailing_dash {
        labels.push("-".to_string());
    }
    labels.join("+")
}

/// Converts a captured GPUI [`Keystroke`] into a persistable binding string, returning `None`
/// for bare modifier keys, Escape (used to cancel recording), or bare unmodified non-function
/// keys (which would hijack typing/navigation).
pub fn keystroke_to_binding(ks: &Keystroke) -> Option<String> {
    let key = ks.key.to_ascii_lowercase();
    if key.is_empty()
        || matches!(
            key.as_str(),
            "control" | "shift" | "alt" | "platform" | "meta" | "super" | "escape"
        )
    {
        return None;
    }
    let has_primary_mod = ks.modifiers.control || ks.modifiers.platform || ks.modifiers.alt;
    let is_fn_key = key
        .strip_prefix('f')
        .and_then(|n| n.parse::<u8>().ok())
        .is_some_and(|n| (1..=12).contains(&n));
    if !has_primary_mod && !is_fn_key {
        return None;
    }
    let mut parts = Vec::new();
    if ks.modifiers.control {
        parts.push("ctrl".to_string());
    }
    if ks.modifiers.platform {
        parts.push("cmd".to_string());
    }
    if ks.modifiers.alt {
        parts.push("alt".to_string());
    }
    if ks.modifiers.shift {
        parts.push("shift".to_string());
    }
    parts.push(key);
    let candidate = parts.join("-");
    parse_dynamic_keystroke(&candidate).ok()?;
    Some(candidate)
}

/// Effective display label for `entry`, honoring any custom override in `overrides`.
pub fn effective_shortcut_label(
    entry: &ShortcutEntry,
    overrides: &BTreeMap<String, String>,
) -> String {
    if entry.rebindable()
        && let Some(custom) = overrides.get(entry.id)
        && parse_dynamic_keystroke(custom).is_ok()
    {
        return format_binding_label(custom);
    }
    entry.keys.to_string()
}

/// Complete OS-adapted reference list of Manta keyboard shortcuts.
pub fn shortcut_reference_entries() -> Vec<ShortcutEntry> {
    vec![
        ShortcutEntry {
            id: "open_palette",
            action: mark("Command Palette"),
            keys: "Ctrl+K / Ctrl+Shift+P",
            scope: mark("Global"),
        },
        ShortcutEntry {
            id: "open_table",
            action: mark("Open Table"),
            keys: "Ctrl+O",
            scope: mark("Global"),
        },
        ShortcutEntry {
            id: "new_query",
            action: mark("New Query"),
            keys: "Ctrl+N",
            scope: mark("Global"),
        },
        ShortcutEntry {
            id: "open_approvals",
            action: mark("Open Approvals"),
            keys: "Ctrl+Shift+A",
            scope: mark("Global"),
        },
        ShortcutEntry {
            id: "toggle_explorer",
            action: mark("Toggle Explorer"),
            keys: "Ctrl+B",
            scope: mark("Global"),
        },
        ShortcutEntry {
            id: "toggle_right_dock",
            action: mark("Toggle Right Dock"),
            keys: "Ctrl+Shift+B",
            scope: mark("Global"),
        },
        ShortcutEntry {
            id: "close_pane",
            action: mark("Close Pane"),
            keys: "Ctrl+W",
            scope: mark("Global"),
        },
        ShortcutEntry {
            id: "open_settings",
            action: mark("Settings"),
            keys: SETTINGS_SHORTCUT_LABEL,
            scope: mark("Global"),
        },
        ShortcutEntry {
            id: "open_shortcuts",
            action: mark("Keyboard Shortcuts"),
            keys: SHORTCUTS_SHORTCUT_LABEL,
            scope: mark("Global"),
        },
        ShortcutEntry {
            id: "zoom_in",
            action: mark("Zoom In (UI Scale)"),
            keys: os_chord("Cmd+= / Cmd++", "Ctrl+= / Ctrl++"),
            scope: mark("Global"),
        },
        ShortcutEntry {
            id: "zoom_out",
            action: mark("Zoom Out (UI Scale)"),
            keys: ZOOM_OUT_SHORTCUT_LABEL,
            scope: mark("Global"),
        },
        ShortcutEntry {
            id: "zoom_reset",
            action: mark("Reset UI Scale (100%)"),
            keys: ZOOM_RESET_SHORTCUT_LABEL,
            scope: mark("Global"),
        },
        ShortcutEntry {
            id: "select_tab_1",
            action: mark("Select Tab 1"),
            keys: os_chord("Cmd+1", "Ctrl+1"),
            scope: mark("Global"),
        },
        ShortcutEntry {
            id: "select_tab_2",
            action: mark("Select Tab 2"),
            keys: os_chord("Cmd+2", "Ctrl+2"),
            scope: mark("Global"),
        },
        ShortcutEntry {
            id: "select_tab_3",
            action: mark("Select Tab 3"),
            keys: os_chord("Cmd+3", "Ctrl+3"),
            scope: mark("Global"),
        },
        ShortcutEntry {
            id: "select_tab_4",
            action: mark("Select Tab 4"),
            keys: os_chord("Cmd+4", "Ctrl+4"),
            scope: mark("Global"),
        },
        ShortcutEntry {
            id: "select_tab_5",
            action: mark("Select Tab 5"),
            keys: os_chord("Cmd+5", "Ctrl+5"),
            scope: mark("Global"),
        },
        ShortcutEntry {
            id: "select_tab_6",
            action: mark("Select Tab 6"),
            keys: os_chord("Cmd+6", "Ctrl+6"),
            scope: mark("Global"),
        },
        ShortcutEntry {
            id: "select_tab_7",
            action: mark("Select Tab 7"),
            keys: os_chord("Cmd+7", "Ctrl+7"),
            scope: mark("Global"),
        },
        ShortcutEntry {
            id: "select_tab_8",
            action: mark("Select Tab 8"),
            keys: os_chord("Cmd+8", "Ctrl+8"),
            scope: mark("Global"),
        },
        ShortcutEntry {
            id: "select_tab_9",
            action: mark("Select Tab 9"),
            keys: os_chord("Cmd+9", "Ctrl+9"),
            scope: mark("Global"),
        },
        ShortcutEntry {
            id: "next_tab",
            action: mark("Next Tab"),
            keys: "Ctrl+Tab / Ctrl+PageDown / Alt+]",
            scope: mark("Global"),
        },
        ShortcutEntry {
            id: "prev_tab",
            action: mark("Previous Tab"),
            keys: "Ctrl+Shift+Tab / Ctrl+PageUp / Alt+[",
            scope: mark("Global"),
        },
        ShortcutEntry {
            id: "new_tab",
            action: mark("New Tab"),
            keys: os_chord("Cmd+T", "Ctrl+Shift+T"),
            scope: mark("Global"),
        },
        ShortcutEntry {
            id: "split_right",
            action: mark("Split Right"),
            keys: os_chord("Cmd+D", "Ctrl+Shift+O"),
            scope: mark("Global"),
        },
        ShortcutEntry {
            id: "split_down",
            action: mark("Split Down"),
            keys: os_chord("Cmd+Shift+J", "Ctrl+Shift+J"),
            scope: mark("Global"),
        },
        ShortcutEntry {
            id: "close_tab",
            action: mark("Close Tab"),
            keys: os_chord("Cmd+Shift+W", "Ctrl+Shift+W"),
            scope: mark("Global"),
        },
        ShortcutEntry {
            id: "zoom_pane",
            action: mark("Zoom Pane"),
            keys: os_chord("Cmd+Shift+M", "Ctrl+Shift+M"),
            scope: mark("Global"),
        },
        ShortcutEntry {
            id: "rename_tab",
            action: mark("Rename Tab"),
            keys: "F2",
            scope: mark("Global"),
        },
        ShortcutEntry {
            id: "focus_pane_left",
            action: mark("Focus Pane Left"),
            keys: "Alt+H / Alt+Left",
            scope: mark("Global"),
        },
        ShortcutEntry {
            id: "focus_pane_right",
            action: mark("Focus Pane Right"),
            keys: "Alt+L / Alt+Right",
            scope: mark("Global"),
        },
        ShortcutEntry {
            id: "focus_pane_up",
            action: mark("Focus Pane Up"),
            keys: "Alt+K",
            scope: mark("Global"),
        },
        ShortcutEntry {
            id: "focus_pane_down",
            action: mark("Focus Pane Down"),
            keys: "Alt+J",
            scope: mark("Global"),
        },
        ShortcutEntry {
            id: "swap_pane_left",
            action: mark("Swap Pane Left"),
            keys: "Alt+Shift+H",
            scope: mark("Global"),
        },
        ShortcutEntry {
            id: "swap_pane_right",
            action: mark("Swap Pane Right"),
            keys: "Alt+Shift+L",
            scope: mark("Global"),
        },
        ShortcutEntry {
            id: "swap_pane_up",
            action: mark("Swap Pane Up"),
            keys: "Alt+Shift+K",
            scope: mark("Global"),
        },
        ShortcutEntry {
            id: "swap_pane_down",
            action: mark("Swap Pane Down"),
            keys: "Alt+Shift+J",
            scope: mark("Global"),
        },
        ShortcutEntry {
            id: "next_agent",
            action: mark("Next Agent"),
            keys: "Alt+Down",
            scope: mark("Global"),
        },
        ShortcutEntry {
            id: "prev_agent",
            action: mark("Previous Agent"),
            keys: "Alt+Up",
            scope: mark("Global"),
        },
        ShortcutEntry {
            id: "export_data",
            action: mark("Export Data"),
            keys: os_chord("Cmd+Shift+X", "Ctrl+Shift+X"),
            scope: mark("Global"),
        },
        ShortcutEntry {
            id: "import_file",
            action: mark("Import File"),
            keys: os_chord("Cmd+Shift+I", "Ctrl+Shift+I"),
            scope: mark("Global"),
        },
        ShortcutEntry {
            id: "open_er_diagram",
            action: mark("Open ER Diagram"),
            keys: ER_DIAGRAM_SHORTCUT_LABEL,
            scope: mark("Global"),
        },
        ShortcutEntry {
            id: "open_compare_sync",
            action: mark("Open Compare & Sync"),
            keys: COMPARE_SYNC_SHORTCUT_LABEL,
            scope: mark("Global"),
        },
        ShortcutEntry {
            id: "",
            action: mark("Close Overlay / Modal"),
            keys: "Esc",
            scope: mark("Global"),
        },
        ShortcutEntry {
            id: "run_query",
            action: mark("Run Query"),
            keys: os_chord("Cmd+Enter", "Ctrl+Enter"),
            scope: mark("Query"),
        },
        ShortcutEntry {
            id: "run_all_queries",
            action: mark("Run All Queries"),
            keys: os_chord("Cmd+Shift+Enter", "Ctrl+Shift+Enter"),
            scope: mark("Query"),
        },
        ShortcutEntry {
            id: "save_query",
            action: mark("Save Query"),
            keys: os_chord("Cmd+S", "Ctrl+S"),
            scope: mark("Query"),
        },
        ShortcutEntry {
            id: "format_query",
            action: mark("Format SQL"),
            keys: os_chord("Cmd+Shift+L", "Ctrl+Shift+L"),
            scope: mark("Query"),
        },
        ShortcutEntry {
            id: "explain_query",
            action: mark("Explain Query"),
            keys: os_chord("Cmd+E", "Ctrl+E"),
            scope: mark("Query"),
        },
        ShortcutEntry {
            id: "explain_analyze",
            action: mark("Explain Analyze"),
            keys: os_chord("Cmd+Shift+E", "Ctrl+Shift+E"),
            scope: mark("Query"),
        },
        ShortcutEntry {
            id: "toggle_history",
            action: mark("Toggle Query History"),
            keys: os_chord("Cmd+Y", "Ctrl+Shift+H"),
            scope: mark("Query"),
        },
        ShortcutEntry {
            id: "",
            action: mark("Navigate Grid Cells"),
            keys: "Arrow Keys",
            scope: mark("Grid"),
        },
        ShortcutEntry {
            id: "",
            action: mark("Toggle Cell Inspector"),
            keys: "Space",
            scope: mark("Grid"),
        },
        ShortcutEntry {
            id: "",
            action: mark("Copy Cell / Selected Rows"),
            keys: COPY_SHORTCUT_LABEL,
            scope: mark("Grid"),
        },
        ShortcutEntry {
            id: "find_in_grid",
            action: mark("Find & Replace"),
            keys: os_chord("Cmd+F", "Ctrl+F"),
            scope: mark("Grid"),
        },
        ShortcutEntry {
            id: "commit_staged",
            action: mark("Commit Staged Edits"),
            keys: os_chord("Cmd+S", "Ctrl+S"),
            scope: mark("Grid"),
        },
        ShortcutEntry {
            id: "undo_staged",
            action: mark("Undo Staged Edit"),
            keys: os_chord("Cmd+Z", "Ctrl+Z"),
            scope: mark("Grid"),
        },
        ShortcutEntry {
            id: "",
            action: mark("Delete Selected Rows"),
            keys: DELETE_SHORTCUT_LABEL,
            scope: mark("Grid"),
        },
        ShortcutEntry {
            id: "peek_reference",
            action: mark("Peek Foreign Key (Table)"),
            keys: PEEK_SHORTCUT_LABEL,
            scope: mark("Grid"),
        },
        ShortcutEntry {
            id: "",
            action: mark("Peek Foreign Key (Query Result)"),
            keys: QUERY_PEEK_SHORTCUT_LABEL,
            scope: mark("Grid"),
        },
        ShortcutEntry {
            id: "refresh_er",
            action: mark("Refresh ER Diagram"),
            keys: os_chord("Cmd+R", "Ctrl+R"),
            scope: mark("ER Diagram"),
        },
    ]
}

/// Filters [`shortcut_reference_entries`] case-insensitively across `action`, effective `keys`,
/// and `scope`.
pub fn filter_shortcut_entries(
    query: &str,
    overrides: &BTreeMap<String, String>,
) -> Vec<ShortcutEntry> {
    let trimmed = query.trim().to_lowercase();
    let entries = shortcut_reference_entries();
    if trimmed.is_empty() {
        return entries;
    }
    let terms: Vec<&str> = trimmed.split_whitespace().collect();
    entries
        .into_iter()
        .filter(|entry| {
            let action = format!("{}\n{}", tr(entry.action), entry.action).to_lowercase();
            let keys = effective_shortcut_label(entry, overrides).to_lowercase();
            let scope = format!("{}\n{}", tr(entry.scope), entry.scope).to_lowercase();
            terms
                .iter()
                .all(|t| action.contains(t) || keys.contains(t) || scope.contains(t))
        })
        .collect()
}

/// Checks whether binding `id` to `binding` collides with another entry's effective shortcut
/// in an overlapping scope (same scope, or either entry is `Global`).
pub fn find_shortcut_conflict(
    id: &str,
    binding: &str,
    overrides: &BTreeMap<String, String>,
) -> Option<ShortcutEntry> {
    let entries = shortcut_reference_entries();
    let target_scope = entries.iter().find(|e| e.id == id)?.scope;
    let formatted = format_binding_label(binding).to_lowercase();
    entries.into_iter().find(|entry| {
        if entry.id == id {
            return false;
        }
        let scopes_overlap =
            entry.scope == target_scope || entry.scope == "Global" || target_scope == "Global";
        if !scopes_overlap {
            return false;
        }
        let eff = effective_shortcut_label(entry, overrides).to_lowercase();
        eff.split('/').any(|part| part.trim() == formatted)
    })
}

/// Snapshot of non-Manta keybindings (e.g. `gpui_kit` widget defaults) captured before Manta
/// registers its own shortcuts, so live rebinding can rebuild cleanly without losing widget keys.
struct BaselineKeyBindings(Vec<KeyBinding>);

impl Global for BaselineKeyBindings {}

fn default_bindings_filtered(overridden: &std::collections::HashSet<&str>) -> Vec<KeyBinding> {
    let has = |id: &str| overridden.contains(id);
    let mut out = Vec::new();
    if !has("open_palette") {
        out.push(app_binding("ctrl-k", OpenPalette));
        out.push(app_binding("ctrl-shift-p", OpenPalette));
    }
    if !has("open_table") {
        out.push(app_binding("ctrl-o", OpenTable));
    }
    if !has("new_query") {
        out.push(app_binding("ctrl-n", NewQuery));
    }
    if !has("open_approvals") {
        out.push(app_binding("ctrl-shift-a", OpenApprovals));
    }
    if !has("toggle_explorer") {
        out.push(app_binding("ctrl-b", ToggleExplorer));
    }
    if !has("toggle_right_dock") {
        out.push(app_binding("ctrl-shift-b", ToggleRightDock));
    }
    if !has("close_pane") {
        out.push(app_binding("ctrl-w", ClosePane));
    }
    if !has("export_data") {
        out.push(app_binding(EXPORT_KEYS, ExportData));
    }
    if !has("import_file") {
        out.push(app_binding(IMPORT_KEYS, ImportFile));
    }
    if !has("open_er_diagram") {
        out.push(app_binding(ER_DIAGRAM_KEYS, OpenErDiagram));
    }
    if !has("open_compare_sync") {
        out.push(app_binding(COMPARE_SYNC_KEYS, OpenCompareSync));
    }
    if !has("open_settings") {
        out.push(app_binding(SETTINGS_KEYS, OpenSettings));
    }
    if !has("open_shortcuts") {
        out.push(app_binding(SHORTCUTS_KEYS, OpenShortcuts));
    }
    let (zoom_in, zoom_in_alt, zoom_out, zoom_reset) = zoom_chords_for(cfg!(target_os = "macos"));
    if !has("zoom_in") {
        out.push(app_binding(zoom_in, ZoomIn));
        out.push(app_binding(zoom_in_alt, ZoomIn));
    }
    if !has("zoom_out") {
        out.push(app_binding(zoom_out, ZoomOut));
    }
    if !has("zoom_reset") {
        out.push(app_binding(zoom_reset, ZoomReset));
    }
    out.extend(
        tab_pane_defaults()
            .into_iter()
            .filter(|(id, _)| !has(id))
            .map(|(_, b)| b),
    );
    out.extend([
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
        KeyBinding::new("left", SelectLeft, Some(ENGINE_PICKER)),
        KeyBinding::new("right", SelectRight, Some(ENGINE_PICKER)),
        KeyBinding::new("enter", ConfirmSelection, Some(ENGINE_PICKER)),
    ]);
    if !has("save_query") {
        out.push(KeyBinding::new(
            SAVE_QUERY_KEYS,
            SaveQuery,
            Some(QUERY_VIEW),
        ));
    }
    if !has("run_query") {
        out.push(KeyBinding::new(RUN_KEYS, RunQuery, Some(QUERY_VIEW)));
    }
    if !has("run_all_queries") {
        out.push(KeyBinding::new(
            RUN_ALL_KEYS,
            RunAllQueries,
            Some(QUERY_VIEW),
        ));
    }
    if !has("format_query") {
        out.push(KeyBinding::new(
            FORMAT_QUERY_KEYS,
            FormatQuery,
            Some(QUERY_VIEW),
        ));
    }
    if !has("explain_query") {
        out.push(KeyBinding::new(
            EXPLAIN_KEYS,
            ExplainQuery,
            Some(QUERY_VIEW),
        ));
    }
    if !has("explain_analyze") {
        out.push(KeyBinding::new(
            EXPLAIN_ANALYZE_KEYS,
            ExplainAnalyzeQuery,
            Some(QUERY_VIEW),
        ));
    }
    if !has("toggle_history") {
        out.push(KeyBinding::new(
            HISTORY_KEYS,
            ToggleHistory,
            Some(QUERY_VIEW),
        ));
    }
    out.extend([
        KeyBinding::new("up", SelectPrev, Some(HISTORY_DRAWER)),
        KeyBinding::new("down", SelectNext, Some(HISTORY_DRAWER)),
        KeyBinding::new("enter", ConfirmSelection, Some(HISTORY_LIST)),
        KeyBinding::new("delete", DeleteHistoryRun, Some(HISTORY_LIST)),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-backspace", DeleteHistoryRun, Some(HISTORY_LIST)),
        KeyBinding::new(COPY_KEYS, CopyHistoryRun, Some(HISTORY_LIST)),
    ]);
    if !has("peek_reference") {
        out.push(KeyBinding::new(PEEK_KEYS, PeekReference, Some(TABLE_GRID)));
    }
    out.push(KeyBinding::new("space", ToggleInspector, Some(TABLE_GRID)));
    if !has("commit_staged") {
        out.push(KeyBinding::new(
            COMMIT_STAGED_KEYS,
            CommitStaged,
            Some(STAGED_EDITS),
        ));
        out.push(KeyBinding::new(
            COMMIT_STAGED_KEYS,
            CommitStaged,
            Some(CELL_INSPECTOR),
        ));
    }
    out.push(KeyBinding::new(COPY_KEYS, CopyGridCell, Some(TABLE_GRID)));
    if !has("find_in_grid") {
        out.push(KeyBinding::new(FIND_KEYS, FindInGrid, Some(TABLE_GRID)));
        out.push(KeyBinding::new(
            FIND_KEYS,
            FindInGrid,
            Some(QUERY_RESULT_GRID),
        ));
    }
    if !has("undo_staged") {
        out.push(KeyBinding::new(UNDO_KEYS, UndoStaged, Some(STAGED_EDITS)));
    }
    out.extend([
        KeyBinding::new("delete", DeleteGridRows, Some(TABLE_GRID)),
        KeyBinding::new("up", SelectCellUp, Some(TABLE_GRID)),
        KeyBinding::new("down", SelectCellDown, Some(TABLE_GRID)),
        KeyBinding::new("left", SelectCellLeft, Some(TABLE_GRID)),
        KeyBinding::new("right", SelectCellRight, Some(TABLE_GRID)),
        KeyBinding::new(SELECT_ALL_KEYS, SelectAllGridCells, Some(TABLE_GRID)),
        KeyBinding::new("shift-up", ExtendSelectionUp, Some(TABLE_GRID)),
        KeyBinding::new("shift-down", ExtendSelectionDown, Some(TABLE_GRID)),
        KeyBinding::new("shift-left", ExtendSelectionLeft, Some(TABLE_GRID)),
        KeyBinding::new("shift-right", ExtendSelectionRight, Some(TABLE_GRID)),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-backspace", DeleteGridRows, Some(TABLE_GRID)),
        KeyBinding::new(COPY_KEYS, CopyGridCell, Some(QUERY_RESULT_GRID)),
        KeyBinding::new("space", ToggleInspector, Some(QUERY_RESULT_GRID)),
        KeyBinding::new("up", SelectCellUp, Some(QUERY_RESULT_GRID)),
        KeyBinding::new("down", SelectCellDown, Some(QUERY_RESULT_GRID)),
        KeyBinding::new("left", SelectCellLeft, Some(QUERY_RESULT_GRID)),
        KeyBinding::new("right", SelectCellRight, Some(QUERY_RESULT_GRID)),
        KeyBinding::new(SELECT_ALL_KEYS, SelectAllGridCells, Some(QUERY_RESULT_GRID)),
        KeyBinding::new("shift-up", ExtendSelectionUp, Some(QUERY_RESULT_GRID)),
        KeyBinding::new("shift-down", ExtendSelectionDown, Some(QUERY_RESULT_GRID)),
        KeyBinding::new("shift-left", ExtendSelectionLeft, Some(QUERY_RESULT_GRID)),
        KeyBinding::new("shift-right", ExtendSelectionRight, Some(QUERY_RESULT_GRID)),
    ]);
    if !has("refresh_er") {
        out.push(KeyBinding::new(
            REFRESH_ER_KEYS,
            RefreshErDiagram,
            Some(ER_DIAGRAM),
        ));
    }
    out
}

/// Builds Manta's full effective keybindings with valid `overrides` replacing defaults and
/// appended last so overrides win under GPUI's last-bound-wins order.
pub fn effective_key_bindings(overrides: &BTreeMap<String, String>, cx: &App) -> Vec<KeyBinding> {
    let mut custom = Vec::new();
    let mut overridden = std::collections::HashSet::new();
    for (id, keys) in overrides {
        let mut added = false;
        let binding = match id.as_str() {
            "open_palette" => load_app_override(keys, Box::new(OpenPalette), cx),
            "open_table" => load_app_override(keys, Box::new(OpenTable), cx),
            "new_query" => load_app_override(keys, Box::new(NewQuery), cx),
            "open_approvals" => load_app_override(keys, Box::new(OpenApprovals), cx),
            "toggle_explorer" => load_app_override(keys, Box::new(ToggleExplorer), cx),
            "toggle_right_dock" => load_app_override(keys, Box::new(ToggleRightDock), cx),
            "close_pane" => load_app_override(keys, Box::new(ClosePane), cx),
            "export_data" => load_app_override(keys, Box::new(ExportData), cx),
            "import_file" => load_app_override(keys, Box::new(ImportFile), cx),
            "open_er_diagram" => load_app_override(keys, Box::new(OpenErDiagram), cx),
            "open_compare_sync" => load_app_override(keys, Box::new(OpenCompareSync), cx),
            "open_settings" => load_app_override(keys, Box::new(OpenSettings), cx),
            "open_shortcuts" => load_app_override(keys, Box::new(OpenShortcuts), cx),
            "zoom_in" => load_app_override(keys, Box::new(ZoomIn), cx),
            "zoom_out" => load_app_override(keys, Box::new(ZoomOut), cx),
            "zoom_reset" => load_app_override(keys, Box::new(ZoomReset), cx),
            "rename_tab" => load_app_override_in(keys, Box::new(RenameTab), true, cx),
            id if tab_pane_action(id).is_some() => {
                load_app_override(keys, tab_pane_action(id).unwrap(), cx)
            }
            "save_query" => load_dynamic_binding(keys, Box::new(SaveQuery), Some(QUERY_VIEW), cx),
            "run_query" => load_dynamic_binding(keys, Box::new(RunQuery), Some(QUERY_VIEW), cx),
            "run_all_queries" => {
                load_dynamic_binding(keys, Box::new(RunAllQueries), Some(QUERY_VIEW), cx)
            }
            "format_query" => {
                load_dynamic_binding(keys, Box::new(FormatQuery), Some(QUERY_VIEW), cx)
            }
            "explain_query" => {
                load_dynamic_binding(keys, Box::new(ExplainQuery), Some(QUERY_VIEW), cx)
            }
            "explain_analyze" => {
                load_dynamic_binding(keys, Box::new(ExplainAnalyzeQuery), Some(QUERY_VIEW), cx)
            }
            "toggle_history" => {
                load_dynamic_binding(keys, Box::new(ToggleHistory), Some(QUERY_VIEW), cx)
            }
            "peek_reference" => {
                load_dynamic_binding(keys, Box::new(PeekReference), Some(TABLE_GRID), cx)
            }
            "commit_staged" => {
                if let Some(b) =
                    load_dynamic_binding(keys, Box::new(CommitStaged), Some(CELL_INSPECTOR), cx)
                {
                    custom.push(b);
                    added = true;
                }
                load_dynamic_binding(keys, Box::new(CommitStaged), Some(STAGED_EDITS), cx)
            }
            "find_in_grid" => {
                if let Some(b) =
                    load_dynamic_binding(keys, Box::new(FindInGrid), Some(QUERY_RESULT_GRID), cx)
                {
                    custom.push(b);
                    added = true;
                }
                load_dynamic_binding(keys, Box::new(FindInGrid), Some(TABLE_GRID), cx)
            }
            "undo_staged" => {
                load_dynamic_binding(keys, Box::new(UndoStaged), Some(STAGED_EDITS), cx)
            }
            "refresh_er" => {
                load_dynamic_binding(keys, Box::new(RefreshErDiagram), Some(ER_DIAGRAM), cx)
            }
            _ => None,
        };
        if let Some(b) = binding {
            custom.push(b);
            added = true;
        }
        if added {
            overridden.insert(id.as_str());
        }
    }
    let mut all = default_bindings_filtered(&overridden);
    all.extend(custom);
    all
}

/// Registers [`key_bindings`]; call once at startup after `gpui_kit::init(cx)`.
pub fn bind_keys(cx: &mut App) {
    if cx.try_global::<BaselineKeyBindings>().is_none() {
        let base = cx.key_bindings().borrow().bindings().cloned().collect();
        cx.set_global(BaselineKeyBindings(base));
    }
    cx.bind_keys(key_bindings());
}

/// Rebuilds the live GPUI keymap from baseline widget bindings + effective Manta bindings so
/// custom overrides and resets take effect immediately without restart.
pub fn rebind_keys(overrides: &BTreeMap<String, String>, cx: &mut App) {
    let baseline = cx
        .try_global::<BaselineKeyBindings>()
        .map(|b| b.0.clone())
        .unwrap_or_default();
    let effective = effective_key_bindings(overrides, cx);
    cx.clear_key_bindings();
    if !baseline.is_empty() {
        cx.bind_keys(baseline);
    }
    cx.bind_keys(effective);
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
    fn grid_select_all_and_extend_bindings_are_grid_scoped() {
        for bindings in [key_bindings(), default_bindings_filtered(&Default::default())] {
            let mut seen = 0;
            for b in &bindings {
                let id = b.action().type_id();
                if id == SelectAllGridCells.type_id() || id == ExtendSelectionDown.type_id() {
                    seen += 1;
                    let ctx = b.predicate().map(|p| p.to_string());
                    assert!(
                        matches!(ctx.as_deref(), Some(TABLE_GRID | QUERY_RESULT_GRID)),
                        "{ctx:?}"
                    );
                }
            }
            assert_eq!(seen, 4);
        }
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
        let undo_chord = if cfg!(target_os = "macos") {
            "cmd-z"
        } else {
            "ctrl-z"
        };
        assert_eq!(STAGED_EDITS, format!("{TABLE_GRID} || {KEY_VALUE}"));
        assert!(has_binding(
            commit_chord,
            STAGED_EDITS,
            CommitStaged.type_id()
        ));
        assert!(has_binding(undo_chord, STAGED_EDITS, UndoStaged.type_id()));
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

    #[test]
    fn custom_shortcut_overrides_apply_and_fallback_on_invalid() {
        let mut overrides = BTreeMap::new();
        overrides.insert("open_table".into(), "ctrl-shift-t".into());
        overrides.insert("new_query".into(), "not-a-valid-chord---".into());

        assert_eq!(
            effective_binding(&overrides, "open_table", "ctrl-o"),
            "ctrl-shift-t"
        );
        assert_eq!(
            effective_binding(&overrides, "new_query", "ctrl-n"),
            "ctrl-n"
        );
        assert_eq!(format_binding_label("ctrl-shift-t"), "Ctrl+Shift+T");

        let entry = shortcut_reference_entries()
            .into_iter()
            .find(|e| e.id == "open_table")
            .unwrap();
        assert_eq!(effective_shortcut_label(&entry, &overrides), "Ctrl+Shift+T");

        let ks = parse_dynamic_keystroke("ctrl-shift-k").unwrap();
        assert_eq!(keystroke_to_binding(&ks).as_deref(), Some("ctrl-shift-k"));
    }

    #[test]
    fn bare_unmodified_keys_are_rejected_for_rebind() {
        assert!(keystroke_to_binding(&Keystroke::parse("a").unwrap()).is_none());
        assert!(keystroke_to_binding(&Keystroke::parse("space").unwrap()).is_none());
        assert!(keystroke_to_binding(&Keystroke::parse("enter").unwrap()).is_none());
        assert_eq!(
            keystroke_to_binding(&Keystroke::parse("f5").unwrap()).as_deref(),
            Some("f5")
        );
        assert_eq!(
            keystroke_to_binding(&Keystroke::parse("ctrl-k").unwrap()).as_deref(),
            Some("ctrl-k")
        );
    }

    #[test]
    fn filter_shortcut_entries_matches_custom_override_labels() {
        let mut overrides = BTreeMap::new();
        overrides.insert("open_table".into(), "ctrl-shift-t".into());
        let matches = filter_shortcut_entries("ctrl+shift+t", &overrides);
        assert!(matches.iter().any(|e| e.id == "open_table"));
    }

    #[test]
    fn find_shortcut_conflict_detects_same_scope_collision() {
        let overrides = BTreeMap::new();
        let conflict = find_shortcut_conflict("open_table", "ctrl-n", &overrides);
        assert_eq!(conflict.map(|e| e.id), Some("new_query"));
        assert!(find_shortcut_conflict("open_table", "ctrl-alt-9", &overrides).is_none());
    }

    #[test]
    fn zoom_shortcuts_are_bound_in_workspace_for_macos_and_other() {
        for chord in [
            "ctrl-=", "ctrl-+", "ctrl--", "ctrl-0", "cmd-=", "cmd-+", "cmd--", "cmd-0",
        ] {
            assert!(
                allowed_in_terminal(&Keystroke::parse(chord).unwrap()),
                "{chord} should stay active while TERMINAL is focused"
            );
        }
        for disallowed in ["ctrl-shift-=", "ctrl-alt-0", "alt--", "ctrl-cmd-0"] {
            assert!(
                !allowed_in_terminal(&Keystroke::parse(disallowed).unwrap()),
                "{disallowed} should not bypass terminal gating"
            );
        }

        let has_workspace_binding =
            |bindings: &[KeyBinding], chord: &'static str, action_type: std::any::TypeId| {
                let ks = Keystroke::parse(chord).expect("valid keystroke");
                bindings.iter().any(|b| {
                    matches!(b.keystrokes(), [k] if *k.inner() == ks)
                        && b.predicate().is_some_and(|p| p.to_string() == WORKSPACE)
                        && b.action().type_id() == action_type
                })
            };

        let non_macos = zoom_bindings_for(false);
        assert!(has_workspace_binding(
            &non_macos,
            "ctrl-=",
            ZoomIn.type_id()
        ));
        assert!(has_workspace_binding(
            &non_macos,
            "ctrl-+",
            ZoomIn.type_id()
        ));
        assert!(has_workspace_binding(
            &non_macos,
            "ctrl--",
            ZoomOut.type_id()
        ));
        assert!(has_workspace_binding(
            &non_macos,
            "ctrl-0",
            ZoomReset.type_id()
        ));

        let macos = zoom_bindings_for(true);
        assert!(has_workspace_binding(&macos, "cmd-=", ZoomIn.type_id()));
        assert!(has_workspace_binding(&macos, "cmd-+", ZoomIn.type_id()));
        assert!(has_workspace_binding(&macos, "cmd--", ZoomOut.type_id()));
        assert!(has_workspace_binding(&macos, "cmd-0", ZoomReset.type_id()));

        let active = key_bindings();
        let (in_a, in_b, out_k, reset_k) = if cfg!(target_os = "macos") {
            ("cmd-=", "cmd-+", "cmd--", "cmd-0")
        } else {
            ("ctrl-=", "ctrl-+", "ctrl--", "ctrl-0")
        };
        assert!(has_workspace_binding(&active, in_a, ZoomIn.type_id()));
        assert!(has_workspace_binding(&active, in_b, ZoomIn.type_id()));
        assert!(has_workspace_binding(&active, out_k, ZoomOut.type_id()));
        assert!(has_workspace_binding(&active, reset_k, ZoomReset.type_id()));

        let entries = shortcut_reference_entries();
        assert!(entries.iter().any(|e| e.id == "zoom_in"));
        assert!(entries.iter().any(|e| e.id == "zoom_out"));
        assert!(entries.iter().any(|e| e.id == "zoom_reset"));

        assert_eq!(format_binding_label("ctrl--"), "Ctrl+-");
        assert_eq!(format_binding_label("cmd--"), "Cmd+-");
        let empty = BTreeMap::new();
        assert_eq!(
            find_shortcut_conflict("open_table", out_k, &empty).map(|e| e.id),
            Some("zoom_out")
        );
        assert_eq!(
            find_shortcut_conflict("open_table", in_b, &empty).map(|e| e.id),
            Some("zoom_in")
        );

        let mut overridden = std::collections::HashSet::new();
        overridden.insert("zoom_in");
        let filtered = default_bindings_filtered(&overridden);
        assert!(
            filtered
                .iter()
                .all(|b| b.action().type_id() != ZoomIn.type_id())
        );
        assert!(
            filtered
                .iter()
                .any(|b| b.action().type_id() == ZoomOut.type_id())
        );
        assert!(
            filtered
                .iter()
                .any(|b| b.action().type_id() == ZoomReset.type_id())
        );
    }

    #[test]
    fn tab_pane_defaults_actions_and_reference_agree() {
        let defaults = tab_pane_defaults();
        let ids: std::collections::BTreeSet<&str> = defaults.iter().map(|(id, _)| *id).collect();
        assert_eq!(ids.len(), 27);
        for (id, binding) in &defaults {
            let action = tab_pane_action(id).unwrap_or_else(|| panic!("{id} has no action"));
            assert!(binding.action().partial_eq(&*action), "{id}");
        }
        let reference: std::collections::BTreeSet<&str> = shortcut_reference_entries()
            .iter()
            .map(|e| e.id)
            .filter(|id| tab_pane_action(id).is_some())
            .collect();
        assert_eq!(reference, ids);
    }

    #[test]
    fn f2_and_macos_option_letters_stay_out_of_text_inputs() {
        let ks = |keys| Keystroke::parse(keys).unwrap();
        assert_eq!(
            app_context(&ks("f2"), true, false),
            "Workspace && !Terminal && !Input"
        );
        assert_eq!(app_context(&ks("alt-l"), false, false), "Workspace");
        assert_eq!(
            app_context(&ks("alt-l"), false, true),
            "Workspace && !Input"
        );
        assert_eq!(
            app_context(&ks("alt-shift-]"), false, true),
            "Workspace && !Terminal && !Input"
        );
        assert_eq!(app_context(&ks("alt-left"), false, true), "Workspace");
    }
}
