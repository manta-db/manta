//! Persisted UI preferences (`<config_dir>/manta/ui.json`).

use crate::i18n::tr;
use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use manta_core::agent::{
    AgentId, AgentPermissionMode, BuiltInAgent, BuiltInAgentOverride, CustomAgentProfile,
    deserialize_permission_mode_tolerant,
};
use manta_core::agent_account::{
    ManagedAccount, SYSTEM_ACCOUNT_ID, SYSTEM_ACCOUNT_LABEL, numbered_account_label,
    supports_multi_account,
};
use serde::{Deserialize, Serialize};

use crate::connection_org::{GroupBy, GroupOrder, SortBy};
use crate::export::{ExportSettings, SqlOptions};
use crate::history::DEFAULT_SHARE;
use crate::i18n::Language;
use crate::import::CsvImportDefaults;
use crate::mcp::McpSettings;
use crate::state::RightDockTab;
use crate::ui::theme_catalog::{DEFAULT_DARK_THEME_ID, DEFAULT_LIGHT_THEME_ID};
use crate::ui::tokens::{DEFAULT_MONO_FONT_SIZE, GridDensity, UiScale, clamp_mono_font_size};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemePref {
    #[default]
    System,
    Light,
    Dark,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum PageSize {
    P100 = 100,
    #[default]
    P500 = 500,
    P1000 = 1000,
}

impl PageSize {
    pub const ALL: [Self; 3] = [Self::P100, Self::P500, Self::P1000];

    pub const fn as_usize(self) -> usize {
        self as usize
    }

    pub const fn from_u64(n: u64) -> Option<Self> {
        match n {
            100 => Some(Self::P100),
            500 => Some(Self::P500),
            1000 => Some(Self::P1000),
            _ => None,
        }
    }
}

/// Configurable row limit for SQL Query tab results (up to 500k rows).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum QueryRowLimit {
    #[default]
    L1K = 1_000,
    L10K = 10_000,
    L50K = 50_000,
    L100K = 100_000,
    L500K = 500_000,
}

impl QueryRowLimit {
    pub const ALL: [Self; 5] = [Self::L1K, Self::L10K, Self::L50K, Self::L100K, Self::L500K];

    pub const fn as_usize(self) -> usize {
        self as usize
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::L1K => "1K",
            Self::L10K => "10K",
            Self::L50K => "50K",
            Self::L100K => "100K",
            Self::L500K => "500K",
        }
    }

    pub const fn from_u64(n: u64) -> Option<Self> {
        match n {
            1_000 => Some(Self::L1K),
            10_000 => Some(Self::L10K),
            50_000 => Some(Self::L50K),
            100_000 => Some(Self::L100K),
            500_000 => Some(Self::L500K),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum HistoryRetentionDays {
    D30 = 30,
    #[default]
    D90 = 90,
    D365 = 365,
}

impl HistoryRetentionDays {
    pub const ALL: [Self; 3] = [Self::D30, Self::D90, Self::D365];

    pub const fn days(self) -> u64 {
        self as u64
    }

    pub const fn retention_ms(self) -> u64 {
        self.days() * 86_400_000
    }

    pub const fn from_u64(n: u64) -> Option<Self> {
        match n {
            30 => Some(Self::D30),
            90 => Some(Self::D90),
            365 => Some(Self::D365),
            _ => None,
        }
    }
}

pub const EDITOR_SHARE_MIN: f32 = 0.15;
pub const EDITOR_SHARE_MAX: f32 = 0.85;
pub const DEFAULT_EDITOR_SHARE: f32 = 0.45;

fn default_true_bool() -> bool {
    true
}

/// Whether usage telemetry displays percentage used or percentage remaining before reset.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UsageDisplayMode {
    #[default]
    Used,
    Remaining,
}

impl UsageDisplayMode {
    pub const fn toggle(self) -> Self {
        match self {
            Self::Used => Self::Remaining,
            Self::Remaining => Self::Used,
        }
    }

    pub fn short_label(self) -> &'static str {
        match self {
            Self::Used => tr("Used"),
            Self::Remaining => tr("Left"),
        }
    }
}

/// Density of the Usage popover and the status bar usage meters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UsagePopoverDensity {
    #[default]
    Detailed,
    Compact,
}

/// Persisted AI usage bar and popover preferences.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiUsagePrefs {
    #[serde(default = "default_true_bool")]
    pub show_bottom_bar: bool,
    #[serde(default)]
    pub display_mode: UsageDisplayMode,
    #[serde(default)]
    pub popover_density: UsagePopoverDensity,
}

impl Default for AiUsagePrefs {
    fn default() -> Self {
        Self {
            show_bottom_bar: true,
            display_mode: UsageDisplayMode::default(),
            popover_density: UsagePopoverDensity::default(),
        }
    }
}

/// In-app update preferences.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UpdatePrefs {
    #[serde(default = "default_true_bool")]
    pub auto_check: bool,
    #[serde(default)]
    pub channel: Option<crate::update::fetch::Channel>,
}

impl Default for UpdatePrefs {
    fn default() -> Self {
        Self {
            auto_check: true,
            channel: None,
        }
    }
}

/// Connections sidebar View options (grouping, sorting, favorite filter).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnectionViewPrefs {
    #[serde(default)]
    pub group_by: GroupBy,
    #[serde(default)]
    pub sort_by: SortBy,
    #[serde(default)]
    pub group_order: GroupOrder,
    #[serde(default)]
    pub favorites_only: bool,
    /// Show the group chip on connection rows.
    #[serde(default = "default_true")]
    pub show_group: bool,
    /// Show tag chips on connection rows.
    #[serde(default = "default_true")]
    pub show_tags: bool,
}

fn default_true() -> bool {
    true
}

impl ConnectionViewPrefs {
    /// `group_order` only matters when grouping by group, so it is ignored otherwise.
    pub fn is_default_view(&self) -> bool {
        let group_order = if self.group_by == GroupBy::Group {
            self.group_order
        } else {
            GroupOrder::default()
        };
        Self { group_order, ..*self } == Self::default()
    }
}

impl Default for ConnectionViewPrefs {
    fn default() -> Self {
        Self {
            group_by: GroupBy::default(),
            sort_by: SortBy::default(),
            group_order: GroupOrder::default(),
            favorites_only: false,
            show_group: true,
            show_tags: true,
        }
    }
}

