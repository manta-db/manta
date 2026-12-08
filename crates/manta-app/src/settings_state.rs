//! Pure routing and instant-search state for Full-Page Settings (GPUI-free for unit testing).

use manta_core::agent::BuiltInAgent;

/// Sidebar section groups in Orca-style Full-Page Settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsGroup {
    AiCapabilities,
    Workspace,
    DataAndStorage,
}

impl SettingsGroup {
    pub const ALL: [Self; 3] = [Self::AiCapabilities, Self::Workspace, Self::DataAndStorage];

    pub const fn title(self) -> &'static str {
        match self {
            Self::AiCapabilities => "AI CAPABILITIES",
            Self::Workspace => "WORKSPACE",
            Self::DataAndStorage => "DATA & STORAGE",
        }
    }
}

/// Top-level pages inside Full-Page Settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SettingsSection {
    Agents,
    Accounts,
    Usage,
    McpServer,
    Appearance,
    DataGrid,
    QueryHistory,
    Storage,
}

impl SettingsSection {
    pub const ALL: [Self; 8] = [
        Self::Agents,
        Self::Accounts,
        Self::Usage,
        Self::McpServer,
        Self::Appearance,
        Self::DataGrid,
        Self::QueryHistory,
        Self::Storage,
    ];

    pub const fn group(self) -> SettingsGroup {
        match self {
            Self::Agents | Self::Accounts | Self::Usage | Self::McpServer => {
                SettingsGroup::AiCapabilities
            }
            Self::Appearance | Self::DataGrid => SettingsGroup::Workspace,
            Self::QueryHistory | Self::Storage => SettingsGroup::DataAndStorage,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Agents => "Agents",
            Self::Accounts => "AI Provider Accounts",
            Self::Usage => "Usage & Limits",
            Self::McpServer => "MCP Server",
            Self::Appearance => "Appearance & General",
            Self::DataGrid => "Data Grid & Explorer",
            Self::QueryHistory => "Query History",
            Self::Storage => "Storage & Layouts",
        }
    }

    pub const fn optional_badge(self) -> Option<&'static str> {
        match self {
            Self::Accounts => Some("OPTIONAL"),
            _ => None,
        }
    }
}

/// Active route inside Full-Page Settings, including optional drill-in to one agent's detail view
/// or the inline Live Theme Editor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SettingsRoute {
    pub section: SettingsSection,
    pub agent_detail: Option<BuiltInAgent>,
    pub theme_editor: bool,
}

impl SettingsRoute {
    pub const fn section(section: SettingsSection) -> Self {
        Self {
            section,
            agent_detail: None,
            theme_editor: false,
        }
    }

    pub const fn agent_detail(agent: BuiltInAgent) -> Self {
        Self {
            section: SettingsSection::Agents,
            agent_detail: Some(agent),
            theme_editor: false,
        }
    }

    pub const fn theme_editor() -> Self {
        Self {
            section: SettingsSection::Appearance,
            agent_detail: None,
            theme_editor: true,
        }
    }
}

/// One searchable setting entry shown when the user types in `Search settings`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SettingsSearchItem {
    pub section: SettingsSection,
    pub agent_detail: Option<BuiltInAgent>,
    pub title: &'static str,
    pub description: &'static str,
    pub keywords: &'static str,
}

pub const SETTINGS_SEARCH_INDEX: &[SettingsSearchItem] = &[
    SettingsSearchItem {
        section: SettingsSection::Agents,
        agent_detail: None,
        title: "Default Agent & Installed CLI Agents",
        description: "Choose default CLI agent, toggle + menu visibility, binary overrides",
        keywords: "claude codex gemini opencode antigravity agy cursor aider goose devin pi custom cli",
    },
    SettingsSearchItem {
        section: SettingsSection::Agents,
        agent_detail: Some(BuiltInAgent::ClaudeCode),
        title: "Claude Code CLI & Accounts",
        description: "Configure claude binary path, extra args, and isolated CLAUDE_CONFIG_DIR profiles",
        keywords: "claude anthropic CLAUDE_CONFIG_DIR",
    },
    SettingsSearchItem {
        section: SettingsSection::Agents,
        agent_detail: Some(BuiltInAgent::Antigravity),
        title: "Antigravity (agy) CLI & Accounts",
        description: "Configure agy binary, isolated XDG profiles, and Gemini / Claude+GPT usage",
        keywords: "antigravity agy gemini quota",
    },
    SettingsSearchItem {
        section: SettingsSection::Agents,
        agent_detail: Some(BuiltInAgent::Codex),
        title: "Codex CLI & Accounts",
        description: "Configure codex binary, extra args, and CODEX_HOME profiles",
        keywords: "codex openai CODEX_HOME",
    },
    SettingsSearchItem {
        section: SettingsSection::Accounts,
        agent_detail: None,
        title: "AI Provider Accounts",
        description: "Add, switch, re-authenticate, or remove isolated provider accounts",
        keywords: "account profile multi-account login auth switch system work personal",
    },
    SettingsSearchItem {
        section: SettingsSection::Usage,
        agent_detail: None,
        title: "Usage & Rate Limits",
        description: "Bottom usage bar visibility, Used/Remaining display mode, 5h & weekly windows",
        keywords: "usage quota rate limit 5h weekly bottom bar status bar popover tokens",
    },
    SettingsSearchItem {
        section: SettingsSection::McpServer,
        agent_detail: None,
        title: "Built-in MCP Server & External Clients",
        description: "Enable local bridge, copy client JSON presets, regenerate token, expose connections",
        keywords: "mcp server bridge token claude desktop cursor windsurf vscode zed",
    },
    SettingsSearchItem {
        section: SettingsSection::Appearance,
        agent_detail: None,
        title: "Themes, Typography & Grid Density",
        description: "Theme gallery, live theme editor, VS Code JSONC import, UI scale (90%–130%), mono font size (12–18px), and grid density",
        keywords: "theme dark light system catppuccin tokyo night dracula one dark nord gruvbox rose pine github solarized custom vscode json jsonc import export live editor ui scale zoom typography mono font jetbrains density appearance color",
    },
    SettingsSearchItem {
        section: SettingsSection::DataGrid,
        agent_detail: None,
        title: "Data Grid & Explorer Defaults",
        description: "Default page size (100/500/1000), SQL row limit (up to 500K), pin connections",
        keywords: "page size row limit query grid explorer pin connections",
    },
    SettingsSearchItem {
        section: SettingsSection::QueryHistory,
        agent_detail: None,
        title: "Query History & Retention",
        description: "Pause recording, retention days (30/90/365), clear saved SQL history",
        keywords: "history retention pause clear sql",
    },
    SettingsSearchItem {
        section: SettingsSection::Storage,
        agent_detail: None,
        title: "Storage Paths & Table Layouts",
        description: "Reset saved column layouts and inspect config, data, session, and account folders",
        keywords: "storage path config data layouts reset folder directory",
    },
];

