//! GPUI-free model of the command palette (Ctrl+K): its items, what choosing one does, and
//! the search that filters and ranks them. The view lives in the binary
//! (`views/command_palette.rs`).

use std::path::PathBuf;

use manta_core::agent::AgentId;
use manta_core::connection::WorktreeKey;
use manta_core::driver::RoutineInfo;

use super::shortcuts::{
    SETTINGS_SHORTCUT_LABEL, SHORTCUTS_SHORTCUT_LABEL, ZOOM_IN_SHORTCUT_LABEL,
    ZOOM_OUT_SHORTCUT_LABEL, ZOOM_RESET_SHORTCUT_LABEL,
};
use crate::state::TabId;

/// Most rows the palette shows for one query.
pub const MAX_RESULTS: usize = 50;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaletteKind {
    Connection,
    Database,
    Table,
    View,
    Routine,
    Tab,
    Agent,
    Action,
}

/// An app command reachable from the palette (some also from a shortcut).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppAction {
    NewQuery,
    NewTable,
    NewConnection,
    LaunchAgent(AgentId),
    /// Opens Settings directly on the AI Agents tab.
    OpenAiAgentSettings,
    OpenApprovals,
    Reconnect,
    Refresh,
    ThemeLight,
    ThemeDark,
    ThemeSystem,
    /// Opens Settings → Appearance to browse and switch themes.
    SwitchTheme,
    /// Opens Settings → Appearance to import a Manta or VS Code JSONC theme.
    ImportTheme,
    /// Increases the global UI scale by one step.
    ZoomIn,
    /// Decreases the global UI scale by one step.
    ZoomOut,
    /// Resets the global UI scale to 100%.
    ZoomReset,
    /// Collapses or reopens the unified Explorer sidebar.
    ToggleExplorer,
    /// Opens or closes the unified right dock.
    ToggleRightDock,
    /// Opens the Connection Hub view.
    OpenConnectionHub,
    /// Toggles compact grid density.
    ToggleCompactDensity,
    /// Opens the Export dialog of the active Table or Query tab.
    Export,
    /// Opens the Import file picker for the active database.
    Import,
    /// Opens the Built-in MCP Server configuration dialog (Unix).
    OpenMcpServer,
    /// Opens the Import Connections modal on the Database Client tab.
    ImportConnections,
    /// Opens the Import Connections modal on the Detect from Project tab.
    DetectProjectConnections,
    /// Opens the Backup & Restore modal on the Backup tab for the active database.
    BackupDatabase,
    /// Opens the Backup & Restore modal on the Restore tab for the active database.
    RestoreDatabase,
    /// Opens the ER Diagram tab for the active database.
    OpenErDiagram,
    /// Opens the Compare & Sync tab for the active database.
    OpenCompareSync,
    /// Opens the Server Dashboard & Maintenance tab for the active database.
    OpenServerDashboard,
    /// Opens an interactive native database CLI terminal (`psql`, `mysql`, `sqlite3`, `duckdb`).
    OpenDbCli,
    /// Opens a standalone CSV/TSV/JSON/JSONL/XLSX file without a database connection.
    OpenDataFile,
    /// Opens the `.manta` bundle export/import and Linked Connection Folders dialog.
    OpenMantaBundle,
    /// Opens the Credential Profiles & Reusable SSH Tunnel Profiles dialog.
    OpenProfiles,
    /// Opens the Cloud Auth, AWS RDS Discovery, Cloud SQL / Cloudflare Access / SOCKS5 dialog.
    OpenCloudDiscovery,
    /// Links a local SQL folder to the active worktree.
    LinkSqlFolder,
    /// Opens the Settings dialog.
    OpenSettings,
    /// Opens the Keyboard Shortcuts reference dialog.
    OpenShortcuts,
    /// Opens the tab row's menu of settled tabs.
    ShowSettledTabs,
}

