//! Full-Page Settings view (Orca-style architecture):
//! - Fixed 236px left sidebar with `← Back to app`, live `Search settings` (`Ctrl+F`), and 3
//!   navigation groups (`AI CAPABILITIES`, `WORKSPACE`, `DATA & STORAGE`).
//! - Sticky breadcrumb header (`Settings / Agents / Claude`) + top-right close button.
//! - Centered max-width 670px content column with hairline-bordered grouped cards.
//! - Unifies AI Agents (Master → Detail), AI Provider Accounts, Usage & Limits, Built-in MCP
//!   Server, Appearance, Data Grid, Query History, and Storage & Layouts.

use std::collections::HashMap;
use std::path::PathBuf;

use gpui_kit::assets::IconName;
use gpui_kit::base::FocusTrapElement as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::switch::Switch;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Disableable as _, Icon, Selectable as _, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use manta_app::mcp::{McpClientPreset, client_snippet};
use manta_app::settings_state::{
    SettingsGroup, SettingsRoute, SettingsSection, search_settings, step_back_on_escape,
};
use manta_app::ui::brand::agent_icon;
use manta_app::ui::chrome::segmented_switch;
use manta_app::ui::components::{
    access_pill, danger_button, engine_badge, env_dot, ghost_button, pill, primary_button,
};
use manta_app::ui::prefs::{
    AiAgentPrefs, AiUsagePrefs, HistoryRetentionDays, PageSize, QueryRowLimit, ThemePref, UiPrefs,
    UsageDisplayMode, UsagePopoverDensity,
};
use manta_app::ui::theme_runtime::{mono_font, palette, with_alpha};
use manta_app::ui::tokens::{GridDensity, Palette, TITLE_BAR_HEIGHT};
use manta_app::usage_state::{
    UsageStore, format_snapshot_compact, format_window_value, headline_metric_badge, meter_tone,
    snapshot_reset_caption, visual_fill_fraction,
};
use manta_core::agent::{AgentId, BuiltInAgent, CustomAgentProfile};
use manta_core::agent_account::{
    current_user_home, isolation_env_label, resolve_provider_accounts, supports_multi_account,
};
use manta_core::connection::ConnectionConfig;

use crate::views::usage_bar::{
    agent_icon_tile, meter_color, progress_track, render_windows_two_col,
};

const SIDEBAR_WIDTH: f32 = 236.;
const TOPBAR_HEIGHT: f32 = 44.;
const CONTENT_MAX_WIDTH: f32 = 720.;

#[derive(Debug, Clone)]
pub struct SettingsPaths {
    pub ui_prefs: Option<PathBuf>,
    pub table_prefs: Option<PathBuf>,
    pub history_db: PathBuf,
    pub data_dir: PathBuf,
}

#[derive(Debug, Clone)]
pub struct McpSectionProps {
    pub enabled: bool,
    pub bridge_error: Option<String>,
    pub socket_path: Option<String>,
    pub cli_present: bool,
    pub cli_path: PathBuf,
    pub token: Option<String>,
    pub token_error: Option<String>,
    pub connections: Vec<ConnectionConfig>,
    pub disabled_connections: Vec<String>,
}

pub enum SettingsEvent {
    SetTheme(ThemePref),
    SetGridDensity(GridDensity),
    SetDefaultPageSize(PageSize),
    SetQueryRowLimit(QueryRowLimit),
    SetExplorerPinConnections(bool),
    SetHistoryPaused(bool),
    SetHistoryRetentionDays(HistoryRetentionDays),
    ResetAllColumnLayouts,
    UpdateAiAgents(AiAgentPrefs),
    RescanAiAgents,
    SetUsagePrefs(AiUsagePrefs),
    RefreshUsage,
    SwitchAccount {
        provider: BuiltInAgent,
        account_id: String,
    },
    AddAccount {
        provider: BuiltInAgent,
        label: String,
    },
    LaunchAccountLogin {
        provider: BuiltInAgent,
        account_id: String,
    },
    RemoveAccount {
        provider: BuiltInAgent,
        account_id: String,
    },
    ToggleMcpEnabled(bool),
    ToggleMcpConnection(String),
    RegenerateMcpToken,
    Closed,
}

impl EventEmitter<SettingsEvent> for SettingsPage {}

pub struct SettingsPage {
    route: SettingsRoute,
    search_input: Entity<InputState>,
    search_query: String,
    _search_sub: Subscription,
    theme: ThemePref,
    grid_density: GridDensity,
    default_page_size: PageSize,
    query_row_limit: QueryRowLimit,
    explorer_pin_connections: bool,
    history_paused: bool,
    history_retention_days: HistoryRetentionDays,
    ai_agents: AiAgentPrefs,
    ai_usage: AiUsagePrefs,
    usage_store: UsageStore,
    detected_agents: HashMap<BuiltInAgent, Option<PathBuf>>,
    builtin_bin_input: Entity<InputState>,
    builtin_args_input: Entity<InputState>,
    new_profile_name: Entity<InputState>,
    new_profile_cmd: Entity<InputState>,
    adding_account_for: Option<BuiltInAgent>,
    new_account_label: Entity<InputState>,
    mcp: McpSectionProps,
    mcp_preset: McpClientPreset,
    mcp_copied: bool,
    mcp_confirm_regen: bool,
    paths: SettingsPaths,
    copied_path_label: Option<&'static str>,
    confirm_reset_layouts: bool,
    layouts_reset_done: bool,
    focus: FocusHandle,
}

