//! Settings modal dialog: Appearance & Grid preferences, Query History & Storage controls,
//! and inline 2-click Reset All Table Column Layouts.

use std::collections::HashMap;
use std::path::PathBuf;

use gpui_kit::assets::IconName;
use gpui_kit::base::FocusTrapElement as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::switch::Switch;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Icon, Selectable as _, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use manta_app::ui::chrome::{ModalKind, modal_shell, modal_spec, segmented_switch};
use manta_app::ui::components::{
    danger_button, ghost_button, pill, primary_button, section_label,
};
use manta_app::ui::prefs::{
    AiAgentPrefs, HistoryRetentionDays, PageSize, QueryRowLimit, ThemePref, UiPrefs,
};
use manta_app::ui::theme_runtime::{mono_font, palette, with_alpha};
use manta_app::ui::tokens::{GridDensity, Palette};
use manta_core::agent::{AgentId, BuiltInAgent, CustomAgentProfile};

const LEFT_NAV_WIDTH: f32 = 190.;
const BODY_HEIGHT: f32 = 460.;

#[derive(Debug, Clone)]
pub struct SettingsPaths {
    pub ui_prefs: Option<PathBuf>,
    pub table_prefs: Option<PathBuf>,
    pub history_db: PathBuf,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SettingsTab {
    #[default]
    AppearanceAndGrid,
    HistoryAndStorage,
    AiAgents,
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
    Closed,
}

impl EventEmitter<SettingsEvent> for SettingsDialog {}

pub struct SettingsDialog {
    tab: SettingsTab,
    theme: ThemePref,
    grid_density: GridDensity,
    default_page_size: PageSize,
    query_row_limit: QueryRowLimit,
    explorer_pin_connections: bool,
    history_paused: bool,
    history_retention_days: HistoryRetentionDays,
    ai_agents: AiAgentPrefs,
    detected_agents: HashMap<BuiltInAgent, Option<PathBuf>>,
    editing_builtin: Option<BuiltInAgent>,
    builtin_bin_input: Entity<InputState>,
    builtin_args_input: Entity<InputState>,
    new_profile_name: Entity<InputState>,
    new_profile_cmd: Entity<InputState>,
    paths: SettingsPaths,
    confirm_reset_layouts: bool,
    layouts_reset_done: bool,
    nav_focus: [FocusHandle; 3],
    focus: FocusHandle,
}

impl SettingsDialog {
    pub fn new(
        prefs: &UiPrefs,
        paths: SettingsPaths,
        initial_tab: SettingsTab,
        detected_agents: HashMap<BuiltInAgent, Option<PathBuf>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            tab: initial_tab,
            theme: prefs.theme,
            grid_density: prefs.grid_density,
            default_page_size: prefs.default_page_size,
            query_row_limit: prefs.query_row_limit,
            explorer_pin_connections: prefs.explorer_pin_connections,
            history_paused: prefs.history_paused,
            history_retention_days: prefs.history_retention_days,
            ai_agents: prefs.ai_agents.clone(),
            detected_agents,
            editing_builtin: None,
            builtin_bin_input: cx.new(|cx| {
                InputState::new(window, cx).placeholder("Optional custom binary path…")
            }),
            builtin_args_input: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("Extra CLI args (supports {{skill_file}}, {{mcp_config}})")
            }),
            new_profile_name: cx.new(|cx| InputState::new(window, cx).placeholder("Profile name")),
            new_profile_cmd: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(r#"Command (e.g. amp --context "{{skill_file}}")"#)
            }),
            paths,
            confirm_reset_layouts: false,
            layouts_reset_done: false,
            nav_focus: [cx.focus_handle(), cx.focus_handle(), cx.focus_handle()],
            focus: cx.focus_handle(),
        }
    }

    pub fn sync_detected_agents(
        &mut self,
        detected: HashMap<BuiltInAgent, Option<PathBuf>>,
        cx: &mut Context<Self>,
    ) {
        self.detected_agents = detected;
        cx.notify();
    }

    fn emit_ai_agents(&mut self, cx: &mut Context<Self>) {
        cx.emit(SettingsEvent::UpdateAiAgents(self.ai_agents.clone()));
        cx.notify();
    }

    fn begin_edit_builtin(
        &mut self,
        agent: BuiltInAgent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.editing_builtin == Some(agent) {
            self.editing_builtin = None;
            cx.notify();
            return;
        }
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
        self.editing_builtin = Some(agent);
        cx.notify();
    }

    fn save_builtin_override(&mut self, agent: BuiltInAgent, cx: &mut Context<Self>) {
        let bin_raw = self.builtin_bin_input.read(cx).value().trim().to_string();
        let args_raw = self.builtin_args_input.read(cx).value().trim().to_string();
        let entry = self.ai_agents.builtin_overrides.entry(agent).or_default();
        entry.binary_path = (!bin_raw.is_empty()).then(|| PathBuf::from(bin_raw));
        entry.extra_args = args_raw;
        self.editing_builtin = None;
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

    pub fn focus_initial(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus.focus(window, cx);
    }

    fn close(&mut self, cx: &mut Context<Self>) {
        cx.emit(SettingsEvent::Closed);
    }

    fn select_tab(&mut self, tab: SettingsTab, cx: &mut Context<Self>) {
        if self.tab != tab {
            self.tab = tab;
            self.confirm_reset_layouts = false;
            cx.notify();
        }
    }

    fn nav_item(
        &self,
        id: &'static str,
        tab: SettingsTab,
        icon: IconName,
        label: &'static str,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let active = self.tab == tab;
        let nav_idx = match tab {
            SettingsTab::AppearanceAndGrid => 0,
            SettingsTab::HistoryAndStorage => 1,
            SettingsTab::AiAgents => 2,
        };
        div()
            .id(id)
            .track_focus(&self.nav_focus[nav_idx])
            .h(px(32.))
            .px_2p5()
            .rounded(px(6.))
            .flex()
            .items_center()
            .gap_2()
            .text_sm()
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
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                this.select_tab(tab, cx);
            }))
            .on_key_down(cx.listener(move |this, ev: &KeyDownEvent, _, cx| {
                if ev.keystroke.key == "enter" || ev.keystroke.key == "space" {
                    this.select_tab(tab, cx);
                    cx.stop_propagation();
                }
            }))
            .child(Icon::new(icon).size_4().flex_none())
            .child(div().flex_1().min_w_0().truncate().child(label))
    }

    fn setting_row(
        title: &'static str,
        description: &'static str,
        control: impl IntoElement,
        p: &Palette,
    ) -> Div {
        div()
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
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(p.text))
                            .child(title),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(p.muted))
                            .child(description),
                    ),
            )
            .child(div().flex_none().child(control))
    }

    fn path_row(label: &'static str, path: &str, mono: &SharedString, p: &Palette) -> Div {
        let full_path = path.to_string();
        div()
            .flex()
            .items_center()
            .justify_between()
            .gap_3()
            .child(
                div()
                    .flex_none()
                    .text_xs()
                    .text_color(rgb(p.text))
                    .child(label),
            )
            .child(
                div()
                    .id(SharedString::from(format!("settings-path-{label}")))
                    .flex_1()
                    .min_w_0()
                    .text_right()
                    .truncate()
                    .font_family(mono.clone())
                    .text_xs()
                    .text_color(rgb(p.muted))
                    .tooltip(move |window, cx| Tooltip::new(full_path.clone()).build(window, cx))
                    .child(path.to_string()),
            )
    }

    fn render_appearance_tab(&self, p: &Palette, cx: &mut Context<Self>) -> Div {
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
            .gap_4()
            .child(section_label("Appearance", None, cx))
            .child(Self::setting_row(
                "Theme",
                "Color palette for workspace, editors, and terminals",
                theme_switch,
                p,
            ))
            .child(Self::setting_row(
                "Grid Density",
                "Row height in data tables and query result grids",
                density_switch,
                p,
            ))
            .child(div().h(px(1.)).bg(rgb(p.border)))
            .child(section_label("Data Grid & Explorer", None, cx))
            .child(Self::setting_row(
                "Default Page Size",
                "Rows fetched per page when opening a table",
                page_size_switch,
                p,
            ))
            .child(Self::setting_row(
                "Query Result Row Limit",
                "Maximum rows fetched per SQL query run (up to 500K)",
                query_limit_switch,
                p,
            ))
            .child(Self::setting_row(
                "Pin Connections in Explorer",
                "Keep saved connections strip pinned above the object tree",
                pin_switch,
                p,
            ))
    }

    fn render_history_tab(&self, p: &Palette, cx: &mut Context<Self>) -> Div {
        let mono = mono_font(cx);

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

        let reset_section = div()
            .p_3()
            .rounded(px(8.))
            .border_1()
            .border_color(rgb(p.border))
            .bg(rgb(p.panel))
            .flex()
            .flex_col()
            .gap_2p5()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_0p5()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(p.text))
                            .child("Reset All Table Column Layouts"),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(p.muted))
                            .child(
                                "Clears saved column widths, order, visibility, and pins across all tables. Saved filters and highlight rules are preserved.",
                            ),
                    ),
            )
            .child(if self.confirm_reset_layouts {
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(p.danger))
                            .child("Reset layouts for every table?"),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                ghost_button("settings-reset-layouts-cancel", "Cancel", None)
                                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                        this.confirm_reset_layouts = false;
                                        cx.notify();
                                    })),
                            )
                            .child(
                                danger_button(
                                    "settings-reset-layouts-confirm",
                                    "Confirm Reset",
                                    Some(IconName::Trash),
                                )
                                .on_click(cx.listener(
                                    |this, _: &ClickEvent, _, cx| {
                                        this.confirm_reset_layouts = false;
                                        this.layouts_reset_done = true;
                                        cx.emit(SettingsEvent::ResetAllColumnLayouts);
                                        cx.notify();
                                    },
                                )),
                            ),
                    )
            } else {
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(
                        danger_button(
                            "settings-reset-layouts",
                            "Reset All Table Column Layouts",
                            Some(IconName::RotateCcw),
                        )
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.confirm_reset_layouts = true;
                            this.layouts_reset_done = false;
                            cx.notify();
                        })),
                    )
                    .when(self.layouts_reset_done, |d| {
                        d.child(
                            div()
                                .text_xs()
                                .text_color(rgb(p.success))
                                .child("Column layouts reset."),
                        )
                    })
            });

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

        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(section_label("Query History", None, cx))
            .child(Self::setting_row(
                "Pause Query History",
                "Stop recording executed queries into local history",
                paused_switch,
                p,
            ))
            .child(Self::setting_row(
                "History Retention",
                "Retention window before older query runs are pruned",
                retention_switch,
                p,
            ))
            .child(div().h(px(1.)).bg(rgb(p.border)))
            .child(section_label("Table Layouts", None, cx))
            .child(reset_section)
            .child(div().h(px(1.)).bg(rgb(p.border)))
            .child(section_label("Storage Paths", None, cx))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1p5()
                    .child(Self::path_row("UI Preferences", &ui_prefs_str, &mono, p))
                    .child(Self::path_row(
                        "Table Preferences",
                        &table_prefs_str,
                        &mono,
                        p,
                    ))
                    .child(Self::path_row(
                        "Query History DB",
                        &history_db_str,
                        &mono,
                        p,
                    )),
            )
    }

    fn render_ai_agents_tab(&self, p: &Palette, cx: &mut Context<Self>) -> Div {
        let mono = mono_font(cx);
        let default_label = match &self.ai_agents.default_agent {
            Some(AgentId::BuiltIn(b)) => b.display_name().to_string(),
            Some(AgentId::CustomProfile(id)) => self
                .ai_agents
                .custom_profile(id)
                .map(|pr| pr.name.clone())
                .unwrap_or_else(|| "None".into()),
            _ => "Auto (first installed)".into(),
        };

        let header_card = div()
            .p_3()
            .rounded(px(8.))
            .border_1()
            .border_color(rgb(p.border))
            .bg(rgb(p.panel))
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
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(p.text))
                            .child(format!("Default Agent: {default_label}")),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(p.muted))
                            .child("Enabled & detected agents appear in the tab + menu and Command Palette."),
                    ),
            )
            .child(
                ghost_button("settings-ai-rescan", "Rescan PATH", Some(IconName::RefreshCw))
                    .on_click(cx.listener(|_, _: &ClickEvent, _, cx| {
                        cx.emit(SettingsEvent::RescanAiAgents);
                    })),
            );

        let builtin_rows: Vec<Div> = BuiltInAgent::ALL
            .into_iter()
            .enumerate()
            .map(|(idx, agent)| {
                let enabled = self.ai_agents.is_builtin_enabled(agent);
                let is_default =
                    self.ai_agents.default_agent == Some(AgentId::BuiltIn(agent));
                let detected_path = self.detected_agents.get(&agent).and_then(Option::as_ref);
                let editing = self.editing_builtin == Some(agent);
                let badge = if let Some(path) = detected_path {
                    let full = path.display().to_string();
                    div()
                        .id(("ai-det", idx))
                        .tooltip(move |w, cx| Tooltip::new(full.clone()).build(w, cx))
                        .child(pill("Detected", None, p.success, with_alpha(p.success, 0.14)))
                        .into_any_element()
                } else {
                    pill("Not found", None, p.muted, with_alpha(p.muted, 0.14)).into_any_element()
                };

                div()
                    .px_3()
                    .py_2()
                    .when(idx > 0, |d| d.border_t_1().border_color(rgb(p.border)))
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        div()
                                            .text_sm()
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(rgb(if enabled { p.text } else { p.muted }))
                                            .child(agent.display_name()),
                                    )
                                    .child(
                                        div()
                                            .font_family(mono.clone())
                                            .text_xs()
                                            .text_color(rgb(p.muted))
                                            .child(agent.default_binary()),
                                    )
                                    .child(badge),
                            )
                            .child(
                                Button::new(("ai-def", idx))
                                    .label(if is_default { "Default" } else { "Set default" })
                                    .xsmall()
                                    .ghost()
                                    .selected(is_default)
                                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                        let target = AgentId::BuiltIn(agent);
                                        if this.ai_agents.default_agent.as_ref() == Some(&target) {
                                            this.ai_agents.default_agent = None;
                                        } else {
                                            this.ai_agents.default_agent = Some(target);
                                        }
                                        this.emit_ai_agents(cx);
                                    })),
                            )
                            .child(
                                Button::new(("ai-cfg", idx))
                                    .label(if editing { "Close" } else { "Configure" })
                                    .xsmall()
                                    .ghost()
                                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                        this.begin_edit_builtin(agent, window, cx);
                                    })),
                            )
                            .child(
                                Switch::new(("ai-en", idx))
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
                    .when(editing, |d| {
                        d.child(
                            div()
                                .pt_1()
                                .flex()
                                .flex_col()
                                .gap_1p5()
                                .child(Input::new(&self.builtin_bin_input).small())
                                .child(Input::new(&self.builtin_args_input).small())
                                .child(
                                    div().flex().justify_end().child(
                                        primary_button("ai-save-ov", "Save override", None)
                                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                                this.save_builtin_override(agent, cx);
                                            })),
                                    ),
                                ),
                        )
                    })
            })
            .collect();

        let custom_rows: Vec<Div> = self
            .ai_agents
            .custom_profiles
            .iter()
            .enumerate()
            .map(|(idx, profile)| {
                let pid = profile.id.clone();
                let pid_del = profile.id.clone();
                let pid_def = profile.id.clone();
                let is_default = self.ai_agents.default_agent
                    == Some(AgentId::CustomProfile(profile.id.clone()));
                div()
                    .px_3()
                    .py_2()
                    .when(idx > 0, |d| d.border_t_1().border_color(rgb(p.border)))
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap_0p5()
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(p.text))
                                    .truncate()
                                    .child(profile.name.clone()),
                            )
                            .child(
                                div()
                                    .font_family(mono.clone())
                                    .text_xs()
                                    .text_color(rgb(p.muted))
                                    .truncate()
                                    .child(profile.command.clone()),
                            ),
                    )
                    .child(
                        Button::new(("ai-cdef", idx))
                            .label(if is_default { "Default" } else { "Set default" })
                            .xsmall()
                            .ghost()
                            .selected(is_default)
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                let target = AgentId::CustomProfile(pid_def.clone());
                                if this.ai_agents.default_agent.as_ref() == Some(&target) {
                                    this.ai_agents.default_agent = None;
                                } else {
                                    this.ai_agents.default_agent = Some(target);
                                }
                                this.emit_ai_agents(cx);
                            })),
                    )
                    .child(
                        Switch::new(("ai-cen", idx))
                            .checked(profile.enabled)
                            .on_click(cx.listener(move |this, checked: &bool, _, cx| {
                                if let Some(pr) = this
                                    .ai_agents
                                    .custom_profiles
                                    .iter_mut()
                                    .find(|pr| pr.id == pid)
                                {
                                    pr.enabled = *checked;
                                    this.emit_ai_agents(cx);
                                }
                            })),
                    )
                    .child(
                        Button::new(("ai-cdel", idx))
                            .icon(IconName::Trash)
                            .xsmall()
                            .ghost()
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.ai_agents.custom_profiles.retain(|pr| pr.id != pid_del);
                                if this.ai_agents.default_agent
                                    == Some(AgentId::CustomProfile(pid_del.clone()))
                                {
                                    this.ai_agents.default_agent = None;
                                }
                                this.emit_ai_agents(cx);
                            })),
                    )
            })
            .collect();

        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(header_card)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(section_label("Built-in CLI Agents", None, cx))
                    .child(
                        div()
                            .rounded(px(8.))
                            .border_1()
                            .border_color(rgb(p.border))
                            .bg(rgb(p.panel))
                            .flex()
                            .flex_col()
                            .children(builtin_rows),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(section_label("Custom Agent Profiles", None, cx))
                    .when(!custom_rows.is_empty(), |d| {
                        d.child(
                            div()
                                .rounded(px(8.))
                                .border_1()
                                .border_color(rgb(p.border))
                                .bg(rgb(p.panel))
                                .flex()
                                .flex_col()
                                .children(custom_rows),
                        )
                    })
                    .child(
                        div()
                            .p_3()
                            .rounded(px(8.))
                            .border_1()
                            .border_color(rgb(p.border))
                            .bg(rgb(p.panel))
                            .flex()
                            .flex_col()
                            .gap_2()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(div().w(px(140.)).child(Input::new(&self.new_profile_name).small()))
                                    .child(div().flex_1().child(Input::new(&self.new_profile_cmd).small()))
                                    .child(
                                        primary_button("ai-add-custom", "Add", Some(IconName::Plus))
                                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                                this.add_custom_profile(window, cx);
                                            })),
                                    ),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(p.muted))
                                    .child("Placeholders: {{skill_file}}, {{mcp_config}}, {{session_dir}}, {{database}}, {{engine}}"),
                            ),
                    ),
            )
    }
}