impl AppAction {
    /// Shortcut label shown on the action's row.
    pub fn shortcut(&self) -> Option<&'static str> {
        match self {
            Self::NewQuery => Some("Ctrl+N"),
            Self::OpenApprovals => Some("Ctrl+Shift+A"),
            Self::ToggleExplorer => Some("Ctrl+B"),
            Self::ToggleRightDock => Some("Ctrl+Shift+B"),
            Self::Export => Some("Ctrl+Shift+X"),
            Self::Import => Some("Ctrl+Shift+I"),
            Self::OpenErDiagram => Some("Ctrl+Shift+D"),
            Self::OpenCompareSync => Some("Ctrl+Shift+Y"),
            Self::OpenSettings => Some(SETTINGS_SHORTCUT_LABEL),
            Self::OpenShortcuts => Some(SHORTCUTS_SHORTCUT_LABEL),
            Self::ZoomIn => Some(ZOOM_IN_SHORTCUT_LABEL),
            Self::ZoomOut => Some(ZOOM_OUT_SHORTCUT_LABEL),
            Self::ZoomReset => Some(ZOOM_RESET_SHORTCUT_LABEL),
            _ => None,
        }
    }
}

/// What choosing a palette item does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PaletteTarget {
    SelectConnection(String),
    SelectWorktree(WorktreeKey),
    /// Opens (or shows) the object's Table tab; the string is a driver object reference.
    OpenObject(WorktreeKey, String),
    /// Opens (or shows) the routine's tab.
    OpenRoutine(WorktreeKey, RoutineInfo),
    ActivateTab(WorktreeKey, TabId),
    /// Shows the agent's tab and focuses its terminal (by `agent_session_id`).
    FocusAgent(String),
    /// Opens a saved query by ID in the given worktree.
    OpenSavedQuery(WorktreeKey, String),
    /// Opens a `.sql` file from a linked SQL folder in the given worktree.
    OpenLinkedSql(WorktreeKey, PathBuf),
    Action(AppAction),
}

