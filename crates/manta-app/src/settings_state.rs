//! Pure routing and instant-search state for Full-Page Settings (GPUI-free for unit testing).

use manta_core::agent::BuiltInAgent;

use crate::ui::theme_catalog::{CoreColorField, ThemeDefinition, ThemeKind, apply_core_edit};
use crate::ui::theme_store::slugify_theme_id;
use crate::ui::tokens::{MAX_MONO_FONT_SIZE, MIN_MONO_FONT_SIZE, UiScale, clamp_mono_font_size};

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
        description: "Status bar usage meters, Used/Remaining display mode, 5h & weekly windows",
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

/// In-memory Live Theme Editor snapshot and edit state. Nothing is written to disk
/// until [`Self::prepared_for_save`] is persisted explicitly.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThemeEditorDraftState {
    pub existing_id: Option<String>,
    pub initial: ThemeDefinition,
    pub current: ThemeDefinition,
}

impl ThemeEditorDraftState {
    /// Clones `source` into an unsaved in-memory draft (`existing_id = None`, `"<Source> Copy"`, `built_in = false`).
    pub fn clone_as_new(source: &ThemeDefinition, existing_ids: &[String]) -> Self {
        let copy_name = format!("{} Copy", source.name);
        let copy_id = slugify_theme_id(&copy_name, existing_ids);
        let mut cloned = source.clone();
        cloned.id = copy_id;
        cloned.name = copy_name;
        cloned.built_in = false;
        Self {
            existing_id: None,
            initial: cloned.clone(),
            current: cloned,
        }
    }

    /// Opens an existing custom theme in place (`existing_id = Some(id)`), or clones a built-in
    /// preset into a fresh in-memory copy (`existing_id = None`).
    pub fn from_customize(source: &ThemeDefinition, existing_ids: &[String]) -> Self {
        if source.built_in {
            return Self::clone_as_new(source, existing_ids);
        }
        Self {
            existing_id: Some(source.id.clone()),
            initial: source.clone(),
            current: source.clone(),
        }
    }

    pub fn set_core_color(&mut self, field: CoreColorField, rgb: u32) {
        apply_core_edit(&mut self.current, field, rgb);
    }

    pub fn set_kind(&mut self, kind: ThemeKind) {
        self.current.kind = kind;
    }

    pub fn set_name(&mut self, name: impl Into<String>) {
        self.current.name = name.into();
    }

    pub fn revert(&mut self) {
        self.current = self.initial.clone();
    }

    pub fn is_dirty(&self) -> bool {
        self.current != self.initial
    }

    /// Produces a normalized [`ThemeDefinition`] ready for persistence. When `as_copy` is `true`
    /// (or `existing_id` is `None`), assigns a collision-free slug ID.
    pub fn prepared_for_save(&self, as_copy: bool, existing_ids: &[String]) -> ThemeDefinition {
        let mut out = self.current.clone();
        out.built_in = false;
        let trimmed = out.name.trim();
        out.name = if trimmed.is_empty() {
            self.initial.name.clone()
        } else {
            trimmed.to_string()
        };

        if as_copy || self.existing_id.is_none() {
            if as_copy && self.existing_id.is_some() && out.name == self.initial.name {
                out.name = format!("{} Copy", out.name);
            }
            out.id = slugify_theme_id(&out.name, existing_ids);
        } else if let Some(id) = &self.existing_id {
            out.id = id.clone();
        }
        out
    }
}

/// Navigates to `next`, clears active search text, and drops any active theme editor draft
/// when leaving the editor. Returns `true` when `clear_preview_theme` must be called.
pub fn navigate_settings_route(
    route: &mut SettingsRoute,
    search_query: &mut String,
    draft: &mut Option<ThemeEditorDraftState>,
    next: SettingsRoute,
) -> bool {
    let exited_editor = (route.theme_editor || draft.is_some()) && !next.theme_editor;
    *route = next;
    search_query.clear();
    if exited_editor {
        *draft = None;
    }
    exited_editor
}

/// Applies `Esc` step-back to `(search_query, route, draft)` and returns
/// `(consumed, should_clear_preview)`.
pub fn escape_settings_route(
    search_query: &mut String,
    route: &mut SettingsRoute,
    draft: &mut Option<ThemeEditorDraftState>,
) -> (bool, bool) {
    let was_editor = route.theme_editor;
    let consumed = step_back_on_escape(search_query, route);
    let should_clear_preview = was_editor && !route.theme_editor;
    if should_clear_preview {
        *draft = None;
    }
    (consumed, should_clear_preview)
}

