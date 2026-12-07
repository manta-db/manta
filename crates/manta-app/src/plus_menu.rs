//! GPUI-free model of the tab strip's "+" menu: its entries, their shortcut labels and the
//! search filter. The view lives in the binary (`views/plus_menu.rs`).

use std::borrow::Cow;

use manta_core::agent::{AgentId, BuiltInAgent};

/// One candidate AI agent shown in the "+" menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlusAgentItem {
    pub id: AgentId,
    pub label: Cow<'static, str>,
    pub installed: bool,
    pub is_default: bool,
}

/// What choosing a "+" menu entry does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlusAction {
    NewQuery,
    OpenTable,
    NewTable,
    Approvals,
    /// Opens an interactive native database CLI (`psql`, `mysql`, `sqlite3`, `duckdb`) tab.
    OpenDbCli,
    /// Opens the ER Diagram tab for the active database.
    OpenErDiagram,
    /// Opens the Compare & Sync tab for the active database.
    OpenCompareSync,
    /// Opens the Server Dashboard & Maintenance tab for the active database.
    OpenServerDashboard,
    /// Opens the agent as a tab of the group whose "+" was used.
    LaunchAgent {
        id: AgentId,
    },
    /// Opens Settings directly on the AI Agents tab.
    ConfigureAiAgents,
    /// Asks for a command line, then launches it like an agent.
    CustomCommand,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlusEntry {
    pub label: Cow<'static, str>,
    /// Shortcut label shown right-aligned; the bindings themselves live elsewhere.
    pub shortcut: Option<&'static str>,
    pub action: PlusAction,
    pub enabled: bool,
    /// Why a disabled entry is disabled, shown on the row.
    pub disabled_hint: Option<&'static str>,
    /// Draw a separator above this entry.
    pub separator_before: bool,
}

/// The menu's entries: workspace actions, a separator, then installed & enabled agents (keeping
/// the menu clean rather than listing 10 uninstalled CLIs), plus `Custom command`. When zero
/// agents are installed, shows disabled `Claude Code` & `Codex` hints plus `Configure AI Agents…`.
pub fn plus_menu_entries(agents: &[PlusAgentItem], read_only: bool) -> Vec<PlusEntry> {
    let action = |label: &'static str, shortcut, action| PlusEntry {
        label: Cow::Borrowed(label),
        shortcut,
        action,
        enabled: true,
        disabled_hint: None,
        separator_before: false,
    };
    let mut entries = vec![
        action("New Query", Some("Ctrl+N"), PlusAction::NewQuery),
        action("Open Table…", Some("Ctrl+O"), PlusAction::OpenTable),
        PlusEntry {
            label: Cow::Borrowed("New Table"),
            shortcut: None,
            action: PlusAction::NewTable,
            enabled: !read_only,
            disabled_hint: read_only.then_some("read-only"),
            separator_before: false,
        },
        action("Approvals", Some("Ctrl+Shift+A"), PlusAction::Approvals),
        action("DB CLI Terminal", None, PlusAction::OpenDbCli),
        action("ER Diagram", Some("Ctrl+Shift+D"), PlusAction::OpenErDiagram),
        action(
            "Compare & Sync",
            Some("Ctrl+Shift+Y"),
            PlusAction::OpenCompareSync,
        ),
        action(
            "Server Dashboard",
            None,
            PlusAction::OpenServerDashboard,
        ),
    ];

    let installed: Vec<&PlusAgentItem> = agents
        .iter()
        .filter(|a| a.installed && a.id != AgentId::AdHocCustom)
        .collect();

    if installed.is_empty() {
        for (i, builtin) in [BuiltInAgent::ClaudeCode, BuiltInAgent::Codex]
            .into_iter()
            .enumerate()
        {
            entries.push(PlusEntry {
                label: Cow::Borrowed(builtin.display_name()),
                shortcut: None,
                action: PlusAction::LaunchAgent {
                    id: AgentId::BuiltIn(builtin),
                },
                enabled: false,
                disabled_hint: Some("not found"),
                separator_before: i == 0,
            });
        }
        entries.push(PlusEntry {
            label: Cow::Borrowed("Configure AI Agents…"),
            shortcut: None,
            action: PlusAction::ConfigureAiAgents,
            enabled: true,
            disabled_hint: None,
            separator_before: false,
        });
        entries.push(PlusEntry {
            label: Cow::Borrowed("Custom command"),
            shortcut: None,
            action: PlusAction::CustomCommand,
            enabled: true,
            disabled_hint: None,
            separator_before: false,
        });
    } else {
        for (i, item) in installed.into_iter().enumerate() {
            entries.push(PlusEntry {
                label: item.label.clone(),
                shortcut: None,
                action: PlusAction::LaunchAgent {
                    id: item.id.clone(),
                },
                enabled: true,
                disabled_hint: None,
                separator_before: i == 0,
            });
        }
        entries.push(PlusEntry {
            label: Cow::Borrowed("Custom command"),
            shortcut: None,
            action: PlusAction::CustomCommand,
            enabled: true,
            disabled_hint: None,
            separator_before: false,
        });
    }
    entries
}

/// Entries whose label contains `query` (trimmed, case-insensitive). A separator survives
/// only when a visible entry precedes it.
pub fn filter_plus_entries(entries: Vec<PlusEntry>, query: &str) -> Vec<PlusEntry> {
    let query = query.trim().to_lowercase();
    let mut out: Vec<PlusEntry> = Vec::new();
    let mut pending_separator = false;
    for mut entry in entries {
        pending_separator |= entry.separator_before;
        if !entry.label.to_lowercase().contains(&query) {
            continue;
        }
        entry.separator_before = pending_separator && !out.is_empty();
        pending_separator = false;
        out.push(entry);
    }
    out
}

/// The enabled entry `delta` steps (±1) away from `current` in `entries`, wrapping around
/// and skipping disabled ones; the first enabled entry when `current` is out of range.
/// `None` when no entry is enabled.
pub fn step_highlight(entries: &[PlusEntry], current: usize, delta: isize) -> Option<usize> {
    let len = entries.len();
    if current >= len {
        return entries.iter().position(|e| e.enabled);
    }
    (1..=len)
        .map(|step| (current as isize + delta * step as isize).rem_euclid(len as isize) as usize)
        .find(|&i| entries[i].enabled)
}