/// Persisted AI agent preferences (`default_agent`, per-builtin overrides, custom CLI profiles,
/// and per-provider isolated accounts).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct AiAgentPrefs {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_agent: Option<AgentId>,
    #[serde(
        default,
        skip_serializing_if = "AgentPermissionMode::is_agent_default",
        deserialize_with = "deserialize_permission_mode_tolerant"
    )]
    pub permission_mode: AgentPermissionMode,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub builtin_overrides: BTreeMap<BuiltInAgent, BuiltInAgentOverride>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub custom_profiles: Vec<CustomAgentProfile>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub active_accounts: BTreeMap<BuiltInAgent, String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub managed_accounts: Vec<ManagedAccount>,
}

impl AiAgentPrefs {
    pub fn effective_permission_mode(&self, agent: BuiltInAgent) -> AgentPermissionMode {
        self.builtin_overrides
            .get(&agent)
            .and_then(|o| o.permission_mode)
            .unwrap_or(self.permission_mode)
    }

    pub fn is_builtin_enabled(&self, agent: BuiltInAgent) -> bool {
        self.builtin_overrides
            .get(&agent)
            .is_none_or(|o| o.enabled)
    }

    pub fn builtin_override(&self, agent: BuiltInAgent) -> BuiltInAgentOverride {
        self.builtin_overrides
            .get(&agent)
            .cloned()
            .unwrap_or_default()
    }

    pub fn custom_profile(&self, id: &str) -> Option<&CustomAgentProfile> {
        self.custom_profiles.iter().find(|p| p.id == id)
    }

    /// Returns the active account id for `agent`, falling back to `"system"` if missing or removed.
    pub fn active_account_id(&self, agent: BuiltInAgent) -> &str {
        match self.active_accounts.get(&agent) {
            Some(id) if self.has_account(agent, id) => id.as_str(),
            _ => SYSTEM_ACCOUNT_ID,
        }
    }

    /// True for `"system"` and for a managed account of `agent` that still exists, while `agent`
    /// can have several (accounts left from before it could not are ignored).
    pub fn has_account(&self, agent: BuiltInAgent, id: &str) -> bool {
        id == SYSTEM_ACCOUNT_ID
            || supports_multi_account(agent)
                && self
                    .managed_accounts
                    .iter()
                    .any(|a| a.provider == agent && a.id == id)
    }

    /// Names each unnamed managed account after the email found for it (`(provider, id, email)`).
    /// Returns whether any name changed.
    pub fn name_unnamed_accounts(&mut self, found: &[(BuiltInAgent, String, String)]) -> bool {
        let mut changed = false;
        for (provider, id, email) in found {
            if let Some(acct) = self
                .managed_accounts
                .iter_mut()
                .find(|a| a.provider == *provider && a.id == *id && a.label.trim().is_empty())
            {
                acct.label = email.clone();
                changed = true;
            }
        }
        changed
    }

    /// Human-readable label for the active account.
    pub fn active_account_label(&self, agent: BuiltInAgent) -> String {
        self.account_label(agent, self.active_account_id(agent))
    }

    /// Human-readable label for account `id` of `agent`: `"System default"` when it is not
    /// managed, `"Account N"` when it has no name yet (the shell names it after its email).
    pub fn account_label(&self, agent: BuiltInAgent, id: &str) -> String {
        self.managed_accounts
            .iter()
            .filter(|a| a.provider == agent)
            .enumerate()
            .find(|(_, a)| a.id == id)
            .map(|(i, a)| match a.label.trim() {
                "" => numbered_account_label(i + 2),
                named => named.to_string(),
            })
            .unwrap_or_else(|| tr(SYSTEM_ACCOUNT_LABEL).to_string())
    }

    pub fn set_active_account(&mut self, agent: BuiltInAgent, id: impl Into<String>) {
        let id = id.into();
        if id == SYSTEM_ACCOUNT_ID {
            self.active_accounts.remove(&agent);
        } else {
            self.active_accounts.insert(agent, id);
        }
    }

    pub fn add_managed_account(&mut self, account: ManagedAccount) {
        self.managed_accounts
            .retain(|a| !(a.provider == account.provider && a.id == account.id));
        self.managed_accounts.push(account);
    }