/// Filters [`SETTINGS_SEARCH_INDEX`] by whitespace-separated case-insensitive tokens.
pub fn search_settings(query: &str) -> Vec<&'static SettingsSearchItem> {
    let tokens: Vec<String> = query
        .split_whitespace()
        .map(|t| t.to_ascii_lowercase())
        .filter(|t| !t.is_empty())
        .collect();
    if tokens.is_empty() {
        return Vec::new();
    }
    SETTINGS_SEARCH_INDEX
        .iter()
        .filter(|item| {
            let haystack = format!(
                "{} {} {} {}",
                item.section.label(),
                item.title,
                item.description,
                item.keywords
            )
            .to_ascii_lowercase();
            tokens.iter().all(|tok| haystack.contains(tok.as_str()))
        })
        .collect()
}

/// Handles `Esc` inside Full-Page Settings:
/// 1. Clears active search text first.
/// 2. Steps up from agent drill-in or theme editor to its parent section.
/// 3. Returns `false` when already at top-level so the caller closes Full-Page Settings.
pub fn step_back_on_escape(search_query: &mut String, route: &mut SettingsRoute) -> bool {
    if !search_query.is_empty() {
        search_query.clear();
        return true;
    }
    if route.agent_detail.is_some() {
        route.agent_detail = None;
        return true;
    }
    if route.theme_editor {
        route.theme_editor = false;
        route.section = SettingsSection::Appearance;
        return true;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_matches_multi_token_queries_across_sections() {
        let hits = search_settings("claude account");
        assert!(!hits.is_empty());
        assert!(hits
            .iter()
            .any(|h| h.section == SettingsSection::Agents && h.agent_detail == Some(BuiltInAgent::ClaudeCode)));

        let mcp_hits = search_settings("windsurf token");
        assert_eq!(mcp_hits.len(), 1);
        assert_eq!(mcp_hits[0].section, SettingsSection::McpServer);

        assert!(search_settings("   ").is_empty());
    }

    #[test]
    fn escape_steps_back_from_search_then_detail_then_closes() {
        let mut q = "claude".to_string();
        let mut route = SettingsRoute::agent_detail(BuiltInAgent::ClaudeCode);
        assert!(step_back_on_escape(&mut q, &mut route));
        assert!(q.is_empty());
        assert_eq!(route.agent_detail, Some(BuiltInAgent::ClaudeCode));

        assert!(step_back_on_escape(&mut q, &mut route));
        assert_eq!(route.agent_detail, None);
        assert_eq!(route.section, SettingsSection::Agents);

        assert!(!step_back_on_escape(&mut q, &mut route));
    }

    #[test]
    fn escape_steps_back_from_theme_editor_before_closing() {
        let mut q = "dracula".to_string();
        let mut route = SettingsRoute::theme_editor();
        assert_eq!(route.section, SettingsSection::Appearance);
        assert!(route.theme_editor);
        assert_eq!(route.agent_detail, None);

        assert!(step_back_on_escape(&mut q, &mut route));
        assert!(q.is_empty());
        assert!(route.theme_editor);

        assert!(step_back_on_escape(&mut q, &mut route));
        assert!(!route.theme_editor);
        assert_eq!(route.section, SettingsSection::Appearance);

        assert!(!step_back_on_escape(&mut q, &mut route));
    }

    #[test]
    fn search_finds_appearance_for_theme_and_font_keywords() {
        for query in ["dracula", "vscode import", "font scale zoom"] {
            let hits = search_settings(query);
            assert!(
                hits.iter().any(|h| h.section == SettingsSection::Appearance),
                "expected query `{query}` to hit SettingsSection::Appearance, got {hits:?}"
            );
        }
    }
}