impl Render for SettingsDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette(cx);
        let (size, policy, allow_esc) = modal_spec(ModalKind::Settings, false, false);

        let nav = div()
            .w(px(LEFT_NAV_WIDTH))
            .flex_none()
            .border_r_1()
            .border_color(rgb(p.border))
            .p_2()
            .flex()
            .flex_col()
            .gap_1()
            .child(self.nav_item(
                "settings-nav-appearance",
                SettingsTab::AppearanceAndGrid,
                IconName::Palette,
                "Appearance & Grid",
                p,
                cx,
            ))
            .child(self.nav_item(
                "settings-nav-history",
                SettingsTab::HistoryAndStorage,
                IconName::Database,
                "History & Storage",
                p,
                cx,
            ))
            .child(self.nav_item(
                "settings-nav-ai-agents",
                SettingsTab::AiAgents,
                IconName::Bot,
                "AI Agents",
                p,
                cx,
            ));

        let content = div()
            .id("settings-content")
            .flex_1()
            .min_w_0()
            .min_h_0()
            .overflow_y_scroll()
            .p_5()
            .child(match self.tab {
                SettingsTab::AppearanceAndGrid => self.render_appearance_tab(p, cx),
                SettingsTab::HistoryAndStorage => self.render_history_tab(p, cx),
                SettingsTab::AiAgents => self.render_ai_agents_tab(p, cx),
            });

        let body = div()
            .h(px(BODY_HEIGHT))
            .flex_shrink_1()
            .flex()
            .min_h_0()
            .child(nav)
            .child(content);

        let footer_left = div()
            .text_size(px(11.))
            .text_color(rgb(p.muted))
            .truncate()
            .child("Changes apply immediately and are saved automatically")
            .into_any_element();

        let footer_right = ghost_button("settings-done", "Done", None)
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.close(cx)));

        let weak = cx.entity().downgrade();
        modal_shell(
            "settings-dialog",
            size,
            window.viewport_size(),
            policy,
            allow_esc,
            move |_, cx| {
                if allow_esc {
                    weak.update(cx, |this, cx| this.close(cx)).ok();
                }
            },
            "Settings",
            None,
            body,
            Some(footer_left),
            footer_right,
            cx,
        )
        .track_focus(&self.focus)
        .focus_trap("settings-dialog", &self.focus)
    }
}