impl SettingsPage {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        prefs: &UiPrefs,
        paths: SettingsPaths,
        initial_route: SettingsRoute,
        detected_agents: HashMap<BuiltInAgent, Option<PathBuf>>,
        usage_store: UsageStore,
        mcp: McpSectionProps,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let search_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Search settings"));
        let _search_sub = cx.subscribe(&search_input, |this, input, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::Change) {
                this.search_query = input.read(cx).value().to_string();
                cx.notify();
            }
        });
        let builtin_bin_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Optional custom binary path…")
        });
        let builtin_args_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Extra CLI args (supports {{skill_file}}, {{mcp_config}})")
        });
        let new_profile_name =
            cx.new(|cx| InputState::new(window, cx).placeholder("Profile name"));
        let new_profile_cmd = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(r#"Command (e.g. amp --context "{{skill_file}}")"#)
        });
        let new_account_label = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Account label (e.g. Work, Personal)")
        });

        let mut page = Self {
            route: initial_route,
            search_input,
            search_query: String::new(),
            _search_sub,
            theme: prefs.theme,
            grid_density: prefs.grid_density,
            default_page_size: prefs.default_page_size,
            query_row_limit: prefs.query_row_limit,
            explorer_pin_connections: prefs.explorer_pin_connections,
            history_paused: prefs.history_paused,
            history_retention_days: prefs.history_retention_days,
            ai_agents: prefs.ai_agents.clone(),
            ai_usage: prefs.ai_usage,
            usage_store,
            detected_agents,
            builtin_bin_input,
            builtin_args_input,
            new_profile_name,
            new_profile_cmd,
            adding_account_for: None,
            new_account_label,
            mcp,
            mcp_preset: McpClientPreset::ClaudeDesktop,
            mcp_copied: false,
            mcp_confirm_regen: false,
            paths,
            copied_path_label: None,
            confirm_reset_layouts: false,
            layouts_reset_done: false,
            focus: cx.focus_handle(),
        };

        if let Some(agent) = initial_route.agent_detail {
            page.load_agent_inputs(agent, window, cx);
        }
        page
    }

    pub fn focus_initial(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus.focus(window, cx);
    }

    pub fn navigate(&mut self, route: SettingsRoute, window: &mut Window, cx: &mut Context<Self>) {
        self.route = route;
        self.search_query.clear();
        self.search_input
            .update(cx, |inp, cx| inp.set_value("", window, cx));
        self.adding_account_for = None;
        self.confirm_reset_layouts = false;
        self.mcp_confirm_regen = false;
        if let Some(agent) = route.agent_detail {
            self.load_agent_inputs(agent, window, cx);
        }
        cx.notify();
    }

    pub fn sync_detected_agents(
        &mut self,
        detected: HashMap<BuiltInAgent, Option<PathBuf>>,
        cx: &mut Context<Self>,
    ) {
        self.detected_agents = detected;
        cx.notify();
    }

    pub fn sync_usage_store(&mut self, store: UsageStore, cx: &mut Context<Self>) {
        self.usage_store = store;
        cx.notify();
    }

    pub fn sync_ai_agents(&mut self, ai_agents: AiAgentPrefs, cx: &mut Context<Self>) {
        self.ai_agents = ai_agents;
        cx.notify();
    }

    pub fn sync_usage_prefs(&mut self, ai_usage: AiUsagePrefs, cx: &mut Context<Self>) {
        self.ai_usage = ai_usage;
        cx.notify();
    }

    pub fn sync_mcp(&mut self, mcp: McpSectionProps, cx: &mut Context<Self>) {
        self.mcp = mcp;
        self.mcp_confirm_regen = false;
        cx.notify();
    }

    pub fn handle_escape(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.adding_account_for.is_some() {
            self.adding_account_for = None;
            cx.notify();
            return true;
        }
        let had_search = !self.search_query.is_empty();
        if step_back_on_escape(&mut self.search_query, &mut self.route) {
            if had_search {
                self.search_input
                    .update(cx, |inp, cx| inp.set_value("", window, cx));
            }
            self.focus.focus(window, cx);
            cx.notify();
            true
        } else {
            false
        }
    }

    fn load_agent_inputs(
        &mut self,
        agent: BuiltInAgent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ov = self.ai_agents.builtin_override(agent);
        let bin_str = ov
            .binary_path
            .as_ref()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();
        self.builtin_bin_input
            .update(cx, |inp, cx| inp.set_value(bin_str, window, cx));
        self.builtin_args_input
            .update(cx, |inp, cx| inp.set_value(ov.extra_args, window, cx));
    }

    fn emit_ai_agents(&mut self, cx: &mut Context<Self>) {
        cx.emit(SettingsEvent::UpdateAiAgents(self.ai_agents.clone()));
        cx.notify();
    }

    fn emit_usage_prefs(&mut self, cx: &mut Context<Self>) {
        cx.emit(SettingsEvent::SetUsagePrefs(self.ai_usage));
        cx.notify();
    }

    fn save_builtin_override(&mut self, agent: BuiltInAgent, cx: &mut Context<Self>) {
        let bin_raw = self.builtin_bin_input.read(cx).value().trim().to_string();
        let args_raw = self.builtin_args_input.read(cx).value().trim().to_string();
        let entry = self.ai_agents.builtin_overrides.entry(agent).or_default();
        entry.binary_path = (!bin_raw.is_empty()).then(|| PathBuf::from(bin_raw));
        entry.extra_args = args_raw;
        self.emit_ai_agents(cx);
    }

    fn reset_builtin_override(
        &mut self,
        agent: BuiltInAgent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(ov) = self.ai_agents.builtin_overrides.get_mut(&agent) {
            ov.binary_path = None;
            ov.extra_args.clear();
        }
        self.load_agent_inputs(agent, window, cx);
        self.emit_ai_agents(cx);
    }

    fn add_custom_profile(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.new_profile_name.read(cx).value().trim().to_string();
        let command = self.new_profile_cmd.read(cx).value().trim().to_string();
        if name.is_empty() || command.is_empty() {
            return;
        }
        self.ai_agents.custom_profiles.push(CustomAgentProfile {
            id: uuid::Uuid::new_v4().to_string(),
            name,
            command,
            enabled: true,
        });
        self.new_profile_name
            .update(cx, |inp, cx| inp.set_value("", window, cx));
        self.new_profile_cmd
            .update(cx, |inp, cx| inp.set_value("", window, cx));
        self.emit_ai_agents(cx);
    }

    fn begin_add_account(
        &mut self,
        provider: BuiltInAgent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.adding_account_for = Some(provider);
        self.new_account_label
            .update(cx, |inp, cx| inp.set_value("", window, cx));
        self.new_account_label.focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    fn submit_add_account(
        &mut self,
        provider: BuiltInAgent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let label = self.new_account_label.read(cx).value().trim().to_string();
        if label.is_empty() {
            return;
        }
        self.adding_account_for = None;
        self.new_account_label
            .update(cx, |inp, cx| inp.set_value("", window, cx));
        cx.emit(SettingsEvent::AddAccount { provider, label });
        cx.notify();
    }

    fn is_mcp_conn_enabled(&self, id: &str) -> bool {
        !self.mcp.disabled_connections.iter().any(|d| d == id)
    }

    fn current_mcp_snippet(&self) -> Option<String> {
        let token = self.mcp.token.as_deref()?;
        Some(client_snippet(self.mcp_preset, &self.mcp.cli_path, token))
    }

    fn section_icon(section: SettingsSection) -> IconName {
        match section {
            SettingsSection::Agents => IconName::Bot,
            SettingsSection::Accounts => IconName::Shield,
            SettingsSection::Usage => IconName::Sparkles,
            SettingsSection::McpServer => IconName::Plug,
            SettingsSection::Appearance => IconName::Palette,
            SettingsSection::DataGrid => IconName::Table,
            SettingsSection::QueryHistory => IconName::ScrollText,
            SettingsSection::Storage => IconName::Database,
        }
    }

    // ─── Orca Card Primitives ─────────────────────────────────────────────────

    fn page_hero(
        title: &'static str,
        subtitle: &'static str,
        trailing: Option<AnyElement>,
        p: &Palette,
    ) -> Div {
        div()
            .flex()
            .items_start()
            .justify_between()
            .gap_4()
            .pb_1()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .text_size(px(18.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(p.text))
                            .child(title),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(p.muted))
                            .child(subtitle),
                    ),
            )
            .children(trailing)
    }

    fn card(p: &Palette) -> Div {
        div()
            .rounded(px(10.))
            .border_1()
            .border_color(rgb(p.border))
            .bg(rgb(p.panel))
            .overflow_hidden()
            .flex()
            .flex_col()
    }

    fn card_row(
        title: impl Into<SharedString>,
        description: Option<SharedString>,
        control: impl IntoElement,
        divided: bool,
        p: &Palette,
    ) -> Div {
        div()
            .px_4()
            .py_3()
            .when(divided, |d| d.border_t_1().border_color(rgb(p.border)))
            .flex()
            .items_center()
            .justify_between()
            .gap_4()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap_0p5()
                    .child(
                        div()
                            .text_size(px(13.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(p.text))
                            .child(title.into()),
                    )
                    .when_some(description, |d, desc| {
                        d.child(
                            div()
                                .text_xs()
                                .text_color(rgb(p.muted))
                                .child(desc),
                        )
                    }),
            )
            .child(div().flex_none().child(control))
    }

    fn section_header(
        title: impl Into<SharedString>,
        count_pill: Option<String>,
        subtitle: Option<&'static str>,
        trailing: Option<AnyElement>,
        p: &Palette,
    ) -> Div {
        div()
            .flex()
            .items_center()
            .justify_between()
            .gap_3()
            .mb_2()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_0p5()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .text_size(px(13.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(p.text))
                                    .child(title.into()),
                            )
                            .when_some(count_pill, |d, cnt| {
                                d.child(
                                    div()
                                        .px_2()
                                        .py(px(1.))
                                        .rounded_full()
                                        .bg(rgb(p.hover))
                                        .border_1()
                                        .border_color(rgb(p.border))
                                        .text_size(px(10.5))
                                        .text_color(rgb(p.muted))
                                        .child(cnt),
                                )
                            }),
                    )
                    .when_some(subtitle, |d, sub| {
                        d.child(div().text_xs().text_color(rgb(p.muted)).child(sub))
                    }),
            )
            .children(trailing)
    }

    // ─── Sidebar & Top Bar ────────────────────────────────────────────────────

    fn render_sidebar(&self, p: &Palette, cx: &mut Context<Self>) -> Div {
        let back_btn = div()
            .id("settings-back-to-app")
            .h(px(TOPBAR_HEIGHT))
            .px_3p5()
            .flex()
            .items_center()
            .gap_2()
            .text_size(px(12.5))
            .text_color(rgb(p.muted))
            .cursor_pointer()
            .hover(|s| s.bg(rgb(p.hover)).text_color(rgb(p.text)))
            .on_click(cx.listener(|_, _: &ClickEvent, _, cx| {
                cx.emit(SettingsEvent::Closed);
            }))
            .child(Icon::new(IconName::ArrowLeft).size_3p5())
            .child("Back to app");

        let search_box = div()
            .px_3()
            .pb_2p5()
            .pt_1()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .px_2()
                    .py_1()
                    .rounded(px(8.))
                    .bg(rgb(p.bg))
                    .border_1()
                    .border_color(rgb(p.border))
                    .child(
                        Icon::new(IconName::Search)
                            .size_3p5()
                            .text_color(rgb(p.muted))
                            .flex_none(),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(Input::new(&self.search_input).appearance(false).xsmall()),
                    )
                    .child(
                        div()
                            .px_1p5()
                            .py(px(1.))
                            .rounded(px(4.))
                            .bg(rgb(p.hover))
                            .text_size(px(10.))
                            .text_color(rgb(p.muted))
                            .child(if cfg!(target_os = "macos") {
                                "⌘F"
                            } else {
                                "Ctrl+F"
                            }),
                    ),
            );

        let nav_groups = SettingsGroup::ALL.into_iter().map(|group| {
            let items = SettingsSection::ALL
                .into_iter()
                .filter(|s| s.group() == group)
                .map(|section| {
                    let active =
                        self.search_query.trim().is_empty() && self.route.section == section;
                    div()
                        .id(SharedString::from(format!("settings-nav-{section:?}")))
                        .h(px(32.))
                        .px_2p5()
                        .rounded(px(7.))
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .text_size(px(12.5))
                        .cursor_pointer()
                        .when(active, |d| {
                            d.bg(rgb(p.selected))
                                .text_color(rgb(p.text))
                                .font_weight(FontWeight::MEDIUM)
                        })
                        .when(!active, |d| {
                            d.text_color(rgb(p.muted))
                                .hover(|s| s.bg(rgb(p.hover)).text_color(rgb(p.text)))
                        })
                        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                            this.navigate(SettingsRoute::section(section), window, cx);
                        }))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .min_w_0()
                                .child(Icon::new(Self::section_icon(section)).size_3p5().flex_none())
                                .child(div().truncate().child(section.label())),
                        )
                        .when_some(section.optional_badge(), |d, badge| {
                            d.child(
                                div()
                                    .px_1()
                                    .py(px(1.))
                                    .rounded(px(4.))
                                    .bg(with_alpha(p.muted, 0.14))
                                    .text_size(px(9.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(p.muted))
                                    .child(badge),
                            )
                        })
                });

            div()
                .flex()
                .flex_col()
                .gap_0p5()
                .child(
                    div()
                        .px_2p5()
                        .pt_2()
                        .pb_1()
                        .text_size(px(10.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(p.muted))
                        .child(group.title()),
                )
                .children(items)
        });

        div()
            .w(px(SIDEBAR_WIDTH))
            .flex_none()
            .h_full()
            .bg(rgb(p.sidebar))
            .border_r_1()
            .border_color(rgb(p.border))
            .flex()
            .flex_col()
            .child(back_btn)
            .child(search_box)
            .child(
                div()
                    .id("settings-nav-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .px_2p5()
                    .pb_4()
                    .flex()
                    .flex_col()
                    .gap_2p5()
                    .children(nav_groups),
            )
    }

    fn render_topbar(&self, p: &Palette, cx: &mut Context<Self>) -> Div {
        let crumb = if !self.search_query.trim().is_empty() {
            div()
                .flex()
                .items_center()
                .gap_2()
                .text_size(px(12.5))
                .child(div().text_color(rgb(p.muted)).child("Settings"))
                .child(div().text_color(rgb(p.muted)).child("/"))
                .child(
                    div()
                        .text_color(rgb(p.text))
                        .font_weight(FontWeight::MEDIUM)
                        .child(format!("Search \"{}\"", self.search_query.trim())),
                )
        } else if let Some(agent) = self.route.agent_detail {
            div()
                .flex()
                .items_center()
                .gap_2()
                .text_size(px(12.5))
                .child(div().text_color(rgb(p.muted)).child("Settings"))
                .child(div().text_color(rgb(p.muted)).child("/"))
                .child(
                    div()
                        .id("settings-crumb-agents")
                        .px_1()
                        .rounded(px(4.))
                        .text_color(rgb(p.muted))
                        .cursor_pointer()
                        .hover(|s| s.bg(rgb(p.hover)).text_color(rgb(p.text)))
                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                            this.navigate(SettingsRoute::section(SettingsSection::Agents), window, cx);
                        }))
                        .child("Agents"),
                )
                .child(div().text_color(rgb(p.muted)).child("/"))
                .child(
                    div()
                        .text_color(rgb(p.text))
                        .font_weight(FontWeight::MEDIUM)
                        .child(agent.display_name()),
                )
        } else {
            div()
                .flex()
                .items_center()
                .gap_2()
                .text_size(px(12.5))
                .child(div().text_color(rgb(p.muted)).child("Settings"))
                .child(div().text_color(rgb(p.muted)).child("/"))
                .child(
                    div()
                        .text_color(rgb(p.text))
                        .font_weight(FontWeight::MEDIUM)
                        .child(self.route.section.label()),
                )
        };

        div()
            .h(px(TOPBAR_HEIGHT))
            .flex_none()
            .px_5()
            .border_b_1()
            .border_color(rgb(p.border))
            .flex()
            .items_center()
            .justify_between()
            .child(crumb)
            .child(
                div()
                    .id("settings-close-btn")
                    .w(px(28.))
                    .h(px(28.))
                    .rounded(px(6.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_color(rgb(p.muted))
                    .cursor_pointer()
                    .hover(|s| s.bg(rgb(p.hover)).text_color(rgb(p.text)))
                    .tooltip(|w, cx| Tooltip::new("Back to app (Esc)").build(w, cx))
                    .on_click(cx.listener(|_, _: &ClickEvent, _, cx| {
                        cx.emit(SettingsEvent::Closed);
                    }))
                    .child(Icon::new(IconName::Close).size_4()),
            )
    }

    // ─── Search Results ───────────────────────────────────────────────────────

    fn render_search_results(&self, p: &Palette, cx: &mut Context<Self>) -> Div {
        let hits = search_settings(&self.search_query);
        if hits.is_empty() {
            return div()
                .py_10()
                .flex()
                .items_center()
                .justify_center()
                .text_sm()
                .text_color(rgb(p.muted))
                .child(format!(
                    "No settings matching \"{}\"",
                    self.search_query.trim()
                ));
        }

        let rows = hits.into_iter().enumerate().map(|(idx, item)| {
            let route = SettingsRoute {
                section: item.section,
                agent_detail: item.agent_detail,
            };
            div()
                .id(("settings-search-hit", idx))
                .px_4()
                .py_3()
                .when(idx > 0, |d| d.border_t_1().border_color(rgb(p.border)))
                .flex()
                .items_center()
                .justify_between()
                .gap_3()
                .cursor_pointer()
                .hover(|s| s.bg(rgb(p.hover)))
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                    this.navigate(route, window, cx);
                }))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap_0p5()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    div()
                                        .text_size(px(13.))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(rgb(p.text))
                                        .child(item.title),
                                )
                                .child(
                                    div()
                                        .px_1p5()
                                        .py(px(1.))
                                        .rounded(px(4.))
                                        .bg(rgb(p.hover))
                                        .text_size(px(10.))
                                        .text_color(rgb(p.muted))
                                        .child(item.section.label()),
                                ),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgb(p.muted))
                                .child(item.description),
                        ),
                )
                .child(
                    Icon::new(IconName::ChevronRight)
                        .size_4()
                        .text_color(rgb(p.muted)),
                )
        });

        div()
            .flex()
            .flex_col()
            .child(Self::section_header(
                "Search results",
                Some(format!("{} matches", search_settings(&self.search_query).len())),
                None,
                None,
                p,
            ))
            .child(Self::card(p).children(rows))
    }

    // ─── Section 1: Agents (Master List ↔ Detail Drill-In) ───────────────────

    fn render_agents_master(&self, p: &Palette, cx: &mut Context<Self>) -> Div {
        let mono = mono_font(cx);
        let default_label = match &self.ai_agents.default_agent {
            Some(AgentId::BuiltIn(b)) => b.display_name().to_string(),
            Some(AgentId::CustomProfile(id)) => self
                .ai_agents
                .custom_profile(id)
                .map(|pr| pr.name.clone())
                .unwrap_or_else(|| "Auto (first installed)".into()),
            _ => "Auto (first installed)".into(),
        };

        let mut installed = Vec::new();
        let mut available = Vec::new();
        for agent in BuiltInAgent::ALL {
            if self.detected_agents.get(&agent).and_then(Option::as_ref).is_some() {
                installed.push(agent);
            } else {
                available.push(agent);
            }
        }

        let bar_switch = Switch::new("settings-agents-bottom-bar")
            .small()
            .checked(self.ai_usage.show_bottom_bar)
            .on_click(cx.listener(|this, checked: &bool, _, cx| {
                this.ai_usage.show_bottom_bar = *checked;
                this.emit_usage_prefs(cx);
            }));

        let defaults_card = Self::card(p)
            .child(Self::card_row(
                "Default Agent",
                Some("Opened first when clicking + or launching an AI agent tab.".into()),
                div()
                    .px_2p5()
                    .py_1()
                    .rounded(px(6.))
                    .bg(rgb(p.hover))
                    .border_1()
                    .border_color(rgb(p.border))
                    .text_xs()
                    .text_color(rgb(p.text))
                    .child(default_label),
                false,
                p,
            ))
            .child(Self::card_row(
                "Bottom usage status bar",
                Some("Show live 5h/weekly quota strip at the bottom of the workspace.".into()),
                bar_switch,
                true,
                p,
            ));

        let render_agent_row = |idx: usize, agent: BuiltInAgent, dimmed: bool, cx: &mut Context<Self>| {
            let enabled = self.ai_agents.is_builtin_enabled(agent);
            let is_default = self.ai_agents.default_agent == Some(AgentId::BuiltIn(agent));
            let ov = self.ai_agents.builtin_override(agent);
            let cmd_preview = {
                let bin = ov
                    .binary_path
                    .as_ref()
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|| agent.default_binary().to_string());
                if ov.extra_args.trim().is_empty() {
                    if dimmed {
                        format!("{bin} · Not found on PATH")
                    } else {
                        bin
                    }
                } else {
                    format!("{bin} {}", ov.extra_args.trim())
                }
            };
            let acct_id = self.ai_agents.active_account_id(agent).to_string();
            let acct_label = self.ai_agents.active_account_label(agent);
            let snap = self.usage_store.get(agent, &acct_id);
            let metric_badge =
                snap.and_then(|s| headline_metric_badge(s, self.ai_usage.display_mode));
            let headline_bar = snap.and_then(|s| {
                let w = s
                    .windows
                    .iter()
                    .max_by_key(|w| w.used_percent.unwrap_or(0))
                    .or_else(|| s.windows.first())?;
                Some((
                    visual_fill_fraction(w, self.ai_usage.display_mode),
                    meter_color(meter_tone(w), p),
                ))
            });

            div()
                .id(("settings-agent-row", agent as usize))
                .px_4()
                .py_3()
                .when(idx > 0, |d| d.border_t_1().border_color(rgb(p.border)))
                .flex()
                .items_center()
                .justify_between()
                .gap_3()
                .cursor_pointer()
                .hover(|s| s.bg(rgb(p.hover)))
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                    this.navigate(SettingsRoute::agent_detail(agent), window, cx);
                }))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .items_center()
                        .gap_3()
                        .child(if dimmed {
                            div()
                                .w(px(32.))
                                .h(px(32.))
                                .rounded(px(8.))
                                .bg(rgb(p.bg))
                                .border_1()
                                .border_color(rgb(p.border))
                                .flex()
                                .items_center()
                                .justify_center()
                                .flex_none()
                                .child(
                                    Icon::new(agent_icon(&AgentId::BuiltIn(agent)))
                                        .size_4()
                                        .text_color(rgb(p.muted)),
                                )
                        } else {
                            agent_icon_tile(agent, 32., 16.)
                        })
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap_0p5()
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_2()
                                        .child(
                                            div()
                                                .text_size(px(13.))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(rgb(if dimmed || !enabled {
                                                    p.muted
                                                } else {
                                                    p.text
                                                }))
                                                .child(agent.display_name()),
                                        )
                                        .when(is_default, |d| {
                                            d.child(pill(
                                                "Default",
                                                None,
                                                p.accent,
                                                with_alpha(p.accent, 0.14),
                                            ))
                                        }),
                                )
                                .child(
                                    div()
                                        .font_family(mono.clone())
                                        .text_size(px(11.))
                                        .text_color(rgb(p.muted))
                                        .truncate()
                                        .child(cmd_preview),
                                ),
                        ),
                )
                .child(
                    div()
                        .flex_none()
                        .flex()
                        .items_center()
                        .gap_2p5()
                        .when(!dimmed && supports_multi_account(agent), |d| {
                            d.child(
                                div()
                                    .px_2()
                                    .py(px(3.))
                                    .rounded(px(6.))
                                    .bg(rgb(p.bg))
                                    .border_1()
                                    .border_color(rgb(p.border))
                                    .flex()
                                    .items_center()
                                    .gap_1p5()
                                    .text_size(px(11.))
                                    .text_color(rgb(p.muted))
                                    .child(acct_label)
                                    .when_some(headline_bar, |c, (fill, col)| {
                                        c.child(
                                            div()
                                                .w(px(28.))
                                                .child(progress_track(fill, col, 4., p)),
                                        )
                                    })
                                    .when_some(metric_badge, |c, m| {
                                        c.child(
                                            div()
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(rgb(p.text))
                                                .child(m),
                                        )
                                    }),
                            )
                        })
                        .child(
                            div()
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .child(
                                    Switch::new(("settings-agent-en", agent as usize))
                                        .small()
                                        .checked(enabled)
                                        .on_click(cx.listener(move |this, checked: &bool, _, cx| {
                                            this.ai_agents
                                                .builtin_overrides
                                                .entry(agent)
                                                .or_default()
                                                .enabled = *checked;
                                            this.emit_ai_agents(cx);
                                        })),
                                ),
                        )
                        .child(
                            Icon::new(IconName::ChevronRight)
                                .size_4()
                                .text_color(rgb(p.muted)),
                        ),
                )
        };

        let installed_section = div()
            .flex()
            .flex_col()
            .child(Self::section_header(
                "Installed",
                Some(format!("{} detected", installed.len())),
                None,
                Some(
                    ghost_button("settings-agents-refresh", "Refresh", Some(IconName::RefreshCw))
                        .on_click(cx.listener(|_, _: &ClickEvent, _, cx| {
                            cx.emit(SettingsEvent::RescanAiAgents);
                        }))
                        .into_any_element(),
                ),
                p,
            ))
            .child(if installed.is_empty() {
                Self::card(p).child(
                    div()
                        .px_4()
                        .py_4()
                        .text_xs()
                        .text_color(rgb(p.muted))
                        .child("No built-in CLI agents detected on PATH. Click any provider below to set a custom binary path."),
                )
            } else {
                Self::card(p).children(
                    installed
                        .iter()
                        .enumerate()
                        .map(|(i, a)| render_agent_row(i, *a, false, cx)),
                )
            });

        let available_section = div()
            .flex()
            .flex_col()
            .child(Self::section_header(
                "Available to Install",
                Some(format!("{} agents", available.len())),
                Some("Click any provider to configure a custom binary path or launch arguments."),
                None,
                p,
            ))
            .child(Self::card(p).children(
                available
                    .iter()
                    .enumerate()
                    .map(|(i, a)| render_agent_row(i, *a, true, cx)),
            ));

        // Custom Agent Profiles card
        let custom_rows: Vec<Div> = self
            .ai_agents
            .custom_profiles
            .iter()
            .enumerate()
            .map(|(idx, prof)| {
                let id_en = prof.id.clone();
                let id_del = prof.id.clone();
                let id_def = prof.id.clone();
                let is_def =
                    self.ai_agents.default_agent == Some(AgentId::CustomProfile(prof.id.clone()));
                div()
                    .px_4()
                    .py_3()
                    .when(idx > 0, |d| d.border_t_1().border_color(rgb(p.border)))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap_0p5()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        div()
                                            .text_size(px(13.))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(rgb(if prof.enabled { p.text } else { p.muted }))
                                            .child(prof.name.clone()),
                                    )
                                    .when(is_def, |d| {
                                        d.child(pill(
                                            "Default",
                                            None,
                                            p.accent,
                                            with_alpha(p.accent, 0.14),
                                        ))
                                    }),
                            )
                            .child(
                                div()
                                    .font_family(mono.clone())
                                    .text_size(px(11.))
                                    .text_color(rgb(p.muted))
                                    .truncate()
                                    .child(prof.command.clone()),
                            ),
                    )
                    .child(
                        div()
                            .flex_none()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                Button::new(("custom-def", idx))
                                    .label(if is_def { "Default" } else { "Set default" })
                                    .xsmall()
                                    .ghost()
                                    .selected(is_def)
                                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                        let target = AgentId::CustomProfile(id_def.clone());
                                        this.ai_agents.default_agent =
                                            if this.ai_agents.default_agent == Some(target.clone()) {
                                                None
                                            } else {
                                                Some(target)
                                            };
                                        this.emit_ai_agents(cx);
                                    })),
                            )
                            .child(
                                Switch::new(("custom-en", idx))
                                    .small()
                                    .checked(prof.enabled)
                                    .on_click(cx.listener(move |this, checked: &bool, _, cx| {
                                        if let Some(p) = this
                                            .ai_agents
                                            .custom_profiles
                                            .iter_mut()
                                            .find(|p| p.id == id_en)
                                        {
                                            p.enabled = *checked;
                                        }
                                        this.emit_ai_agents(cx);
                                    })),
                            )
                            .child(
                                Button::new(("custom-del", idx))
                                    .icon(IconName::Trash)
                                    .xsmall()
                                    .ghost()
                                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                        this.ai_agents
                                            .custom_profiles
                                            .retain(|p| p.id != id_del);
                                        if this.ai_agents.default_agent
                                            == Some(AgentId::CustomProfile(id_del.clone()))
                                        {
                                            this.ai_agents.default_agent = None;
                                        }
                                        this.emit_ai_agents(cx);
                                    })),
                            ),
                    )
            })
            .collect();

        let add_custom_row = div()
            .px_4()
            .py_3()
            .when(!custom_rows.is_empty(), |d| {
                d.border_t_1().border_color(rgb(p.border))
            })
            .flex()
            .items_center()
            .gap_2()
            .child(div().w(px(150.)).child(Input::new(&self.new_profile_name).xsmall()))
            .child(div().flex_1().min_w_0().child(Input::new(&self.new_profile_cmd).xsmall()))
            .child(
                primary_button("settings-add-custom", "Add", Some(IconName::Plus)).on_click(
                    cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.add_custom_profile(window, cx);
                    }),
                ),
            );

        let custom_section = div()
            .flex()
            .flex_col()
            .child(Self::section_header(
                "Custom Agent Profiles",
                (!self.ai_agents.custom_profiles.is_empty())
                    .then(|| format!("{}", self.ai_agents.custom_profiles.len())),
                Some("Supports {{skill_file}}, {{mcp_config}}, {{session_dir}}, {{database}}, and {{engine}} placeholders."),
                None,
                p,
            ))
            .child(Self::card(p).children(custom_rows).child(add_custom_row));

        div()
            .flex()
            .flex_col()
            .gap_6()
            .child(Self::page_hero(
                "AI Agents",
                "Manage embedded CLI coding agents, isolated provider accounts, and launch defaults.",
                None,
                p,
            ))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .child(Self::section_header(
                        "New agents",
                        None,
                        Some("Defaults applied when opening new agent tabs."),
                        None,
                        p,
                    ))
                    .child(defaults_card),
            )
            .child(installed_section)
            .child(available_section)
            .child(custom_section)
    }

    fn render_agent_detail(&self, agent: BuiltInAgent, p: &Palette, cx: &mut Context<Self>) -> Div {
        let mono = mono_font(cx);
        let is_default = self.ai_agents.default_agent == Some(AgentId::BuiltIn(agent));
        let enabled = self.ai_agents.is_builtin_enabled(agent);
        let detected = self.detected_agents.get(&agent).and_then(Option::as_ref);
        let env_caption = match isolation_env_label(agent) {
            Some(env_name) => format!("Isolated multi-account support via {env_name}"),
            None => "Uses native OS profile (single account)".to_string(),
        };

        let header = div()
            .flex()
            .items_center()
            .justify_between()
            .gap_3()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(agent_icon_tile(agent, 40., 20.))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_0p5()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        div()
                                            .text_base()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(rgb(p.text))
                                            .child(agent.display_name()),
                                    )
                                    .when(is_default, |d| {
                                        d.child(pill(
                                            "Default",
                                            None,
                                            p.accent,
                                            with_alpha(p.accent, 0.14),
                                        ))
                                    })
                                    .child(if detected.is_some() {
                                        pill("Detected", None, p.success, with_alpha(p.success, 0.14))
                                    } else {
                                        pill("Not found", None, p.muted, with_alpha(p.muted, 0.14))
                                    }),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(p.muted))
                                    .child(env_caption),
                            ),
                    ),
            )
            .child(
                ghost_button(
                    "settings-detail-default",
                    if is_default {
                        "Default Agent"
                    } else {
                        "Set as Default"
                    },
                    Some(IconName::Star),
                )
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    let target = AgentId::BuiltIn(agent);
                    this.ai_agents.default_agent =
                        if this.ai_agents.default_agent == Some(target.clone()) {
                            None
                        } else {
                            Some(target)
                        };
                    this.emit_ai_agents(cx);
                })),
            );

        let accounts_section = self.render_provider_accounts_block(agent, true, p, cx);

        let cli_card = Self::card(p)
            .child(Self::card_row(
                "Show in + menu and Command Palette",
                Some("Include this agent in workspace launch pickers.".into()),
                Switch::new("settings-detail-enabled")
                    .small()
                    .checked(enabled)
                    .on_click(cx.listener(move |this, checked: &bool, _, cx| {
                        this.ai_agents
                            .builtin_overrides
                            .entry(agent)
                            .or_default()
                            .enabled = *checked;
                        this.emit_ai_agents(cx);
                    })),
                false,
                p,
            ))
            .when_some(detected.cloned(), |d, path| {
                d.child(Self::card_row(
                    "Detected Binary",
                    None,
                    div()
                        .font_family(mono.clone())
                        .text_xs()
                        .text_color(rgb(p.muted))
                        .child(path.display().to_string()),
                    true,
                    p,
                ))
            })
            .child(
                div()
                    .px_4()
                    .py_3()
                    .border_t_1()
                    .border_color(rgb(p.border))
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(p.muted))
                                    .child("Binary Path Override"),
                            )
                            .child(Input::new(&self.builtin_bin_input).xsmall()),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(p.muted))
                                    .child("Extra CLI Arguments"),
                            )
                            .child(Input::new(&self.builtin_args_input).xsmall()),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_end()
                            .gap_2()
                            .child(
                                ghost_button("settings-detail-reset", "Reset defaults", None)
                                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                        this.reset_builtin_override(agent, window, cx);
                                    })),
                            )
                            .child(
                                primary_button(
                                    "settings-detail-save",
                                    "Save CLI Config",
                                    Some(IconName::Check),
                                )
                                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                    this.save_builtin_override(agent, cx);
                                })),
                            ),
                    ),
            );

        div()
            .flex()
            .flex_col()
            .gap_6()
            .child(header)
            .child(accounts_section)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .child(Self::section_header("CLI & Launch", None, None, None, p))
                    .child(cli_card),
            )
    }

    fn render_provider_accounts_block(
        &self,
        provider: BuiltInAgent,
        show_heading: bool,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let mono = mono_font(cx);
        let user_home = current_user_home();
        let accounts = resolve_provider_accounts(
            provider,
            &self.ai_agents.managed_accounts,
            &self.paths.data_dir,
            user_home.as_deref(),
        );
        let active_id = self.ai_agents.active_account_id(provider);
        let can_add = supports_multi_account(provider);
        let adding_here = self.adding_account_for == Some(provider);

        let rows = accounts.iter().enumerate().map(|(idx, acct)| {
            let is_active = acct.id == active_id;
            let acct_id_switch = acct.id.clone();
            let acct_id_login = acct.id.clone();
            let acct_id_remove = acct.id.clone();

            let snap = self.usage_store.get(provider, &acct.id);
            let meta_line = match (&acct.email, &acct.organization) {
                (Some(e), Some(o)) => Some(format!("{e} · {o}")),
                (Some(e), None) => Some(e.clone()),
                (None, Some(o)) => Some(o.clone()),
                (None, None) => acct
                    .home_dir
                    .as_ref()
                    .map(|d| d.display().to_string()),
            };
            let radio = div()
                .w(px(14.))
                .h(px(14.))
                .rounded_full()
                .border_1()
                .border_color(rgb(if is_active { p.success } else { p.muted }))
                .flex()
                .items_center()
                .justify_center()
                .flex_none()
                .mt(px(3.))
                .when(is_active, |d| {
                    d.child(div().w(px(6.)).h(px(6.)).rounded_full().bg(rgb(p.success)))
                });

            div()
                .px_4()
                .py_3p5()
                .when(idx > 0, |d| d.border_t_1().border_color(rgb(p.border)))
                .when(is_active, |d| d.bg(with_alpha(p.selected, 0.45)))
                .flex()
                .flex_col()
                .gap_2p5()
                .child(
                    div()
                        .flex()
                        .items_start()
                        .justify_between()
                        .gap_3()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .items_start()
                                .gap_2p5()
                                .child(radio)
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .flex()
                                        .flex_col()
                                        .gap_0p5()
                                        .child(
                                            div()
                                                .flex()
                                                .items_center()
                                                .gap_2()
                                                .child(
                                                    div()
                                                        .text_size(px(13.))
                                                        .font_weight(FontWeight::SEMIBOLD)
                                                        .text_color(rgb(p.text))
                                                        .child(acct.label.clone()),
                                                )
                                                .when_some(acct.plan_type.clone(), |d, plan| {
                                                    d.child(pill(
                                                        plan,
                                                        None,
                                                        p.muted,
                                                        with_alpha(p.muted, 0.16),
                                                    ))
                                                })
                                                .when(is_active, |d| {
                                                    d.child(pill(
                                                        "Active",
                                                        None,
                                                        p.success,
                                                        with_alpha(p.success, 0.14),
                                                    ))
                                                }),
                                        )
                                        .when_some(meta_line, |d, meta| {
                                            d.child(
                                                div()
                                                    .font_family(mono.clone())
                                                    .text_size(px(11.))
                                                    .text_color(rgb(p.muted))
                                                    .truncate()
                                                    .child(meta),
                                            )
                                        }),
                                ),
                        )
                        .child(
                            div()
                                .flex_none()
                                .flex()
                                .items_center()
                                .gap_1p5()
                                .when(!is_active, |d| {
                                    d.child(
                                        primary_button(
                                            SharedString::from(format!(
                                                "acct-use-{}-{}",
                                                provider.slug(),
                                                acct.id
                                            )),
                                            "Use",
                                            None,
                                        )
                                        .on_click(cx.listener(
                                            move |_, _: &ClickEvent, _, cx| {
                                                cx.emit(SettingsEvent::SwitchAccount {
                                                    provider,
                                                    account_id: acct_id_switch.clone(),
                                                });
                                            },
                                        )),
                                    )
                                })
                                .child(
                                    ghost_button(
                                        SharedString::from(format!(
                                            "acct-login-{}-{}",
                                            provider.slug(),
                                            acct.id
                                        )),
                                        "Sign in",
                                        Some(IconName::Terminal),
                                    )
                                    .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                                        cx.emit(SettingsEvent::LaunchAccountLogin {
                                            provider,
                                            account_id: acct_id_login.clone(),
                                        });
                                    })),
                                )
                                .when(!acct.is_system, |d| {
                                    d.child(
                                        Button::new(SharedString::from(format!(
                                            "acct-del-{}-{}",
                                            provider.slug(),
                                            acct.id
                                        )))
                                        .icon(IconName::Trash)
                                        .xsmall()
                                        .ghost()
                                        .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                                            cx.emit(SettingsEvent::RemoveAccount {
                                                provider,
                                                account_id: acct_id_remove.clone(),
                                            });
                                        })),
                                    )
                                }),
                        ),
                )
                .when_some(snap, |d, s| {
                    if !s.windows.is_empty() {
                        d.child(
                            div().pl(px(24.)).child(render_windows_two_col(
                                &s.windows,
                                self.ai_usage.display_mode,
                                5.,
                                p,
                            )),
                        )
                    } else {
                        d.child(
                            div()
                                .pl(px(24.))
                                .text_size(px(11.))
                                .text_color(rgb(p.muted))
                                .child(format_snapshot_compact(s, self.ai_usage.display_mode)),
                        )
                    }
                })
        });

        let add_form = adding_here.then(|| {
            div()
                .px_4()
                .py_3()
                .border_t_1()
                .border_color(rgb(p.border))
                .bg(rgb(p.bg))
                .flex()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(Input::new(&self.new_account_label).xsmall()),
                )
                .child(
                    ghost_button("acct-add-cancel", "Cancel", None).on_click(cx.listener(
                        |this, _: &ClickEvent, _, cx| {
                            this.adding_account_for = None;
                            cx.notify();
                        },
                    )),
                )
                .child(
                    primary_button("acct-add-submit", "Create & Sign in", Some(IconName::Plus))
                        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                            this.submit_add_account(provider, window, cx);
                        })),
                )
        });

        let header = if show_heading {
            let cnt = if accounts.len() == 1 {
                "1 profile".to_string()
            } else {
                format!("{} profiles", accounts.len())
            };
            Some(Self::section_header(
                "Accounts & Quota",
                Some(cnt),
                None,
                can_add.then(|| {
                    primary_button(
                        SharedString::from(format!("acct-add-btn-{}", provider.slug())),
                        "+ Add Account",
                        None,
                    )
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        this.begin_add_account(provider, window, cx);
                    }))
                    .into_any_element()
                }),
                p,
            ))
        } else {
            let cnt = if accounts.len() == 1 {
                "1 account".to_string()
            } else {
                format!("{} accounts", accounts.len())
            };
            Some(Self::section_header(
                provider.display_name(),
                Some(cnt),
                isolation_env_label(provider),
                can_add.then(|| {
                    ghost_button(
                        SharedString::from(format!("acct-add-btn-{}", provider.slug())),
                        "+ Add Account",
                        None,
                    )
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        this.begin_add_account(provider, window, cx);
                    }))
                    .into_any_element()
                }),
                p,
            ))
        };

        div()
            .flex()
            .flex_col()
            .children(header)
            .child(Self::card(p).children(rows).children(add_form))
    }

    // ─── Section 2: AI Provider Accounts ──────────────────────────────────────

    fn render_accounts_section(&self, p: &Palette, cx: &mut Context<Self>) -> Div {
        let providers: Vec<BuiltInAgent> = BuiltInAgent::ALL
            .into_iter()
            .filter(|a| {
                supports_multi_account(*a)
                    && (self.detected_agents.get(a).and_then(Option::as_ref).is_some()
                        || self
                            .ai_agents
                            .managed_accounts
                            .iter()
                            .any(|m| m.provider == *a)
                        || matches!(
                            a,
                            BuiltInAgent::ClaudeCode
                                | BuiltInAgent::Antigravity
                                | BuiltInAgent::Codex
                        ))
            })
            .collect();

        div()
            .flex()
            .flex_col()
            .gap_6()
            .child(Self::page_hero(
                "AI Provider Accounts",
                "Run multiple subscriptions side-by-side with isolated profile directories. Your System account is never modified or deleted.",
                None,
                p,
            ))
            .children(
                providers
                    .into_iter()
                    .map(|prov| self.render_provider_accounts_block(prov, false, p, cx)),
            )
    }

    // ─── Section 3: Usage & Limits ────────────────────────────────────────────

    fn render_usage_section(&self, p: &Palette, cx: &mut Context<Self>) -> Div {
        let mode_switch = segmented_switch(
            p,
            [
                (UsageDisplayMode::Used, "usage-mode-used", "Used"),
                (
                    UsageDisplayMode::Remaining,
                    "usage-mode-remaining",
                    "Remaining",
                ),
            ]
            .into_iter()
            .map(|(mode, id, label)| {
                Button::new(id)
                    .label(label)
                    .xsmall()
                    .ghost()
                    .selected(self.ai_usage.display_mode == mode)
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.ai_usage.display_mode = mode;
                        this.emit_usage_prefs(cx);
                    }))
            }),
        );

        let density_switch = segmented_switch(
            p,
            [
                (
                    UsagePopoverDensity::Detailed,
                    "usage-dens-detailed",
                    "Detailed",
                ),
                (
                    UsagePopoverDensity::Compact,
                    "usage-dens-compact",
                    "Compact",
                ),
            ]
            .into_iter()
            .map(|(dens, id, label)| {
                Button::new(id)
                    .label(label)
                    .xsmall()
                    .ghost()
                    .selected(self.ai_usage.popover_density == dens)
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.ai_usage.popover_density = dens;
                        this.emit_usage_prefs(cx);
                    }))
            }),
        );

        let display_card = Self::card(p)
            .child(Self::card_row(
                "Show bottom usage bar",
                Some("Display live quota strip at the bottom of Manta workspace.".into()),
                Switch::new("settings-usage-show-bar")
                    .small()
                    .checked(self.ai_usage.show_bottom_bar)
                    .on_click(cx.listener(|this, checked: &bool, _, cx| {
                        this.ai_usage.show_bottom_bar = *checked;
                        this.emit_usage_prefs(cx);
                    })),
                false,
                p,
            ))
            .child(Self::card_row(
                "Percentage display mode",
                Some("Show percentage used or percentage remaining before window reset.".into()),
                mode_switch,
                true,
                p,
            ))
            .child(Self::card_row(
                "Usage popover density",
                Some("Choose Detailed (inline progress tracks) or Compact view.".into()),
                density_switch,
                true,
                p,
            ));

        let tracked_providers: Vec<BuiltInAgent> = BuiltInAgent::ALL
            .into_iter()
            .filter(|a| {
                self.detected_agents.get(a).and_then(Option::as_ref).is_some()
                    || matches!(
                        a,
                        BuiltInAgent::ClaudeCode
                            | BuiltInAgent::Antigravity
                            | BuiltInAgent::Codex
                    )
            })
            .collect();

        let detected_count = self
            .detected_agents
            .values()
            .filter(|v| v.is_some())
            .count();
        let managed_count = self.ai_agents.managed_accounts.len();

        let kpi_card = |label: &'static str, value: String, sub: &'static str| {
            div()
                .flex_1()
                .min_w_0()
                .p_3p5()
                .rounded(px(10.))
                .border_1()
                .border_color(rgb(p.border))
                .bg(rgb(p.panel))
                .flex()
                .flex_col()
                .gap_1()
                .child(div().text_xs().text_color(rgb(p.muted)).child(label))
                .child(
                    div()
                        .text_size(px(18.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(p.text))
                        .child(value),
                )
                .child(div().text_size(px(11.)).text_color(rgb(p.muted)).child(sub))
        };

        let kpi_strip = div()
            .flex()
            .items_stretch()
            .gap_3()
            .child(kpi_card(
                "Detected CLIs",
                format!("{detected_count} / {}", BuiltInAgent::ALL.len()),
                "Available on PATH",
            ))
            .child(kpi_card(
                "Isolated Profiles",
                format!("{}", managed_count + tracked_providers.len()),
                "System + managed accounts",
            ))
            .child(kpi_card(
                "Meter Mode",
                match self.ai_usage.display_mode {
                    UsageDisplayMode::Used => "Used %".to_string(),
                    UsageDisplayMode::Remaining => "Remaining %".to_string(),
                },
                "Applied to bar & popover",
            ));

        let provider_cards = tracked_providers.into_iter().map(|agent| {
            let acct_id = self.ai_agents.active_account_id(agent).to_string();
            let acct_label = self.ai_agents.active_account_label(agent);
            let snap = self.usage_store.get(agent, &acct_id);
            let reset_cap = snap.and_then(snapshot_reset_caption);

            let meter_grid = match snap {
                Some(s) if !s.windows.is_empty() => {
                    let mut rows: Vec<Div> = Vec::new();
                    for pair in s.windows.chunks(2) {
                        let mut row = div().flex().items_stretch().gap_3();
                        for w in pair {
                            let fill = visual_fill_fraction(w, self.ai_usage.display_mode);
                            let col = meter_color(meter_tone(w), p);
                            let val = format_window_value(w, self.ai_usage.display_mode);
                            let sub_right = w
                                .reset_short
                                .as_ref()
                                .map(|r| format!("Resets in {r}"))
                                .or_else(|| {
                                    w.local_messages.map(|m| format!("{m} messages"))
                                });
                            row = row.child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .p_3()
                                    .rounded(px(8.))
                                    .bg(rgb(p.bg))
                                    .border_1()
                                    .border_color(rgb(p.border))
                                    .flex()
                                    .flex_col()
                                    .gap_2()
                                    .child(
                                        div()
                                            .flex()
                                            .items_baseline()
                                            .justify_between()
                                            .gap_2()
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(rgb(p.muted))
                                                    .child(w.label.clone()),
                                            )
                                            .child(
                                                div()
                                                    .text_size(px(14.))
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(rgb(p.text))
                                                    .child(val),
                                            ),
                                    )
                                    .child(progress_track(fill, col, 6., p))
                                    .when_some(sub_right, |d, txt| {
                                        d.child(
                                            div()
                                                .text_size(px(10.5))
                                                .text_color(rgb(p.muted))
                                                .child(txt),
                                        )
                                    }),
                            );
                        }
                        if pair.len() == 1 {
                            row = row.child(div().flex_1());
                        }
                        rows.push(row);
                    }
                    div().flex().flex_col().gap_2p5().children(rows).into_any_element()
                }
                Some(s) => div()
                    .p_3()
                    .rounded(px(8.))
                    .bg(rgb(p.bg))
                    .text_xs()
                    .text_color(rgb(p.muted))
                    .child(format_snapshot_compact(s, self.ai_usage.display_mode))
                    .into_any_element(),
                None => div()
                    .p_3()
                    .rounded(px(8.))
                    .bg(rgb(p.bg))
                    .text_xs()
                    .text_color(rgb(p.muted))
                    .child("Not fetched yet — click Refresh Now.")
                    .into_any_element(),
            };

            Self::card(p)
                .child(
                    div()
                        .id(("settings-usage-prov", agent as usize))
                        .px_4()
                        .py_3()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_3()
                        .cursor_pointer()
                        .hover(|s| s.bg(rgb(p.hover)))
                        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                            this.navigate(SettingsRoute::agent_detail(agent), window, cx);
                        }))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_3()
                                .child(agent_icon_tile(agent, 32., 16.))
                                .child(
                                    div()
                                        .flex()
                                        .flex_col()
                                        .gap_0p5()
                                        .child(
                                            div()
                                                .flex()
                                                .items_center()
                                                .gap_2()
                                                .child(
                                                    div()
                                                        .text_size(px(13.5))
                                                        .font_weight(FontWeight::SEMIBOLD)
                                                        .text_color(rgb(p.text))
                                                        .child(agent.display_name()),
                                                )
                                                .child(pill(
                                                    acct_label,
                                                    None,
                                                    p.muted,
                                                    with_alpha(p.muted, 0.15),
                                                )),
                                        )
                                        .when_some(reset_cap, |d, r| {
                                            d.child(
                                                div()
                                                    .text_size(px(11.))
                                                    .text_color(rgb(p.muted))
                                                    .child(r),
                                            )
                                        }),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_1()
                                .text_xs()
                                .text_color(rgb(p.muted))
                                .child("Accounts")
                                .child(Icon::new(IconName::ChevronRight).size_3p5()),
                        ),
                )
                .child(
                    div()
                        .px_4()
                        .pb_4()
                        .pt_2()
                        .border_t_1()
                        .border_color(rgb(p.border))
                        .child(meter_grid),
                )
        });

        div()
            .flex()
            .flex_col()
            .gap_6()
            .child(Self::page_hero(
                "Usage & Limits",
                "Track 5-hour and weekly rate limits, model groups, and local CLI activity across accounts.",
                Some(
                    ghost_button(
                        "settings-usage-refresh",
                        if self.usage_store.refreshing {
                            "Refreshing…"
                        } else {
                            "Refresh Now"
                        },
                        Some(IconName::RefreshCw),
                    )
                    .disabled(self.usage_store.refreshing)
                    .on_click(cx.listener(|_, _: &ClickEvent, _, cx| {
                        cx.emit(SettingsEvent::RefreshUsage);
                    }))
                    .into_any_element(),
                ),
                p,
            ))
            .child(kpi_strip)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(Self::section_header(
                        "Live Rate Limits & Activity",
                        None,
                        Some("Click any provider header to compare or switch accounts."),
                        None,
                        p,
                    ))
                    .children(provider_cards),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .child(Self::section_header("Display & Telemetry", None, None, None, p))
                    .child(display_card),
            )
    }

    // ─── Section 4: MCP Server (Unified from McpDialog) ───────────────────────

    fn render_mcp_section(&self, p: &Palette, cx: &mut Context<Self>) -> Div {
        let mono = mono_font(cx);
        let active =
            self.mcp.enabled && self.mcp.bridge_error.is_none() && self.mcp.token.is_some();
        let status_pill = if active {
            pill("Running", None, p.success, with_alpha(p.success, 0.14))
        } else if self.mcp.bridge_error.is_some() {
            pill(
                "Bridge unavailable",
                None,
                p.danger,
                with_alpha(p.danger, 0.14),
            )
        } else {
            pill("Off", None, p.muted, with_alpha(p.muted, 0.14))
        };

        let server_card = Self::card(p)
            .child(Self::card_row(
                "Enable local MCP bridge",
                Some("Expose active database schemas and guarded query tools to external agents over stdio.".into()),
                div()
                    .flex()
                    .items_center()
                    .gap_2p5()
                    .child(status_pill)
                    .child(
                        Switch::new("settings-mcp-enabled")
                            .small()
                            .checked(self.mcp.enabled)
                            .disabled(self.mcp.bridge_error.is_some())
                            .on_click(cx.listener(|_, checked: &bool, _, cx| {
                                cx.emit(SettingsEvent::ToggleMcpEnabled(*checked));
                            })),
                    ),
                false,
                p,
            ))
            .when_some(self.mcp.socket_path.clone(), |d, sock| {
                d.child(Self::card_row(
                    "Bridge Endpoint",
                    None,
                    div()
                        .font_family(mono.clone())
                        .text_xs()
                        .text_color(rgb(p.muted))
                        .truncate()
                        .max_w(px(360.))
                        .child(sock),
                    true,
                    p,
                ))
            });

        let snippet = self.current_mcp_snippet();
        let client_card = Self::card(p).child(
            div()
                .p_4()
                .flex()
                .flex_col()
                .gap_3()
                .child(
                    div().flex().flex_wrap().items_center().gap_1().children(
                        McpClientPreset::ALL.into_iter().map(|preset| {
                            Button::new(("settings-mcp-preset", preset as usize))
                                .label(preset.label())
                                .ghost()
                                .xsmall()
                                .selected(self.mcp_preset == preset)
                                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                    this.mcp_preset = preset;
                                    this.mcp_copied = false;
                                    cx.notify();
                                }))
                        }),
                    ),
                )
                .child(
                    div()
                        .text_size(px(11.))
                        .text_color(rgb(p.muted))
                        .child(self.mcp_preset.hint()),
                )
                .child(
                    div()
                        .p_3()
                        .rounded(px(7.))
                        .border_1()
                        .border_color(rgb(p.border))
                        .bg(rgb(p.bg))
                        .font_family(mono.clone())
                        .text_size(px(11.))
                        .text_color(rgb(if snippet.is_some() { p.text } else { p.muted }))
                        .child(snippet.clone().unwrap_or_else(|| {
                            "Enable MCP Server to generate a token and client config.".to_string()
                        })),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(
                            primary_button(
                                "settings-mcp-copy",
                                if self.mcp_copied { "Copied" } else { "Copy config" },
                                Some(if self.mcp_copied {
                                    IconName::Check
                                } else {
                                    IconName::Copy
                                }),
                            )
                            .disabled(snippet.is_none())
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                if let Some(text) = this.current_mcp_snippet() {
                                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                                    this.mcp_copied = true;
                                    cx.notify();
                                }
                            })),
                        )
                        .child(if self.mcp_confirm_regen {
                            div()
                                .flex()
                                .items_center()
                                .gap_1p5()
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(rgb(p.warning))
                                        .child("Revoke old token?"),
                                )
                                .child(
                                    danger_button("settings-mcp-regen-yes", "Regenerate", None)
                                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                            this.mcp_copied = false;
                                            this.mcp_confirm_regen = false;
                                            cx.emit(SettingsEvent::RegenerateMcpToken);
                                        })),
                                )
                                .child(
                                    ghost_button("settings-mcp-regen-no", "Cancel", None)
                                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                            this.mcp_confirm_regen = false;
                                            cx.notify();
                                        })),
                                )
                                .into_any_element()
                        } else {
                            ghost_button("settings-mcp-regen", "Regenerate token", None)
                                .disabled(self.mcp.token.is_none())
                                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                    this.mcp_confirm_regen = true;
                                    cx.notify();
                                }))
                                .into_any_element()
                        }),
                ),
        );

        let enabled_count = self
            .mcp
            .connections
            .iter()
            .filter(|c| self.is_mcp_conn_enabled(&c.id))
            .count();

        let conns_card = if self.mcp.connections.is_empty() {
            Self::card(p).child(
                div()
                    .px_4()
                    .py_4()
                    .text_xs()
                    .text_color(rgb(p.muted))
                    .child("No saved connections yet."),
            )
        } else {
            Self::card(p).children(self.mcp.connections.iter().enumerate().map(|(idx, conn)| {
                let checked = self.is_mcp_conn_enabled(&conn.id);
                let cid = conn.id.clone();
                div()
                    .id(("settings-mcp-conn", idx))
                    .px_4()
                    .py_2p5()
                    .when(idx > 0, |d| d.border_t_1().border_color(rgb(p.border)))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(engine_badge(conn.engine, px(16.), cx))
                            .child(env_dot(conn.env_tag, cx))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(12.5))
                                    .text_color(rgb(if checked { p.text } else { p.muted }))
                                    .child(conn.name.clone()),
                            )
                            .child(access_pill(conn.access_mode, cx)),
                    )
                    .child(
                        Switch::new(("settings-mcp-conn-sw", idx))
                            .small()
                            .checked(checked)
                            .on_click(cx.listener(move |_, _: &bool, _, cx| {
                                cx.emit(SettingsEvent::ToggleMcpConnection(cid.clone()));
                            })),
                    )
            }))
        };

        div()
            .flex()
            .flex_col()
            .gap_6()
            .child(Self::page_hero(
                "MCP Server",
                "Connect external coding agents and IDEs to Manta over local IPC without sharing database credentials.",
                None,
                p,
            ))
            .when_some(self.mcp.bridge_error.clone(), |d, err| {
                d.child(warning_banner(
                    p.danger,
                    format!("Agent bridge unavailable: {err}"),
                ))
            })
            .when(!self.mcp.cli_present, |d| {
                d.child(warning_banner(
                    p.warning,
                    format!(
                        "`manta` CLI binary was not found at {}. Build or install `manta-cli` beside the app binary.",
                        self.mcp.cli_path.display()
                    ),
                ))
            })
            .when_some(self.mcp.token_error.clone(), |d, err| {
                d.child(warning_banner(
                    p.danger,
                    format!("Cannot read/write MCP token: {err}"),
                ))
            })
            .child(
                div()
                    .flex()
                    .flex_col()
                    .child(Self::section_header("Built-in MCP Server", None, None, None, p))
                    .child(server_card),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .child(Self::section_header(
                        "Client Configuration",
                        Some(format!("{} presets", McpClientPreset::ALL.len())),
                        None,
                        None,
                        p,
                    ))
                    .child(client_card),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .child(Self::section_header(
                        "Allowed Connections",
                        Some(format!("{enabled_count} / {} enabled", self.mcp.connections.len())),
                        Some("Writes always follow each connection's Access Mode and appear in Approvals."),
                        None,
                        p,
                    ))
                    .child(conns_card),
            )
    }

    // ─── Section 5: Appearance & General ──────────────────────────────────────

    fn render_appearance_section(&self, p: &Palette, cx: &mut Context<Self>) -> Div {
        let theme_switch = segmented_switch(
            p,
            [
                (ThemePref::System, "settings-theme-system", "System"),
                (ThemePref::Light, "settings-theme-light", "Light"),
                (ThemePref::Dark, "settings-theme-dark", "Dark"),
            ]
            .into_iter()
            .map(|(pref, id, label)| {
                Button::new(id)
                    .label(label)
                    .xsmall()
                    .ghost()
                    .selected(self.theme == pref)
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.theme = pref;
                        cx.emit(SettingsEvent::SetTheme(pref));
                        cx.notify();
                    }))
            }),
        );

        let density_switch = segmented_switch(
            p,
            [
                (GridDensity::Standard, "settings-density-standard", "Standard"),
                (GridDensity::Compact, "settings-density-compact", "Compact"),
            ]
            .into_iter()
            .map(|(density, id, label)| {
                Button::new(id)
                    .label(label)
                    .xsmall()
                    .ghost()
                    .selected(self.grid_density == density)
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.grid_density = density;
                        cx.emit(SettingsEvent::SetGridDensity(density));
                        cx.notify();
                    }))
            }),
        );

        div()
            .flex()
            .flex_col()
            .gap_6()
            .child(Self::page_hero(
                "Appearance & General",
                "Customize Manta's color theme and grid row density across workspaces.",
                None,
                p,
            ))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .child(Self::section_header("Appearance", None, None, None, p))
                .child(
                    Self::card(p)
                        .child(Self::card_row(
                            "Theme",
                            Some("Color palette for workspace, editors, and agent terminals.".into()),
                            theme_switch,
                            false,
                            p,
                        ))
                        .child(Self::card_row(
                            "Grid Density",
                            Some("Row height in data tables and query result grids.".into()),
                            density_switch,
                            true,
                            p,
                        )),
                ),
        )
    }

    // ─── Section 6: Data Grid & Explorer ──────────────────────────────────────

    fn render_grid_section(&self, p: &Palette, cx: &mut Context<Self>) -> Div {
        let page_size_switch = segmented_switch(
            p,
            PageSize::ALL.into_iter().map(|ps| {
                let id = SharedString::from(format!("settings-pagesize-{}", ps.as_usize()));
                let label = SharedString::from(ps.as_usize().to_string());
                Button::new(id)
                    .label(label)
                    .xsmall()
                    .ghost()
                    .selected(self.default_page_size == ps)
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.default_page_size = ps;
                        cx.emit(SettingsEvent::SetDefaultPageSize(ps));
                        cx.notify();
                    }))
            }),
        );

        let query_limit_switch = segmented_switch(
            p,
            QueryRowLimit::ALL.into_iter().map(|limit| {
                let id = SharedString::from(format!("settings-query-limit-{}", limit.as_usize()));
                Button::new(id)
                    .label(limit.label())
                    .ghost()
                    .xsmall()
                    .selected(self.query_row_limit == limit)
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.query_row_limit = limit;
                        cx.emit(SettingsEvent::SetQueryRowLimit(limit));
                        cx.notify();
                    }))
            }),
        );

        let pin_switch = Switch::new("settings-pin-connections")
            .small()
            .checked(self.explorer_pin_connections)
            .on_click(cx.listener(|this, checked: &bool, _, cx| {
                this.explorer_pin_connections = *checked;
                cx.emit(SettingsEvent::SetExplorerPinConnections(*checked));
                cx.notify();
            }));

        div()
            .flex()
            .flex_col()
            .gap_6()
            .child(Self::page_hero(
                "Data Grid & Explorer",
                "Control pagination, SQL query row caps, and sidebar connection layout.",
                None,
                p,
            ))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .child(Self::section_header("Data Grid & Explorer", None, None, None, p))
                .child(
                    Self::card(p)
                        .child(Self::card_row(
                            "Default Page Size",
                            Some("Rows fetched per page when opening a table.".into()),
                            page_size_switch,
                            false,
                            p,
                        ))
                        .child(Self::card_row(
                            "Query Result Row Limit",
                            Some("Maximum rows fetched per SQL query run (up to 500K).".into()),
                            query_limit_switch,
                            true,
                            p,
                        ))
                        .child(Self::card_row(
                            "Pin Connections in Explorer",
                            Some("Keep saved connections strip pinned above the object tree.".into()),
                            pin_switch,
                            true,
                            p,
                        )),
                ),
        )
    }

    // ─── Section 7: Query History ─────────────────────────────────────────────

    fn render_history_section(&self, p: &Palette, cx: &mut Context<Self>) -> Div {
        let paused_switch = Switch::new("settings-history-paused")
            .small()
            .checked(self.history_paused)
            .on_click(cx.listener(|this, checked: &bool, _, cx| {
                this.history_paused = *checked;
                cx.emit(SettingsEvent::SetHistoryPaused(*checked));
                cx.notify();
            }));

        let retention_switch = segmented_switch(
            p,
            HistoryRetentionDays::ALL.into_iter().map(|days| {
                let id = SharedString::from(format!("settings-retention-{}", days.days()));
                let label = SharedString::from(format!("{} days", days.days()));
                Button::new(id)
                    .label(label)
                    .xsmall()
                    .ghost()
                    .selected(self.history_retention_days == days)
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.history_retention_days = days;
                        cx.emit(SettingsEvent::SetHistoryRetentionDays(days));
                        cx.notify();
                    }))
            }),
        );

        div()
            .flex()
            .flex_col()
            .gap_6()
            .child(Self::page_hero(
                "Query History",
                "Manage local SQL execution recording and automatic retention pruning.",
                None,
                p,
            ))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .child(Self::section_header("Query History", None, None, None, p))
                .child(
                    Self::card(p)
                        .child(Self::card_row(
                            "Pause Query History",
                            Some("Stop recording executed queries into local history.".into()),
                            paused_switch,
                            false,
                            p,
                        ))
                        .child(Self::card_row(
                            "History Retention",
                            Some("Retention window before older query runs are pruned.".into()),
                            retention_switch,
                            true,
                            p,
                        )),
                ),
        )
    }

    // ─── Section 8: Storage & Layouts ─────────────────────────────────────────

    fn render_storage_section(&self, p: &Palette, cx: &mut Context<Self>) -> Div {
        let mono = mono_font(cx);

        let reset_control = if self.confirm_reset_layouts {
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    ghost_button("settings-reset-cancel", "Cancel", None).on_click(cx.listener(
                        |this, _: &ClickEvent, _, cx| {
                            this.confirm_reset_layouts = false;
                            cx.notify();
                        },
                    )),
                )
                .child(
                    danger_button(
                        "settings-reset-confirm",
                        "Confirm Reset",
                        Some(IconName::Trash),
                    )
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.confirm_reset_layouts = false;
                        this.layouts_reset_done = true;
                        cx.emit(SettingsEvent::ResetAllColumnLayouts);
                        cx.notify();
                    })),
                )
                .into_any_element()
        } else {
            div()
                .flex()
                .items_center()
                .gap_2()
                .when(self.layouts_reset_done, |d| {
                    d.child(
                        div()
                            .text_xs()
                            .text_color(rgb(p.success))
                            .child("Reset complete"),
                    )
                })
                .child(
                    danger_button(
                        "settings-reset-layouts",
                        "Reset Layouts",
                        Some(IconName::RotateCcw),
                    )
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.confirm_reset_layouts = true;
                        this.layouts_reset_done = false;
                        cx.notify();
                    })),
                )
                .into_any_element()
        };

        let ui_prefs_str = self
            .paths
            .ui_prefs
            .as_ref()
            .map_or_else(|| "Not persisted".to_string(), |p| p.display().to_string());
        let table_prefs_str = self
            .paths
            .table_prefs
            .as_ref()
            .map_or_else(|| "Not persisted".to_string(), |p| p.display().to_string());
        let history_db_str = self.paths.history_db.display().to_string();
        let sessions_str = self.paths.data_dir.join("sessions").display().to_string();
        let accounts_str = self.paths.data_dir.join("accounts").display().to_string();

        let path_rows = [
            ("UI Preferences", ui_prefs_str),
            ("Table Preferences", table_prefs_str),
            ("Query History DB", history_db_str),
            ("Agent Session Bundles", sessions_str),
            ("Isolated AI Accounts", accounts_str),
        ];

        div()
            .flex()
            .flex_col()
            .gap_6()
            .child(Self::page_hero(
                "Storage & Layouts",
                "Inspect local configuration, data, session, and isolated account directories.",
                None,
                p,
            ))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .child(Self::section_header("Table Layouts", None, None, None, p))
                    .child(Self::card(p).child(Self::card_row(
                        "Reset All Table Column Layouts",
                        Some("Clears saved column widths, order, visibility, and pins. Filters and highlights are preserved.".into()),
                        reset_control,
                        false,
                        p,
                    ))),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .child(Self::section_header("Storage Paths", None, None, None, p))
                    .child(Self::card(p).children(path_rows.into_iter().enumerate().map(
                        |(idx, (label, path))| {
                            let path_for_copy = path.clone();
                            let copied = self.copied_path_label == Some(label);
                            div()
                                .px_4()
                                .py_3()
                                .when(idx > 0, |d| d.border_t_1().border_color(rgb(p.border)))
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap_3()
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .flex()
                                        .flex_col()
                                        .gap_0p5()
                                        .child(
                                            div()
                                                .text_size(px(12.5))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(rgb(p.text))
                                                .child(label),
                                        )
                                        .child(
                                            div()
                                                .font_family(mono.clone())
                                                .text_size(px(11.))
                                                .text_color(rgb(p.muted))
                                                .truncate()
                                                .child(path),
                                        ),
                                )
                                .child(
                                    ghost_button(
                                        SharedString::from(format!("settings-copy-path-{idx}")),
                                        if copied { "Copied" } else { "Copy" },
                                        Some(if copied {
                                            IconName::Check
                                        } else {
                                            IconName::Copy
                                        }),
                                    )
                                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                        cx.write_to_clipboard(ClipboardItem::new_string(
                                            path_for_copy.clone(),
                                        ));
                                        this.copied_path_label = Some(label);
                                        cx.notify();
                                    })),
                                )
                        },
                    ))),
            )
    }
}