/// Steps monospace font size by 1px inside `12.0..=18.0`, snapping fractional `0.5px`
/// values to the next whole pixel in `delta`'s direction.
pub fn step_mono_font_size(current: f32, delta: i8) -> f32 {
    let current = clamp_mono_font_size(current);
    let stepped = if delta > 0 {
        if current.fract().abs() > 0.01 {
            current.ceil()
        } else {
            current + 1.0
        }
    } else if delta < 0 {
        if current.fract().abs() > 0.01 {
            current.floor()
        } else {
            current - 1.0
        }
    } else {
        current
    };
    stepped.clamp(MIN_MONO_FONT_SIZE, MAX_MONO_FONT_SIZE)
}

/// The next `UiScale` notch up (`delta > 0`) or down (`delta < 0`), staying at the ends.
pub fn step_ui_scale(current: UiScale, delta: i8) -> UiScale {
    let i = UiScale::ALL.iter().position(|s| *s == current).unwrap_or(1);
    let next = (i as i32 + i32::from(delta.signum())).clamp(0, UiScale::ALL.len() as i32 - 1);
    UiScale::ALL[next as usize]
}

pub fn format_hex_rgb(rgb: u32) -> String {
    format!("#{:06X}", rgb & 0x00ff_ffff)
}

pub fn parse_hex_rgb(raw: &str, allow_short: bool) -> Option<u32> {
    let trimmed = raw.trim();
    let hex = trimmed.strip_prefix('#').unwrap_or(trimmed);
    if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    match hex.len() {
        6 => u32::from_str_radix(hex, 16).ok(),
        3 if allow_short => {
            let v = u32::from_str_radix(hex, 16).ok()?;
            let r = ((v >> 8) & 0xf) * 0x11;
            let g = ((v >> 4) & 0xf) * 0x11;
            let b = (v & 0xf) * 0x11;
            Some((r << 16) | (g << 8) | b)
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ui_scale_steps_one_notch_and_stops_at_the_ends() {
        assert_eq!(step_ui_scale(UiScale::S100, 1), UiScale::S110);
        assert_eq!(step_ui_scale(UiScale::S100, -1), UiScale::S90);
        assert_eq!(step_ui_scale(UiScale::S90, -1), UiScale::S90);
        assert_eq!(step_ui_scale(UiScale::S130, 1), UiScale::S130);
    }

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

    #[test]
    fn draft_custom_edit_vs_save_as_copy_and_hex_helpers() {
        let dracula = crate::ui::theme_catalog::find_built_in("dracula").unwrap();
        let mut custom = dracula.clone();
        custom.id = "my-dracula".to_string();
        custom.name = "My Dracula".to_string();
        custom.built_in = false;

        let draft = ThemeEditorDraftState::from_customize(&custom, &[]);
        assert_eq!(draft.existing_id.as_deref(), Some("my-dracula"));
        assert!(!draft.is_dirty());

        let saved_same = draft.prepared_for_save(false, &["my-dracula".to_string()]);
        assert_eq!(saved_same.id, "my-dracula");
        assert_eq!(saved_same.name, "My Dracula");

        let saved_copy = draft.prepared_for_save(true, &["my-dracula".to_string()]);
        assert_eq!(saved_copy.name, "My Dracula Copy");
        assert_eq!(saved_copy.id, "my-dracula-copy");
        assert!(!saved_copy.built_in);

        assert_eq!(step_mono_font_size(12.0, -1), 12.0);
        assert_eq!(step_mono_font_size(13.0, 1), 14.0);
        assert_eq!(step_mono_font_size(13.5, 1), 14.0);
        assert_eq!(step_mono_font_size(13.5, -1), 13.0);
        assert_eq!(step_mono_font_size(18.0, 1), 18.0);

        assert_eq!(parse_hex_rgb("#a1b2c3", false), Some(0xa1b2c3));
        assert_eq!(parse_hex_rgb("a1b2c3", false), Some(0xa1b2c3));
        assert_eq!(parse_hex_rgb("#abc", false), None);
        assert_eq!(parse_hex_rgb("#abc", true), Some(0xaabbcc));
        let sample = 0xa1b2c3;
        assert_eq!(format_hex_rgb(sample), "#A1B2C3");
    }
}