impl PaletteTarget {
    /// Agent tab `tab` of `key`: a running agent gets its terminal focused; an asleep or
    /// exited one has no terminal, so its tab is shown (which wakes an asleep one).
    pub fn agent_tab(running: bool, key: &WorktreeKey, tab: TabId, session_id: &str) -> Self {
        if running {
            Self::FocusAgent(session_id.to_string())
        } else {
            Self::ActivateTab(key.clone(), tab)
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaletteItem {
    pub title: String,
    /// Muted context shown right of the title (e.g. `connection · database`).
    pub subtitle: Option<String>,
    pub kind: PaletteKind,
    pub target: PaletteTarget,
}

/// Indices into `items` of the matches for `query`, best first, at most [`MAX_RESULTS`].
///
/// Only items of kind `filter` take part when it is set. A non-empty query keeps the items
/// whose title contains it as a case-insensitive subsequence, ranked exact prefix, then
/// word-start, then any subsequence, then shorter title, then the order of `items`. An empty
/// query lists the actions first, then the other items in their given order.
pub fn search(items: &[PaletteItem], query: &str, filter: Option<PaletteKind>) -> Vec<usize> {
    let query = query.trim().to_lowercase();
    let candidates = items
        .iter()
        .enumerate()
        .filter(|(_, item)| filter.is_none_or(|kind| item.kind == kind));
    if query.is_empty() {
        let (actions, rest): (Vec<_>, Vec<_>) =
            candidates.partition(|(_, item)| item.kind == PaletteKind::Action);
        return actions
            .into_iter()
            .chain(rest)
            .map(|(i, _)| i)
            .take(MAX_RESULTS)
            .collect();
    }
    let mut ranked: Vec<(u8, usize, usize)> = candidates
        .filter_map(|(i, item)| {
            let title = item.title.to_lowercase();
            match_rank(&title, &query).map(|rank| (rank, title.chars().count(), i))
        })
        .collect();
    ranked.sort_unstable();
    ranked
        .into_iter()
        .map(|(.., i)| i)
        .take(MAX_RESULTS)
        .collect()
}

/// 0 = `title` starts with `query`, 1 = a word of `title` does, 2 = `query` is a subsequence
/// of `title`; `None` = no match. Both are already lowercase.
fn match_rank(title: &str, query: &str) -> Option<u8> {
    if title.starts_with(query) {
        return Some(0);
    }
    let mut prev_alnum = false;
    for (i, c) in title.char_indices() {
        let alnum = c.is_alphanumeric();
        if alnum && !prev_alnum && title[i..].starts_with(query) {
            return Some(1);
        }
        prev_alnum = alnum;
    }
    let mut rest = title.chars();
    query.chars().all(|q| rest.any(|c| c == q)).then_some(2)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn export_action_has_shortcut_label() {
        assert_eq!(AppAction::Export.shortcut(), Some("Ctrl+Shift+X"));
    }

    #[test]
    fn open_er_diagram_action_has_shortcut_and_ranks() {
        assert_eq!(AppAction::OpenErDiagram.shortcut(), Some("Ctrl+Shift+D"));
        let items = vec![
            PaletteItem {
                title: "Open ER Diagram".into(),
                subtitle: None,
                kind: PaletteKind::Action,
                target: PaletteTarget::Action(AppAction::OpenErDiagram),
            },
            PaletteItem {
                title: "ER Diagram".into(),
                subtitle: None,
                kind: PaletteKind::Action,
                target: PaletteTarget::Action(AppAction::OpenErDiagram),
            },
        ];
        assert_eq!(search(&items, "er diagram", None), [1, 0]);
    }

    #[test]
    fn open_compare_sync_action_has_shortcut_and_ranks() {
        assert_eq!(AppAction::OpenCompareSync.shortcut(), Some("Ctrl+Shift+Y"));
        let items = vec![
            PaletteItem {
                title: "Open Compare & Sync".into(),
                subtitle: None,
                kind: PaletteKind::Action,
                target: PaletteTarget::Action(AppAction::OpenCompareSync),
            },
            PaletteItem {
                title: "Compare & Sync".into(),
                subtitle: None,
                kind: PaletteKind::Action,
                target: PaletteTarget::Action(AppAction::OpenCompareSync),
            },
        ];
        assert_eq!(search(&items, "compare", None), [1, 0]);
    }

    #[test]
    fn theme_and_zoom_actions_have_expected_shortcuts_and_rank() {
        assert_eq!(AppAction::SwitchTheme.shortcut(), None);
        assert_eq!(AppAction::ImportTheme.shortcut(), None);
        let (exp_in, exp_out, exp_reset) = if cfg!(target_os = "macos") {
            ("Cmd+=", "Cmd+-", "Cmd+0")
        } else {
            ("Ctrl+=", "Ctrl+-", "Ctrl+0")
        };
        assert_eq!(AppAction::ZoomIn.shortcut(), Some(exp_in));
        assert_eq!(AppAction::ZoomOut.shortcut(), Some(exp_out));
        assert_eq!(AppAction::ZoomReset.shortcut(), Some(exp_reset));

        let items = vec![
            PaletteItem {
                title: "Appearance: Switch Theme…".into(),
                subtitle: None,
                kind: PaletteKind::Action,
                target: PaletteTarget::Action(AppAction::SwitchTheme),
            },
            PaletteItem {
                title: "Appearance: Import Theme…".into(),
                subtitle: None,
                kind: PaletteKind::Action,
                target: PaletteTarget::Action(AppAction::ImportTheme),
            },
            PaletteItem {
                title: "Zoom In (UI Scale)".into(),
                subtitle: None,
                kind: PaletteKind::Action,
                target: PaletteTarget::Action(AppAction::ZoomIn),
            },
            PaletteItem {
                title: "Zoom Out (UI Scale)".into(),
                subtitle: None,
                kind: PaletteKind::Action,
                target: PaletteTarget::Action(AppAction::ZoomOut),
            },
            PaletteItem {
                title: "Reset UI Scale (100%)".into(),
                subtitle: None,
                kind: PaletteKind::Action,
                target: PaletteTarget::Action(AppAction::ZoomReset),
            },
        ];
        assert_eq!(search(&items, "switch theme", None), [0]);
        assert_eq!(search(&items, "import theme", None), [1]);
        assert_eq!(search(&items, "zoom", None), [2, 3]);
        assert_eq!(search(&items, "reset ui scale", None), [4]);
    }
}
