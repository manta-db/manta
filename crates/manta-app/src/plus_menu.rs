//! GPUI-free model of the tab strip's "+" menu: its entries, their shortcut labels and the
//! search filter. The view lives in the binary (`views/plus_menu.rs`).

use crate::i18n::tr;
use std::borrow::Cow;

use manta_core::agent::{AgentId, BuiltInAgent};
use manta_core::connection::EngineKind;
use manta_core::driver::DataModel;

use crate::backup::tools::interactive_cli_refuses_read_only;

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

/// The menu's entries: workspace actions (capability-gated when `engine` is `Some`), a
/// separator, then installed & enabled agents (keeping the menu clean rather than listing 10
/// uninstalled CLIs), plus `Custom command`. When zero agents are installed, shows disabled
/// `Claude Code` & `Codex` hints plus `Configure AI Agents…`.
pub fn plus_menu_entries(
    agents: &[PlusAgentItem],
    read_only: bool,
    engine: Option<EngineKind>,
) -> Vec<PlusEntry> {
    let spec = engine.map(EngineKind::spec);
    let can_ddl = spec.is_none_or(|s| s.features.supports_ddl_editor);
    let can_db_cli = spec.is_none_or(|s| s.features.supports_interactive_cli);
    let can_er = spec.is_none_or(|s| s.data_model == DataModel::Tabular);
    let can_compare =
        spec.is_none_or(|s| s.features.supports_schema_sync || s.features.supports_row_sync);
    let can_dashboard =
        spec.is_none_or(|s| s.features.supports_sessions || s.features.supports_maintenance);

    let action = |label: &'static str, shortcut, action| PlusEntry {
        label: Cow::Borrowed(label),
        shortcut,
        action,
        enabled: true,
        disabled_hint: None,
        separator_before: false,
    };
    let mut entries = vec![
        action(tr("New Query"), Some("Ctrl+N"), PlusAction::NewQuery),
        action(tr("Open Table…"), Some("Ctrl+O"), PlusAction::OpenTable),
    ];
    if can_ddl {
        entries.push(PlusEntry {
            label: Cow::Borrowed(tr("New Table")),
            shortcut: None,
            action: PlusAction::NewTable,
            enabled: !read_only,
            disabled_hint: read_only.then_some(tr("read-only")),
            separator_before: false,
        });
    }
    entries.push(action(tr("Approvals"), Some("Ctrl+Shift+A"), PlusAction::Approvals));
    if can_db_cli {
        let refused = read_only && engine.is_some_and(interactive_cli_refuses_read_only);
        entries.push(PlusEntry {
            enabled: !refused,
            disabled_hint: refused.then_some(tr("read-only")),
            ..action(tr("DB CLI Terminal"), None, PlusAction::OpenDbCli)
        });
    }
    if can_er {
        entries.push(action(
            tr("ER Diagram"),
            Some("Ctrl+Shift+D"),
            PlusAction::OpenErDiagram,
        ));
    }
    if can_compare {
        entries.push(action(
            tr("Compare & Sync"),
            Some("Ctrl+Shift+Y"),
            PlusAction::OpenCompareSync,
        ));
    }
    if can_dashboard {
        entries.push(action(
            tr("Server Dashboard"),
            None,
            PlusAction::OpenServerDashboard,
        ));
    }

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
                disabled_hint: Some(tr("not found")),
                separator_before: i == 0,
            });
        }
        entries.push(PlusEntry {
            label: Cow::Borrowed(tr("Configure AI Agents…")),
            shortcut: None,
            action: PlusAction::ConfigureAiAgents,
            enabled: true,
            disabled_hint: None,
            separator_before: false,
        });
        entries.push(PlusEntry {
            label: Cow::Borrowed(tr("Custom command")),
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
            label: Cow::Borrowed(tr("Custom command")),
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

#[cfg(test)]
mod tests {
    use super::*;

    fn actions(engine: Option<EngineKind>) -> Vec<PlusAction> {
        plus_menu_entries(&[], false, engine)
            .into_iter()
            .map(|e| e.action)
            .collect()
    }

    #[test]
    fn capability_gating_omits_unsupported_workspace_actions_per_engine() {
        let pg = actions(Some(EngineKind::Postgres));
        assert!(pg.contains(&PlusAction::NewQuery));
        assert!(pg.contains(&PlusAction::OpenTable));
        assert!(pg.contains(&PlusAction::NewTable));
        assert!(pg.contains(&PlusAction::OpenDbCli));
        assert!(pg.contains(&PlusAction::OpenErDiagram));
        assert!(pg.contains(&PlusAction::OpenCompareSync));
        assert!(pg.contains(&PlusAction::OpenServerDashboard));

        let redis = actions(Some(EngineKind::Redis));
        assert!(redis.contains(&PlusAction::NewQuery));
        assert!(redis.contains(&PlusAction::OpenTable));
        assert!(redis.contains(&PlusAction::Approvals));
        assert!(!redis.contains(&PlusAction::NewTable));
        assert!(redis.contains(&PlusAction::OpenDbCli));
        assert!(!redis.contains(&PlusAction::OpenErDiagram));
        assert!(!redis.contains(&PlusAction::OpenCompareSync));
        assert!(redis.contains(&PlusAction::OpenServerDashboard));

        let mssql = actions(Some(EngineKind::MsSql));
        assert!(mssql.contains(&PlusAction::OpenErDiagram));
        assert!(!mssql.contains(&PlusAction::NewTable));
        assert!(!mssql.contains(&PlusAction::OpenDbCli));
        assert!(!mssql.contains(&PlusAction::OpenCompareSync));
        assert!(!mssql.contains(&PlusAction::OpenServerDashboard));

        let default_entries = actions(None);
        assert_eq!(default_entries, pg);
    }
}