fn warning_banner(color: u32, text: String) -> Div {
    div()
        .px_3()
        .py_2()
        .rounded(px(8.))
        .border_1()
        .border_color(with_alpha(color, 0.35))
        .bg(with_alpha(color, 0.1))
        .text_xs()
        .text_color(rgb(color))
        .child(text)
}

impl Render for SettingsPage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette(cx);

        let body_content = if !self.search_query.trim().is_empty() {
            self.render_search_results(p, cx)
        } else {
            match self.route.section {
                SettingsSection::Agents => match self.route.agent_detail {
                    Some(agent) => self.render_agent_detail(agent, p, cx),
                    None => self.render_agents_master(p, cx),
                },
                SettingsSection::Accounts => self.render_accounts_section(p, cx),
                SettingsSection::Usage => self.render_usage_section(p, cx),
                SettingsSection::McpServer => self.render_mcp_section(p, cx),
                SettingsSection::Appearance => self.render_appearance_section(p, cx),
                SettingsSection::DataGrid => self.render_grid_section(p, cx),
                SettingsSection::QueryHistory => self.render_history_section(p, cx),
                SettingsSection::Storage => self.render_storage_section(p, cx),
            }
        };

        div()
            .id("settings-full-page")
            .track_focus(&self.focus)
            .focus_trap("settings-page-trap", &self.focus)
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                let is_find = ev.keystroke.key == "f"
                    && (ev.keystroke.modifiers.control || ev.keystroke.modifiers.platform);
                if is_find {
                    this.search_input.focus_handle(cx).focus(window, cx);
                    cx.stop_propagation();
                }
            }))
            .absolute()
            .top(px(TITLE_BAR_HEIGHT))
            .left_0()
            .right_0()
            .bottom_0()
            .bg(rgb(p.bg))
            .flex()
            .overflow_hidden()
            .child(self.render_sidebar(p, cx))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .flex()
                    .flex_col()
                    .child(self.render_topbar(p, cx))
                    .child(
                        div()
                            .id("settings-page-scroll")
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scroll()
                            .px_8()
                            .py_6()
                            .child(
                                div()
                                    .w_full()
                                    .max_w(px(CONTENT_MAX_WIDTH))
                                    .mx_auto()
                                    .pb_8()
                                    .child(body_content),
                            ),
                    ),
            )
    }
}