    pub fn remove_managed_account(&mut self, agent: BuiltInAgent, id: &str) {
        if id == SYSTEM_ACCOUNT_ID {
            return;
        }
        self.managed_accounts
            .retain(|a| !(a.provider == agent && a.id == id));
        if self.active_accounts.get(&agent).map(String::as_str) == Some(id) {
            self.active_accounts.remove(&agent);
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct UiPrefs {
    /// UI language; `None` follows the operating system.
    pub language: Option<Language>,
    pub theme: ThemePref,
    /// Selected dark theme preset id (used when resolved mode is dark).
    pub dark_theme_id: String,
    /// Selected light theme preset id (used when resolved mode is light).
    pub light_theme_id: String,
    /// Global UI zoom scale (90%..=130%).
    pub ui_scale: UiScale,
    /// Monospace font size in pixels for editors, grids, and terminal (clamped to `12.0..=18.0`).
    pub mono_font_size: f32,
    /// Whether the unified left Explorer sidebar is collapsed.
    pub explorer_collapsed: bool,
    /// Whether the right panel is open.
    pub right_panel_open: bool,
    /// Which right panel tab is showing.
    pub right_panel_tab: RightDockTab,
    /// Row density for data and result grids.
    pub grid_density: GridDensity,
    /// Default page size for paginated table/query views.
    pub default_page_size: PageSize,
    /// Maximum rows fetched per Query tab execution (1K..500K).
    pub query_row_limit: QueryRowLimit,
    /// Editor share of the vertical split in Query tabs, clamped to `EDITOR_SHARE_MIN..=EDITOR_SHARE_MAX`.
    pub editor_share: f32,
    /// A Query tab opens with its History drawer shown.
    pub history_open: bool,
    /// The History drawer's share of the editor + drawer height (0..1, exclusive).
    pub history_share: f32,
    /// Runs are not recorded in the history.
    pub history_paused: bool,
    /// Query history retention window in days (`D30`, `D90`, or `D365`).
    pub history_retention_days: HistoryRetentionDays,
    /// Format and options of the last export (the Rows choice is never remembered).
    pub export: ExportSettings,
    /// Folder of the last export, offered again by the next save dialog.
    #[serde(serialize_with = "serialize_dir")]
    pub export_dir: Option<PathBuf>,
    /// CSV option defaults remembered from the last data import.
    pub import_csv: CsvImportDefaults,
    /// Folder of the last "Save failed rows…" / "Save error log…" dialog.
    #[serde(serialize_with = "serialize_dir")]
    pub import_save_dir: Option<PathBuf>,
    /// Folder of the last Backup / Restore file dialog.
    #[serde(serialize_with = "serialize_dir")]
    pub backup_dir: Option<PathBuf>,
    /// Built-in MCP Server preferences (enabled state and excluded connection IDs).
    pub mcp: McpSettings,
    /// Collapsed section keys in the Connections sidebar (`"__favorites__"`, `"__ungrouped__"`, `"group:<name>"`).
    pub collapsed_connection_groups: Vec<String>,
    /// Saved import column mappings keyed by `"<database>::<table>"` -> (`source_col` -> `target_col`).
    pub import_mappings: BTreeMap<String, BTreeMap<String, Option<String>>>,
    /// Linked local SQL folders keyed by `"<connection_id>::<database>"`.
    pub linked_sql_folders: BTreeMap<String, PathBuf>,
    /// Virtual sidebar table folders: `"<connection_id>::<database>"` -> `folder_name` -> `[object_ref]`.
    pub table_folders: BTreeMap<String, BTreeMap<String, Vec<String>>>,
    /// Enables Vim modal editing (Normal / Insert / Visual) in the SQL Query Editor.
    pub vim_mode: bool,
    /// Custom keyboard shortcut overrides keyed by shortcut id -> GPUI keystroke string (e.g. `"ctrl-shift-k"`).
    pub shortcut_overrides: BTreeMap<String, String>,
    /// Local folders containing plain `.manta` files synced into connections (e.g. Git repos).
    pub linked_connection_folders: Vec<PathBuf>,
    /// Embedded CLI AI agent preferences (enabled providers, binary overrides, custom profiles).
    pub ai_agents: AiAgentPrefs,
    /// Status bar usage meters and floating popover display preferences.
    pub ai_usage: AiUsagePrefs,
    /// In-app update preferences.
    pub updates: UpdatePrefs,
    /// "Star on GitHub" prompt state.
    pub star: crate::star_prompt::StarPrefs,
    /// Connections sidebar View options popover state.
    pub connection_view: ConnectionViewPrefs,
}

impl Default for UiPrefs {
    fn default() -> Self {
        Self {
            language: None,
            theme: ThemePref::default(),
            dark_theme_id: DEFAULT_DARK_THEME_ID.to_string(),
            light_theme_id: DEFAULT_LIGHT_THEME_ID.to_string(),
            ui_scale: UiScale::default(),
            mono_font_size: DEFAULT_MONO_FONT_SIZE,
            explorer_collapsed: false,
            right_panel_open: true,
            right_panel_tab: RightDockTab::Inspector,
            grid_density: GridDensity::default(),
            default_page_size: PageSize::default(),
            query_row_limit: QueryRowLimit::default(),
            editor_share: DEFAULT_EDITOR_SHARE,
            history_open: false,
            history_share: DEFAULT_SHARE,
            history_paused: false,
            history_retention_days: HistoryRetentionDays::default(),
            export: ExportSettings::default(),
            export_dir: None,
            import_csv: CsvImportDefaults::default(),
            import_save_dir: None,
            backup_dir: None,
            mcp: McpSettings::default(),
            collapsed_connection_groups: Vec::new(),
            import_mappings: BTreeMap::new(),
            linked_sql_folders: BTreeMap::new(),
            table_folders: BTreeMap::new(),
            vim_mode: false,
            shortcut_overrides: BTreeMap::new(),
            linked_connection_folders: Vec::new(),
            ai_agents: AiAgentPrefs::default(),
            ai_usage: AiUsagePrefs::default(),
            updates: UpdatePrefs::default(),
            star: crate::star_prompt::StarPrefs::default(),
            connection_view: ConnectionViewPrefs::default(),
        }
    }
}

pub fn default_ui_prefs_path() -> Option<PathBuf> {
    dirs::config_dir().map(|d| d.join("manta").join("ui.json"))
}

impl UiPrefs {
    /// Collapses or reopens the unified Explorer sidebar.
    pub fn toggle_explorer(&mut self) {
        self.explorer_collapsed = !self.explorer_collapsed;
    }

    /// Opens or closes the unified right dock.
    pub fn toggle_right_dock(&mut self) {
        self.right_panel_open = !self.right_panel_open;
    }

    /// Saves an import column mapping for `key` (`"<database>::<table>"`), capping stored tables
    /// at 100 entries so `ui.json` stays bounded.
    pub fn save_import_mapping(
        &mut self,
        key: String,
        mapping: BTreeMap<String, Option<String>>,
    ) {
        if mapping.is_empty() {
            return;
        }
        if !self.import_mappings.contains_key(&key)
            && self.import_mappings.len() >= 100
            && let Some(oldest) = self.import_mappings.keys().next().cloned()
        {
            self.import_mappings.remove(&oldest);
        }
        self.import_mappings.insert(key, mapping);
    }

    /// Never fails: unreadable/invalid input yields defaults, and each field
    /// falls back individually.
    pub fn load(path: &Path) -> UiPrefs {
        let mut prefs = UiPrefs::default();
        let Ok(text) = std::fs::read_to_string(path) else {
            return prefs;
        };
        let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) else {
            return prefs;
        };
        prefs.language = value
            .get("language")
            .and_then(|v| serde_json::from_value(v.clone()).ok());
        if let Some(t) = value
            .get("theme")
            .and_then(|v| serde_json::from_value(v.clone()).ok())
        {
            prefs.theme = t;
        }
        if let Some(id) = parse_non_empty_trimmed(&value, "dark_theme_id") {
            prefs.dark_theme_id = id;
        }
        if let Some(id) = parse_non_empty_trimmed(&value, "light_theme_id") {
            prefs.light_theme_id = id;
        }
        if let Some(scale) = value.get("ui_scale").and_then(|v| {
            v.as_u64()
                .and_then(|n| u16::try_from(n).ok())
                .and_then(UiScale::from_percent)
                .or_else(|| serde_json::from_value(v.clone()).ok())
        }) {
            prefs.ui_scale = scale;
        }
        if let Some(size) = value
            .get("mono_font_size")
            .and_then(|v| v.as_f64())
            .filter(|size| size.is_finite())
        {
            prefs.mono_font_size = clamp_mono_font_size(size as f32);
        }
        if let Some(b) = value.get("explorer_collapsed").and_then(|v| v.as_bool()) {
            prefs.explorer_collapsed = b;
        } else if value.get("explorer_collapsed").is_none()
            && let Some(b) = value.get("connections_collapsed").and_then(|v| v.as_bool())
        {
            prefs.explorer_collapsed = b;
        }
        if let Some(b) = value.get("right_panel_open").and_then(|v| v.as_bool()) {
            prefs.right_panel_open = b;
        }
        if let Some(tab) = value
            .get("right_panel_tab")
            .and_then(|v| v.as_str())
            .and_then(RightDockTab::from_key)
        {
            prefs.right_panel_tab = tab;
        }
        if let Some(density) = value
            .get("grid_density")
            .and_then(|v| serde_json::from_value(v.clone()).ok())
        {
            prefs.grid_density = density;
        }
        if let Some(page_size) = value.get("default_page_size").and_then(|v| {
            v.as_u64()
                .and_then(PageSize::from_u64)
                .or_else(|| serde_json::from_value(v.clone()).ok())
        }) {
            prefs.default_page_size = page_size;
        }
        if let Some(limit) = value.get("query_row_limit").and_then(|v| {
            v.as_u64()
                .and_then(QueryRowLimit::from_u64)
                .or_else(|| serde_json::from_value(v.clone()).ok())
        }) {
            prefs.query_row_limit = limit;
        }
        if let Some(share) = value
            .get("editor_share")
            .and_then(|v| v.as_f64())
            .filter(|share| share.is_finite())
        {
            prefs.editor_share = (share as f32).clamp(EDITOR_SHARE_MIN, EDITOR_SHARE_MAX);
        }
        if let Some(b) = value.get("history_open").and_then(|v| v.as_bool()) {
            prefs.history_open = b;
        }
        if let Some(share) = value
            .get("history_share")
            .and_then(|v| v.as_f64())
            .filter(|share| *share > 0. && *share < 1.)
        {
            prefs.history_share = share as f32;
        }
        if let Some(b) = value.get("history_paused").and_then(|v| v.as_bool()) {
            prefs.history_paused = b;
        }
        if let Some(retention) = value.get("history_retention_days").and_then(|v| {
            v.as_u64()
                .and_then(HistoryRetentionDays::from_u64)
                .or_else(|| serde_json::from_value(v.clone()).ok())
        }) {
            prefs.history_retention_days = retention;
        }
        if let Some(export) = value.get("export") {
            prefs.export = tolerant_export(export);
        }
        if let Some(dir) = value
            .get("export_dir")
            .and_then(|v| v.as_str())
            .filter(|d| !d.is_empty())
        {
            prefs.export_dir = Some(PathBuf::from(dir));
        }
        if let Some(csv_val) = value.get("import_csv") {
            if let Some(b) = csv_val.get("has_header").and_then(|v| v.as_bool()) {
                prefs.import_csv.has_header = b;
            }
            if let Some(b) = csv_val.get("null_empty").and_then(|v| v.as_bool()) {
                prefs.import_csv.null_empty = b;
            }
            if let Some(b) = csv_val.get("trim").and_then(|v| v.as_bool()) {
                prefs.import_csv.trim = b;
            }
        }
        if let Some(dir) = value
            .get("import_save_dir")
            .and_then(|v| v.as_str())
            .filter(|d| !d.is_empty())
        {
            prefs.import_save_dir = Some(PathBuf::from(dir));
        }
        if let Some(dir) = value
            .get("backup_dir")
            .and_then(|v| v.as_str())
            .filter(|d| !d.is_empty())
        {
            prefs.backup_dir = Some(PathBuf::from(dir));
        }
        if let Some(mcp_val) = value.get("mcp") {
            if let Some(b) = mcp_val.get("enabled").and_then(|v| v.as_bool()) {
                prefs.mcp.enabled = b;
            }
            if let Some(b) = mcp_val
                .get("agent_cross_connection")
                .and_then(|v| v.as_bool())
            {
                prefs.mcp.agent_cross_connection = b;
            }
            if let Some(arr) = mcp_val
                .get("disabled_connections")
                .and_then(|v| v.as_array())
            {
                prefs.mcp.disabled_connections = arr
                    .iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect();
            }
        }
        if let Some(arr) = value
            .get("collapsed_connection_groups")
            .and_then(|v| v.as_array())
        {
            let mut dedup = Vec::new();
            for item in arr.iter().filter_map(|v| v.as_str()) {
                let clean = item.trim();
                if !clean.is_empty() && !dedup.iter().any(|s| s == clean) {
                    dedup.push(clean.to_string());
                }
            }
            prefs.collapsed_connection_groups = dedup;
        }
        if let Some(obj) = value.get("import_mappings").and_then(|v| v.as_object()) {
            for (table_key, map_val) in obj.iter().take(100) {
                let Some(cols_obj) = map_val.as_object() else {
                    continue;
                };
                let mut cols = BTreeMap::new();
                for (src, dst) in cols_obj {
                    if dst.is_null() {
                        cols.insert(src.clone(), None);
                    } else if let Some(target) = dst.as_str() {
                        cols.insert(src.clone(), Some(target.to_string()));
                    }
                }
                if !cols.is_empty() {
                    prefs.import_mappings.insert(table_key.clone(), cols);
                }
            }
        }
        if let Some(obj) = value.get("linked_sql_folders").and_then(|v| v.as_object()) {
            for (k, v) in obj {
                if let Some(path) = v.as_str().filter(|s| !s.is_empty()) {
                    prefs
                        .linked_sql_folders
                        .insert(k.clone(), PathBuf::from(path));
                }
            }
        }
        if let Some(obj) = value.get("table_folders").and_then(|v| v.as_object()) {
            for (wt_key, folders_val) in obj {
                let Some(folders_obj) = folders_val.as_object() else {
                    continue;
                };
                let mut folder_map = BTreeMap::new();
                for (fname, arr_val) in folders_obj {
                    if let Some(arr) = arr_val.as_array() {
                        let items: Vec<String> = arr
                            .iter()
                            .filter_map(|x| x.as_str().map(str::to_string))
                            .collect();
                        if !items.is_empty() {
                            folder_map.insert(fname.clone(), items);
                        }
                    }
                }
                if !folder_map.is_empty() {
                    prefs.table_folders.insert(wt_key.clone(), folder_map);
                }
            }
        }
        if let Some(b) = value.get("vim_mode").and_then(|v| v.as_bool()) {
            prefs.vim_mode = b;
        }
        if let Some(obj) = value.get("shortcut_overrides").and_then(|v| v.as_object()) {
            for (k, v) in obj {
                if let Some(binding) = v.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                    prefs
                        .shortcut_overrides
                        .insert(k.clone(), binding.to_string());
                }
            }
        }
        if let Some(arr) = value
            .get("linked_connection_folders")
            .and_then(|v| v.as_array())
        {
            for item in arr.iter().filter_map(|v| v.as_str()) {
                let clean = item.trim();
                if !clean.is_empty() {
                    let p = PathBuf::from(clean);
                    if !prefs.linked_connection_folders.contains(&p) {
                        prefs.linked_connection_folders.push(p);
                    }
                }
            }
        }
        if let Some(ai) = value
            .get("ai_agents")
            .and_then(|v| serde_json::from_value::<AiAgentPrefs>(v.clone()).ok())
        {
            prefs.ai_agents = ai;
        }
        if let Some(usage) = value
            .get("ai_usage")
            .and_then(|v| serde_json::from_value::<AiUsagePrefs>(v.clone()).ok())
        {
            prefs.ai_usage = usage;
        }
        // Per-field so one bad value keeps the rest.
        if let Some(u) = value.get("updates").and_then(|v| v.as_object()) {
            if let Some(b) = u.get("auto_check").and_then(|v| v.as_bool()) {
                prefs.updates.auto_check = b;
            }
            if let Some(c) = u
                .get("channel")
                .and_then(|v| serde_json::from_value(v.clone()).ok())
            {
                prefs.updates.channel = Some(c);
            }
        }
        // Per-field so one bad value keeps the rest.
        if let Some(st) = value.get("star").and_then(|v| v.as_object()) {
            let count = |k: &str| {
                st.get(k)
                    .and_then(|v| v.as_u64())
                    .map(|n| n.min(u32::MAX as u64) as u32)
            };
            if let Some(n) = count("launches") {
                prefs.star.launches = n;
            }
            if let Some(n) = count("next_ask") {
                prefs.star.next_ask = n;
            }
            if let Some(b) = st.get("done").and_then(|v| v.as_bool()) {
                prefs.star.done = b;
            }
        }
        // Per-field so one bad value keeps the rest.
        if let Some(cv) = value.get("connection_view").and_then(|v| v.as_object()) {
            let d = &mut prefs.connection_view;
            if let Some(x) = cv
                .get("group_by")
                .and_then(|v| serde_json::from_value(v.clone()).ok())
            {
                d.group_by = x;
            }
            if let Some(x) = cv
                .get("sort_by")
                .and_then(|v| serde_json::from_value(v.clone()).ok())
            {
                d.sort_by = x;
            }
            if let Some(x) = cv
                .get("group_order")
                .and_then(|v| serde_json::from_value(v.clone()).ok())
            {
                d.group_order = x;
            }
            if let Some(x) = cv.get("favorites_only").and_then(|v| v.as_bool()) {
                d.favorites_only = x;
            }
            if let Some(x) = cv.get("show_group").and_then(|v| v.as_bool()) {
                d.show_group = x;
            }
            if let Some(x) = cv.get("show_tags").and_then(|v| v.as_bool()) {
                d.show_tags = x;
            }
        }
        prefs
    }

    /// Atomic write: temp file in the same directory, then rename.
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension("json.tmp");
        let json = serde_json::to_string_pretty(self).map_err(std::io::Error::other)?;
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(json.as_bytes())?;
        f.sync_all()?;
        std::fs::rename(&tmp, path)
    }
}

/// Returns the trimmed string at `key` if it is a non-empty JSON string.
fn parse_non_empty_trimmed(value: &serde_json::Value, key: &str) -> Option<String> {
    value
        .get(key)
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// `export` read leaf by leaf: a leaf the option types reject (wrong type, unknown variant) keeps
/// its default and nothing else is affected.
fn tolerant_export(stored: &serde_json::Value) -> ExportSettings {
    let mut merged = serde_json::to_value(ExportSettings::default()).unwrap_or_default();
    let mut leaves = Vec::new();
    collect_leaves(stored, String::new(), &mut leaves);
    for (pointer, leaf) in leaves {
        let Some(slot) = merged.pointer_mut(&pointer) else {
            continue;
        };
        let old = std::mem::replace(slot, leaf);
        if serde_json::from_value::<ExportSettings>(merged.clone()).is_err()
            && let Some(slot) = merged.pointer_mut(&pointer)
        {
            *slot = old;
        }
    }
    let mut settings: ExportSettings = serde_json::from_value(merged).unwrap_or_default();
    // The dialog offers only these batch sizes.
    if !matches!(settings.sql.rows_per_insert, 1 | 100 | 1000) {
        settings.sql.rows_per_insert = SqlOptions::default().rows_per_insert;
    }
    settings
}

/// JSON pointers of every non-object value under `value`.
fn collect_leaves(
    value: &serde_json::Value,
    pointer: String,
    out: &mut Vec<(String, serde_json::Value)>,
) {
    match value.as_object() {
        Some(map) => {
            for (key, child) in map {
                let key = key.replace('~', "~0").replace('/', "~1");
                collect_leaves(child, format!("{pointer}/{key}"), out);
            }
        }
        None if !pointer.is_empty() => out.push((pointer, value.clone())),
        None => {}
    }
}

/// A path that is not valid UTF-8 cannot be written to JSON; it is skipped rather than failing
/// the whole save.
fn serialize_dir<S: serde::Serializer>(dir: &Option<PathBuf>, s: S) -> Result<S::Ok, S::Error> {
    s.serialize_some(&dir.as_deref().and_then(Path::to_str))
}

/// The persisted prefs, shared by everything that changes them (theme switch, column
/// toggles). [`Self::update`] changes fields under a short lock from the UI thread;
/// [`Self::flush`] writes the latest state from a background thread. Writes are serialized by
/// a separate lock that `update` never takes, so a slow disk never blocks the UI, two writes
/// never share the temp file, and the last change always lands last.
#[derive(Debug, Clone, Default)]
pub struct PrefsWriter {
    state: Arc<Mutex<Pending>>,
    write: Arc<Mutex<()>>,
}

#[derive(Debug, Default)]
struct Pending {
    prefs: UiPrefs,
    dirty: bool,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl PrefsWriter {
    /// Starts from the prefs on disk (nothing to write yet).
    pub fn new(prefs: UiPrefs) -> Self {
        Self {
            state: Arc::new(Mutex::new(Pending {
                prefs,
                dirty: false,
            })),
            write: Arc::default(),
        }
    }

    /// The latest prefs, including changes not yet written.
    pub fn current(&self) -> UiPrefs {
        lock(&self.state).prefs.clone()
    }

    /// Changes some fields; the next flush writes them.
    pub fn update(&self, change: impl FnOnce(&mut UiPrefs)) {
        let mut state = lock(&self.state);
        change(&mut state.prefs);
        state.dirty = true;
    }

    /// Writes the latest prefs if anything changed since the last write. A failed write is
    /// ignored (the prefs are a convenience; the next change tries again).
    pub fn flush(&self, path: &Path) {
        self.flush_with(|prefs| {
            let _ = prefs.save(path);
        });
    }

    /// [`Self::flush`] with the write supplied by the caller.
    pub fn flush_with(&self, save: impl FnOnce(&UiPrefs)) {
        let _writing = lock(&self.write);
        // Taken while holding the write lock, so an older value can never be written after a
        // newer one; the state lock is released before the (slow) write.
        let latest = {
            let mut state = lock(&self.state);
            std::mem::take(&mut state.dirty).then(|| state.prefs.clone())
        };
        if let Some(prefs) = latest {
            save(&prefs);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::export::{Delimiter, ExportFormat, ExportSettings};

    #[test]
    fn stale_accounts_of_a_single_account_provider_fall_back_to_system() {
        use manta_core::agent::BuiltInAgent;
        use manta_core::agent_account::ManagedAccount;
        let mut a = AiAgentPrefs::default();
        a.add_managed_account(ManagedAccount {
            id: "old".into(),
            provider: BuiltInAgent::Antigravity,
            label: String::new(),
            created_at_ms: 0,
        });
        a.set_active_account(BuiltInAgent::Antigravity, "old".to_string());
        assert_eq!(a.active_account_id(BuiltInAgent::Antigravity), "system");
        assert_eq!(a.active_account_label(BuiltInAgent::Antigravity), "System default");
    }

    #[test]
    fn account_labels_name_the_system_account_and_number_unnamed_ones() {
        use manta_core::agent::BuiltInAgent;
        use manta_core::agent_account::ManagedAccount;
        let mut a = AiAgentPrefs::default();
        for (id, label) in [("x", ""), ("y", "Work")] {
            a.add_managed_account(ManagedAccount {
                id: id.into(),
                provider: BuiltInAgent::Codex,
                label: label.into(),
                created_at_ms: 0,
            });
        }
        assert_eq!(a.account_label(BuiltInAgent::Codex, "system"), "System default");
        assert_eq!(a.account_label(BuiltInAgent::Codex, "x"), "Account 2");
        assert_eq!(a.account_label(BuiltInAgent::Codex, "y"), "Work");

        let found = [
            (BuiltInAgent::Codex, "x".to_string(), "x@example.com".to_string()),
            (BuiltInAgent::Codex, "y".to_string(), "y@example.com".to_string()),
        ];
        assert!(a.name_unnamed_accounts(&found));
        assert_eq!(a.account_label(BuiltInAgent::Codex, "x"), "x@example.com");
        assert_eq!(a.account_label(BuiltInAgent::Codex, "y"), "Work", "a chosen name stays");
        assert!(!a.name_unnamed_accounts(&found), "nothing left to name");
    }

    #[test]
    fn is_default_view_ignores_hidden_group_order() {
        let d = ConnectionViewPrefs::default();
        assert!(d.is_default_view());
        let hidden = ConnectionViewPrefs { group_order: GroupOrder::Name, ..d };
        assert!(hidden.is_default_view());
        let shown = ConnectionViewPrefs { group_by: GroupBy::Group, ..hidden };
        assert!(!shown.is_default_view());
        assert!(!ConnectionViewPrefs { show_tags: false, ..d }.is_default_view());
    }

    #[test]
    fn connection_view_defaults_when_missing() {
        assert_eq!(
            load_text("{}").connection_view,
            ConnectionViewPrefs::default()
        );
    }

    #[test]
    fn connection_view_round_trip() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("ui.json");
        let prefs = UiPrefs {
            connection_view: ConnectionViewPrefs {
                group_by: GroupBy::Engine,
                sort_by: SortBy::Name,
                group_order: GroupOrder::Name,
                favorites_only: true,
                show_group: false,
                show_tags: false,
            },
            ..UiPrefs::default()
        };
        prefs.save(&p).unwrap();
        assert_eq!(UiPrefs::load(&p).connection_view, prefs.connection_view);
    }

    #[test]
    fn connection_view_tolerates_bad_values() {
        let v = load_text(r#"{"connection_view":{"group_by":"bogus","show_tags":false}}"#)
            .connection_view;
        assert_eq!(v.group_by, GroupBy::None);
        assert!(!v.show_tags);
    }

    #[test]
    fn connection_view_new_fields_default_true() {
        let v = load_text(r#"{"connection_view":{"sort_by":"name"}}"#).connection_view;
        assert!(v.show_group && v.show_tags);
        assert_eq!(v.group_by, GroupBy::None);
        let v: ConnectionViewPrefs = serde_json::from_str("{}").unwrap();
        assert!(v.show_group && v.show_tags);
    }

    #[test]
    fn connection_view_env_group_by_loads_as_none() {
        let v = load_text(r#"{"connection_view":{"group_by":"env","sort_by":"name"}}"#)
            .connection_view;
        assert_eq!(v.group_by, GroupBy::None);
        assert_eq!(v.sort_by, SortBy::Name);
    }

    #[test]
    fn connection_view_show_fields_round_trip() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("ui.json");
        let mut prefs = UiPrefs::default();
        prefs.connection_view.show_group = false;
        prefs.connection_view.show_tags = false;
        prefs.save(&p).unwrap();
        let v = UiPrefs::load(&p).connection_view;
        assert!(!v.show_group && !v.show_tags);
    }

    #[test]
    fn mcp_agent_cross_connection_loads_and_round_trips() {
        assert!(load_text(r#"{"mcp":{"agent_cross_connection":true}}"#).mcp.agent_cross_connection);
        assert!(!load_text("{}").mcp.agent_cross_connection);
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("ui.json");
        let mut prefs = UiPrefs::default();
        prefs.mcp.agent_cross_connection = true;
        prefs.save(&p).unwrap();
        assert!(UiPrefs::load(&p).mcp.agent_cross_connection);
    }

    fn load_text(text: &str) -> UiPrefs {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("ui.json");
        std::fs::write(&p, text).unwrap();
        UiPrefs::load(&p)
    }

    #[test]
    fn legacy_database_tab_loads_as_inspector() {
        let loaded = load_text(r#"{"right_panel_tab":"database"}"#);
        assert_eq!(loaded.right_panel_tab, RightDockTab::Inspector);
    }

    #[test]
    fn legacy_usage_tab_loads_as_inspector() {
        let loaded = load_text(r#"{"right_panel_tab":"usage"}"#);
        assert_eq!(loaded.right_panel_tab, RightDockTab::Inspector);
    }

    #[test]
    fn default_right_panel_tab_is_inspector() {
        assert_eq!(UiPrefs::default().right_panel_tab, RightDockTab::Inspector);
    }

    #[test]
    fn export_settings_round_trip() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("ui.json");
        let mut want = UiPrefs::default();
        want.export.format = ExportFormat::SqlInsert;
        want.export.csv.delimiter = Delimiter::Tab;
        want.export.csv.bom = true;
        want.export.json.lines = true;
        want.export.sql.rows_per_insert = 1000;
        want.export.sql.create_table = true;
        want.export_dir = Some(PathBuf::from("/tmp/out"));
        want.save(&p).unwrap();
        assert_eq!(UiPrefs::load(&p), want);
    }

    #[test]
    fn export_settings_tolerant() {
        let got = load_text(r#"{"export": {"format": "bogus", "csv": {"header": false}}}"#);
        let mut want = ExportSettings::default();
        want.csv.header = false;
        assert_eq!(got.export, want);
        assert_eq!(got.export_dir, None);
        assert_eq!(load_text("{}").export, ExportSettings::default());
        assert_eq!(
            load_text(r#"{"export": 5, "export_dir": 7}"#),
            UiPrefs::default()
        );
    }

    #[test]
    fn export_settings_bad_leaves_fall_back_individually() {
        let got = load_text(
            r#"{"export": {"format": "json",
                "csv": {"delimiter": "pipe", "header": "yes", "bom": true},
                "json": {"lines": true},
                "sql": {"rows_per_insert": 7, "create_table": true}}}"#,
        );
        let mut want = ExportSettings {
            format: ExportFormat::Json,
            ..ExportSettings::default()
        };
        want.csv.bom = true;
        want.json.lines = true;
        want.sql.create_table = true;
        assert_eq!(got.export, want);
        for n in [0, 50, 70000] {
            let got = load_text(&format!(
                r#"{{"export": {{"sql": {{"rows_per_insert": {n}}}}}}}"#
            ));
            assert_eq!(got.export, ExportSettings::default());
        }
        let got = load_text(r#"{"export": {"sql": {"rows_per_insert": 1000}}}"#);
        assert_eq!(got.export.sql.rows_per_insert, 1000);
    }

    #[test]
    fn language_is_kept_and_an_unknown_one_follows_the_system() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("ui.json");
        let prefs = UiPrefs { language: Some(Language::PortugueseBrazil), ..UiPrefs::default() };
        prefs.save(&p).unwrap();
        assert!(std::fs::read_to_string(&p).unwrap().contains(r#""language": "pt-BR""#));
        assert_eq!(UiPrefs::load(&p).language, Some(Language::PortugueseBrazil));
        let got = load_text(r#"{"language": "xx", "theme": "dark"}"#);
        assert_eq!((got.language, got.theme), (None, ThemePref::Dark));
    }

    #[cfg(unix)]
    #[test]
    fn non_utf8_export_dir_does_not_block_saving() {
        use std::os::unix::ffi::OsStringExt;
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("ui.json");
        let bad = PathBuf::from(std::ffi::OsString::from_vec(vec![b'/', 0xff]));
        let prefs = UiPrefs {
            theme: ThemePref::Dark,
            export_dir: Some(bad),
            ..UiPrefs::default()
        };
        prefs.save(&p).unwrap();
        let got = UiPrefs::load(&p);
        assert_eq!(got.theme, ThemePref::Dark);
        assert_eq!(got.export_dir, None);
    }

    #[test]
    fn collapsed_connection_groups_round_trip_and_tolerant_load() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("ui.json");
        let prefs = UiPrefs {
            collapsed_connection_groups: vec!["__favorites__".into(), "group:Work".into()],
            ..UiPrefs::default()
        };
        prefs.save(&p).unwrap();
        assert_eq!(
            UiPrefs::load(&p).collapsed_connection_groups,
            vec!["__favorites__".to_string(), "group:Work".to_string()]
        );

        let tolerant = load_text(
            r#"{"collapsed_connection_groups": ["  group:Work  ", "", 42, "group:Work", "__ungrouped__"]}"#,
        );
        assert_eq!(
            tolerant.collapsed_connection_groups,
            vec!["group:Work".to_string(), "__ungrouped__".to_string()]
        );
        assert!(
            load_text(r#"{"collapsed_connection_groups": "invalid"}"#)
                .collapsed_connection_groups
                .is_empty()
        );

        let with_backup = UiPrefs {
            backup_dir: Some(PathBuf::from("/tmp/backups")),
            ..UiPrefs::default()
        };
        with_backup.save(&p).unwrap();
        assert_eq!(
            UiPrefs::load(&p).backup_dir,
            Some(PathBuf::from("/tmp/backups"))
        );
        assert_eq!(load_text(r#"{"backup_dir": 99}"#).backup_dir, None);
    }

    #[test]
    fn has_account_only_for_existing_accounts() {
        let mut prefs = AiAgentPrefs::default();
        prefs.add_managed_account(ManagedAccount {
            id: "work".into(),
            provider: BuiltInAgent::ClaudeCode,
            label: "Work".into(),
            created_at_ms: 0,
        });
        assert!(prefs.has_account(BuiltInAgent::ClaudeCode, SYSTEM_ACCOUNT_ID));
        assert!(prefs.has_account(BuiltInAgent::ClaudeCode, "work"));
        assert!(!prefs.has_account(BuiltInAgent::Codex, "work"));
        prefs.remove_managed_account(BuiltInAgent::ClaudeCode, "work");
        assert!(!prefs.has_account(BuiltInAgent::ClaudeCode, "work"));
    }

    #[test]
    fn prefs_roundtrip_updates() {
        let legacy = load_text(r#"{"theme":"dark"}"#);
        assert!(legacy.updates.auto_check);
        assert_eq!(legacy.updates.channel, None);

        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("ui.json");
        let mut prefs = UiPrefs::default();
        prefs.updates.auto_check = false;
        prefs.updates.channel = Some(crate::update::fetch::Channel::Beta);
        prefs.save(&p).unwrap();
        assert_eq!(UiPrefs::load(&p).updates, prefs.updates);

        let bad = load_text(r#"{"updates":{"auto_check":false,"channel":"Nightly"}}"#);
        assert!(!bad.updates.auto_check);
        assert_eq!(bad.updates.channel, None);
    }

    #[test]
    fn prefs_roundtrip_star() {
        use crate::star_prompt::StarPrefs;
        let legacy = load_text(r#"{"theme":"dark"}"#);
        assert_eq!(legacy.star, StarPrefs::default());

        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("ui.json");
        let mut prefs = UiPrefs::default();
        prefs.star = StarPrefs {
            launches: 4,
            next_ask: 9,
            done: true,
        };
        prefs.save(&p).unwrap();
        assert_eq!(UiPrefs::load(&p).star, prefs.star);

        let bad = load_text(r#"{"star":{"launches":"x","next_ask":9,"done":true}}"#);
        assert_eq!(
            bad.star,
            StarPrefs {
                launches: 0,
                next_ask: 9,
                done: true
            }
        );
    }

    #[test]
    fn ai_accounts_and_usage_prefs_round_trip_and_default_on_legacy_json() {
        let legacy = load_text(r#"{"theme":"dark","ai_agents":{}}"#);
        assert_eq!(
            legacy.ai_agents.active_account_id(BuiltInAgent::ClaudeCode),
            SYSTEM_ACCOUNT_ID
        );
        assert!(legacy.ai_usage.show_bottom_bar);
        assert_eq!(legacy.ai_usage.display_mode, UsageDisplayMode::Used);
        assert_eq!(legacy.ai_usage.popover_density, UsagePopoverDensity::Detailed);

        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("ui.json");
        let mut prefs = UiPrefs::default();
        prefs.ai_agents.add_managed_account(ManagedAccount {
            id: "clearer".into(),
            provider: BuiltInAgent::ClaudeCode,
            label: "Team · Clearer".into(),
            created_at_ms: 1234,
        });
        prefs
            .ai_agents
            .set_active_account(BuiltInAgent::ClaudeCode, "clearer");
        prefs.ai_usage.show_bottom_bar = false;
        prefs.ai_usage.display_mode = UsageDisplayMode::Remaining;
        prefs.ai_usage.popover_density = UsagePopoverDensity::Compact;

        prefs.save(&p).unwrap();
        let loaded = UiPrefs::load(&p);
        assert_eq!(
            loaded.ai_agents.active_account_id(BuiltInAgent::ClaudeCode),
            "clearer"
        );
        assert_eq!(
            loaded.ai_agents.active_account_label(BuiltInAgent::ClaudeCode),
            "Team · Clearer"
        );
        assert!(!loaded.ai_usage.show_bottom_bar);
        assert_eq!(loaded.ai_usage.display_mode, UsageDisplayMode::Remaining);
        assert_eq!(loaded.ai_usage.popover_density, UsagePopoverDensity::Compact);

        // Removing the active account falls back cleanly to system.
        let mut removed = loaded;
        removed
            .ai_agents
            .remove_managed_account(BuiltInAgent::ClaudeCode, "clearer");
        assert_eq!(
            removed.ai_agents.active_account_id(BuiltInAgent::ClaudeCode),
            SYSTEM_ACCOUNT_ID
        );
    }

    #[test]
    fn appearance_prefs_round_trip() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("ui.json");
        let want = UiPrefs {
            dark_theme_id: "dracula".into(),
            light_theme_id: "github-light".into(),
            ui_scale: UiScale::S120,
            mono_font_size: 15.5,
            ..UiPrefs::default()
        };
        want.save(&p).unwrap();
        assert_eq!(UiPrefs::load(&p), want);
    }

    #[test]
    fn appearance_prefs_load_is_backwards_compatible_and_tolerant() {
        let legacy = load_text(r#"{"theme": "dark"}"#);
        assert_eq!(legacy.theme, ThemePref::Dark);
        assert_eq!(legacy.dark_theme_id, "manta-dark");
        assert_eq!(legacy.light_theme_id, "manta-light");
        assert_eq!(legacy.ui_scale, UiScale::S100);
        assert_eq!(legacy.mono_font_size, 14.0);

        let corrupt = load_text(
            r#"{"ui_scale": 500, "mono_font_size": "bogus", "dark_theme_id": "   ", "light_theme_id": 123, "vim_mode": true}"#,
        );
        assert_eq!(corrupt.dark_theme_id, "manta-dark");
        assert_eq!(corrupt.light_theme_id, "manta-light");
        assert_eq!(corrupt.ui_scale, UiScale::S100);
        assert_eq!(corrupt.mono_font_size, 14.0);
        assert!(corrupt.vim_mode);

        assert_eq!(load_text(r#"{"mono_font_size": 99.0}"#).mono_font_size, 18.0);
        assert_eq!(load_text(r#"{"mono_font_size": 4.0}"#).mono_font_size, 12.0);
        assert_eq!(load_text(r#"{"ui_scale": 120}"#).ui_scale, UiScale::S120);
        assert_eq!(load_text(r#"{"ui_scale": "s120"}"#).ui_scale, UiScale::S120);
        assert_eq!(
            load_text(r#"{"dark_theme_id": "  nord  ", "light_theme_id": " solarized "}"#)
                .dark_theme_id,
            "nord"
        );
        assert_eq!(
            load_text(r#"{"dark_theme_id": "  nord  ", "light_theme_id": " solarized "}"#)
                .light_theme_id,
            "solarized"
        );
    }
}
