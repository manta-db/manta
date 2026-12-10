//! Settings dialog (herdr-style), centered over a dimmed, click-to-close backdrop:
//! - Dialog `min(880, window − 80)` × `min(640, window − 80)`.
//! - 190px left nav: `Settings` title with a close button (and the `{n} needs approval` chip
//!   under it while approvals wait), live `Search settings` (`Ctrl+F`), and 3 navigation groups
//!   (`AI CAPABILITIES`, `WORKSPACE`, `DATA & STORAGE`).
//! - Scrolling content: section titles above rounded grouped cards; each row is title + muted
//!   description on the left, the control on the right, hairlines between rows. A breadcrumb
//!   bar (`Settings / Agents / Claude`) shows only for sub-pages and search results.
//! - Unifies AI Agents (Master → Detail), AI Provider Accounts, Usage & Limits, Built-in MCP
//!   Server, Appearance, Data Grid, Query History, and Storage & Layouts.

use manta_app::ui::chrome::CornerExt as _;
use manta_app::ui::components::{InputSize, MantaInputExt as _, tooltip_sized};
use std::collections::HashMap;
use std::path::PathBuf;

use gpui_kit::assets::IconName;
use gpui_kit::base::FocusTrapElement as _;
use gpui_kit::base::actions::Cancel;
use manta_app::ui::button::{ButtonSize, MantaButton};
use gpui_kit::component::color_picker::{ColorPicker, ColorPickerEvent, ColorPickerState};
use gpui_kit::component::input::{Escape, Input, InputEvent, InputState};
use manta_app::ui::switch::MantaSwitch;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Icon, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use manta_app::mcp::{McpClientPreset, client_snippet};
use manta_app::settings_state::{
    SettingsGroup, SettingsRoute, SettingsSection, ThemeEditorDraftState, escape_settings_route,
    format_hex_rgb, navigate_settings_route, parse_hex_rgb, search_settings, step_mono_font_size,
};
use manta_app::ui::brand::agent_icon;
use manta_app::ui::chrome::{BACKDROP_RGBA, TypeStyleExt as _, segmented_switch, ui_rem};
use manta_app::ui::components::{
    access_pill, danger_button, engine_badge, env_dot, ghost_button, icon_button, outline_button,
    pill, primary_button,
};
use manta_app::ui::prefs::{
    AiAgentPrefs, AiUsagePrefs, HistoryRetentionDays, PageSize, QueryRowLimit, ThemePref, UiPrefs,
    UsageDisplayMode, UsagePopoverDensity,
};
use manta_app::ui::shortcuts::CloseOverlay;
use manta_app::ui::theme_catalog::{
    CoreColorField, ThemeDefinition, ThemeKind, derive_palette,
};
use manta_app::ui::theme_runtime::{
    active_theme_def, all_themes, apply_preview_theme, clear_preview_theme, current_ui_prefs,
    delete_custom_theme_and_fallback, hsla_from_rgb, mono_font, mono_font_size, palette,
    save_custom_theme_and_activate, themes_dir, ui_scale, with_alpha,
};
use manta_app::ui::theme_store::{export_theme_json, slugify_theme_id};
use manta_app::ui::theme_vscode::import_theme_json;
use manta_app::ui::tokens::{
    DEFAULT_MONO_FONT_SIZE, GridDensity, MAX_MONO_FONT_SIZE, MIN_MONO_FONT_SIZE, Palette,
    TypeRole, UiScale, canvas_color, contrast, control_fill, dialog_border, dialog_fill,
    dialog_hover,
};
use manta_app::usage_state::{
    UsageStore, format_snapshot_compact, headline_metric_badge, meter_tone,
    snapshot_reset_caption, visual_fill_fraction,
};
use manta_core::agent::{AgentId, BuiltInAgent, BuiltInAgentOverride, CustomAgentProfile};
use manta_core::agent_account::{
    current_user_home, isolation_env_label, resolve_provider_accounts, supports_multi_account,
};
use manta_core::connection::ConnectionConfig;

use crate::views::usage_bar::{
    agent_icon_tile, meter_color, progress_track, render_stacked_progress_rows,
};
use crate::views::window_frame;

const SIDEBAR_WIDTH: f32 = 190.;
const HEADER_HEIGHT: f32 = 44.;
const DIALOG_WIDTH: f32 = 880.;
const DIALOG_HEIGHT: f32 = 640.;

#[derive(Debug, Clone)]
pub struct SettingsPaths {
    pub ui_prefs: Option<PathBuf>,
    pub themes_dir: Option<PathBuf>,
    pub table_prefs: Option<PathBuf>,
    pub history_db: PathBuf,
    pub data_dir: PathBuf,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ThemeGalleryFilter {
    All,
    Dark,
    Light,
    Custom,
}

impl ThemeGalleryFilter {
    const ALL: [Self; 4] = [Self::All, Self::Dark, Self::Light, Self::Custom];

    const fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Dark => "Dark",
            Self::Light => "Light",
            Self::Custom => "Custom",
        }
    }

    fn matches(self, def: &ThemeDefinition) -> bool {
        match self {
            Self::All => true,
            Self::Dark => def.kind == ThemeKind::Dark,
            Self::Light => def.kind == ThemeKind::Light,
            Self::Custom => !def.built_in,
        }
    }
}

fn hsla_to_u32(color: Hsla) -> u32 {
    let rgba = Rgba::from(color);
    let r = (rgba.r.clamp(0.0, 1.0) * 255.0).round() as u32;
    let g = (rgba.g.clamp(0.0, 1.0) * 255.0).round() as u32;
    let b = (rgba.b.clamp(0.0, 1.0) * 255.0).round() as u32;
    (r << 16) | (g << 8) | b
}

struct SwatchControls {
    field: CoreColorField,
    picker: Entity<ColorPickerState>,
    hex_input: Entity<InputState>,
    _picker_sub: Subscription,
    _hex_sub: Subscription,
}

struct ThemeEditorDraft {
    state: ThemeEditorDraftState,
    name_input: Entity<InputState>,
    _name_sub: Subscription,
    swatches: Vec<SwatchControls>,
}

impl ThemeEditorDraft {
    fn swatch(&self, field: CoreColorField) -> &SwatchControls {
        self.swatches
            .iter()
            .find(|s| s.field == field)
            .expect("all 12 core color fields exist in draft")
    }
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
    SetThemeSelection {
        id: String,
        kind: ThemeKind,
    },
    SetUiScale(UiScale),
    SetMonoFontSize(f32),
    ThemeCatalogChanged,
    /// The top bar's "{n} needs approval" chip: open the Approvals panel (the page closes next).
    OpenApprovals,
    SetGridDensity(GridDensity),
    SetDefaultPageSize(PageSize),
    SetQueryRowLimit(QueryRowLimit),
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
    theme_filter: ThemeGalleryFilter,
    confirm_delete_theme: Option<String>,
    theme_import_error: Option<String>,
    theme_imported_banner: Option<(String, String)>,
    theme_editor_draft: Option<ThemeEditorDraft>,
    theme_editor_error: Option<String>,
    theme_editor_notice: Option<String>,
    default_page_size: PageSize,
    query_row_limit: QueryRowLimit,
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
    /// Approvals waiting across every worktree, set by `Shell::render` each frame (the page is an
    /// uncached child of the shell, so it renders right after).
    pub(crate) pending_approvals: usize,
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

        let active_def = active_theme_def(cx);
        let mut page = Self {
            route: initial_route,
            search_input,
            search_query: String::new(),
            _search_sub,
            theme_filter: ThemeGalleryFilter::All,
            confirm_delete_theme: None,
            theme_import_error: None,
            theme_imported_banner: None,
            theme_editor_draft: None,
            theme_editor_error: None,
            theme_editor_notice: None,
            pending_approvals: 0,
            default_page_size: prefs.default_page_size,
            query_row_limit: prefs.query_row_limit,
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
        if initial_route.theme_editor {
            page.open_theme_editor(&active_def, true, window, cx);
        }
        page
    }

    pub fn focus_initial(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus.focus(window, cx);
    }

    pub fn navigate(&mut self, route: SettingsRoute, window: &mut Window, cx: &mut Context<Self>) {
        let exited_editor = {
            let mut draft_state = self.theme_editor_draft.as_ref().map(|d| d.state.clone());
            let mut next_route = self.route;
            let exited = navigate_settings_route(
                &mut next_route,
                &mut self.search_query,
                &mut draft_state,
                route,
            );
            self.route = next_route;
            exited
        };
        if exited_editor {
            self.theme_editor_draft = None;
            self.theme_editor_error = None;
            self.theme_editor_notice = None;
            clear_preview_theme(window, cx);
        }
        self.search_input
            .update(cx, |inp, cx| inp.set_value("", window, cx));
        self.adding_account_for = None;
        self.confirm_reset_layouts = false;
        self.confirm_delete_theme = None;
        self.mcp_confirm_regen = false;
        if let Some(agent) = route.agent_detail {
            self.load_agent_inputs(agent, window, cx);
        }
        if route.theme_editor && self.theme_editor_draft.is_none() {
            let active = active_theme_def(cx);
            self.open_theme_editor(&active, true, window, cx);
            return;
        }
        cx.notify();
    }

    /// Input a scrim click would throw away: a dirty theme draft, an account being added, or
    /// agent CLI edits not yet stored with "Save CLI Config".
    fn has_unsaved(&self, cx: &App) -> bool {
        self.theme_editor_draft.as_ref().is_some_and(|d| d.state.is_dirty())
            || self.adding_account_for.is_some()
            || self.route.agent_detail.is_some_and(|agent| {
                cli_inputs_differ(
                    &self.ai_agents.builtin_override(agent),
                    &self.builtin_bin_input.read(cx).value(),
                    &self.builtin_args_input.read(cx).value(),
                )
            })
    }

    fn close_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.theme_editor_draft.take().is_some() || self.route.theme_editor {
            self.route.theme_editor = false;
            self.theme_editor_error = None;
            self.theme_editor_notice = None;
            clear_preview_theme(window, cx);
        }
        cx.emit(SettingsEvent::Closed);
    }

    pub fn trigger_import_theme(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.theme_import_error = None;
        self.confirm_delete_theme = None;
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Import Theme (.json / VS Code JSONC)".into()),
        });
        let bg = cx.background_executor().clone();
        cx.spawn_in(window, async move |this, cx| {
            let path = match rx.await {
                Ok(Ok(Some(paths))) => paths.into_iter().next(),
                Ok(Err(err)) => {
                    this.update(cx, |this, cx| {
                        this.theme_import_error =
                            Some(format!("Could not open theme file picker: {err}"));
                        cx.notify();
                    })
                    .ok();
                    return;
                }
                _ => None,
            };
            let Some(path) = path else {
                return;
            };
            let read_path = path.clone();
            let raw = bg.spawn(async move { std::fs::read_to_string(&read_path) }).await;
            let contents = match raw {
                Ok(text) => text,
                Err(err) => {
                    this.update(cx, |this, cx| {
                        this.theme_import_error = Some(format!(
                            "Could not read {}: {err}",
                            path.display()
                        ));
                        cx.notify();
                    })
                    .ok();
                    return;
                }
            };
            let fallback_name = path
                .file_stem()
                .and_then(|s| s.to_str())
                .filter(|s| !s.trim().is_empty())
                .unwrap_or("Imported Theme")
                .to_string();

            this.update_in(cx, |this, window, cx| {
                let existing_ids: Vec<String> = all_themes(cx)
                    .into_iter()
                    .filter(|t| !t.built_in)
                    .map(|t| t.id)
                    .collect();
                match import_theme_json(&contents, &fallback_name, &existing_ids) {
                    Ok(def) => match save_custom_theme_and_activate(def, window, cx) {
                        Ok(saved) => {
                            this.theme_import_error = None;
                            this.theme_imported_banner =
                                Some((saved.id.clone(), saved.name.clone()));
                            this.theme_filter = ThemeGalleryFilter::All;
                            cx.emit(SettingsEvent::ThemeCatalogChanged);
                            cx.notify();
                        }
                        Err(err) => {
                            this.theme_import_error = Some(err);
                            cx.notify();
                        }
                    },
                    Err(err) => {
                        this.theme_import_error = Some(err);
                        cx.notify();
                    }
                }
            })
            .ok();
        })
        .detach();
    }

    fn open_theme_editor(
        &mut self,
        source: &ThemeDefinition,
        as_new: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let existing_ids: Vec<String> = all_themes(cx)
            .into_iter()
            .filter(|t| !t.built_in)
            .map(|t| t.id)
            .collect();
        let state = if as_new {
            ThemeEditorDraftState::clone_as_new(source, &existing_ids)
        } else {
            ThemeEditorDraftState::from_customize(source, &existing_ids)
        };
        let preview_def = state.current.clone();

        let name_input = cx.new(|cx| InputState::new(window, cx).placeholder("Theme name"));
        name_input.update(cx, |inp, cx| inp.set_value(state.current.name.clone(), window, cx));
        let _name_sub = cx.subscribe(&name_input, |this, input, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::Change)
                && let Some(draft) = &mut this.theme_editor_draft
            {
                draft.state.set_name(input.read(cx).value().to_string());
                this.theme_editor_notice = None;
                this.theme_editor_error = None;
                cx.notify();
            }
        });

        let mut swatches = Vec::with_capacity(CoreColorField::ALL.len());
        for field in CoreColorField::ALL {
            let initial_rgb = field.get(&state.current.core);
            let picker = cx.new(|cx| {
                let mut st = ColorPickerState::new(window, cx);
                st.set_value(hsla_from_rgb(initial_rgb), window, cx);
                st
            });
            let hex_input = cx.new(|cx| InputState::new(window, cx).placeholder("#RRGGBB"));
            hex_input.update(cx, |inp, cx| {
                inp.set_value(format_hex_rgb(initial_rgb), window, cx);
            });

            let hex_for_picker = hex_input.clone();
            let _picker_sub = cx.subscribe_in(
                &picker,
                window,
                move |this, _, ev: &ColorPickerEvent, window, cx| {
                    let ColorPickerEvent::Change(Some(color)) = ev else {
                        return;
                    };
                    let rgb_val = hsla_to_u32(*color);
                    let mut preview = None;
                    if let Some(draft) = &mut this.theme_editor_draft
                        && field.get(&draft.state.current.core) != rgb_val
                    {
                        draft.state.set_core_color(field, rgb_val);
                        hex_for_picker.update(cx, |inp, cx| {
                            inp.set_value(format_hex_rgb(rgb_val), window, cx);
                        });
                        preview = Some(draft.state.current.clone());
                    }
                    if let Some(def) = preview {
                        this.theme_editor_notice = None;
                        this.theme_editor_error = None;
                        apply_preview_theme(def, window, cx);
                        cx.notify();
                    }
                },
            );

            let picker_for_hex = picker.clone();
            let _hex_sub = cx.subscribe_in(
                &hex_input,
                window,
                move |this, input, ev: &InputEvent, window, cx| match ev {
                    InputEvent::Change => {
                        let raw = input.read(cx).value().to_string();
                        if let Some(rgb_val) = parse_hex_rgb(&raw, false) {
                            let mut preview = None;
                            if let Some(draft) = &mut this.theme_editor_draft
                                && field.get(&draft.state.current.core) != rgb_val
                            {
                                draft.state.set_core_color(field, rgb_val);
                                picker_for_hex.update(cx, |p, cx| {
                                    p.set_value(hsla_from_rgb(rgb_val), window, cx);
                                });
                                preview = Some(draft.state.current.clone());
                            }
                            if let Some(def) = preview {
                                this.theme_editor_notice = None;
                                this.theme_editor_error = None;
                                apply_preview_theme(def, window, cx);
                                cx.notify();
                            }
                        }
                    }
                    InputEvent::PressEnter { .. } | InputEvent::Blur => {
                        let raw = input.read(cx).value().to_string();
                        if let Some(rgb_val) = parse_hex_rgb(&raw, true) {
                            let formatted = format_hex_rgb(rgb_val);
                            if raw != formatted {
                                input.update(cx, |inp, cx| inp.set_value(formatted, window, cx));
                            }
                            let mut preview = None;
                            if let Some(draft) = &mut this.theme_editor_draft {
                                if field.get(&draft.state.current.core) != rgb_val {
                                    draft.state.set_core_color(field, rgb_val);
                                    preview = Some(draft.state.current.clone());
                                }
                                picker_for_hex.update(cx, |p, cx| {
                                    p.set_value(hsla_from_rgb(rgb_val), window, cx);
                                });
                            }
                            if let Some(def) = preview {
                                this.theme_editor_notice = None;
                                this.theme_editor_error = None;
                                apply_preview_theme(def, window, cx);
                                cx.notify();
                            }
                        } else if let Some(draft) = &this.theme_editor_draft {
                            let fallback = format_hex_rgb(field.get(&draft.state.current.core));
                            input.update(cx, |inp, cx| inp.set_value(fallback, window, cx));
                        }
                    }
                    _ => {}
                },
            );

            swatches.push(SwatchControls {
                field,
                picker,
                hex_input,
                _picker_sub,
                _hex_sub,
            });
        }

        self.theme_editor_draft = Some(ThemeEditorDraft {
            state,
            name_input,
            _name_sub,
            swatches,
        });
        self.route = SettingsRoute::theme_editor();
        self.search_query.clear();
        self.search_input
            .update(cx, |inp, cx| inp.set_value("", window, cx));
        self.confirm_delete_theme = None;
        self.theme_imported_banner = None;
        self.theme_editor_error = None;
        self.theme_editor_notice = None;
        apply_preview_theme(preview_def, window, cx);
        cx.notify();
    }

    fn revert_theme_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(draft) = &mut self.theme_editor_draft else {
            return;
        };
        draft.state.revert();
        let snap = draft.state.current.clone();
        draft
            .name_input
            .update(cx, |inp, cx| inp.set_value(snap.name.clone(), window, cx));
        for sw in &draft.swatches {
            let rgb_val = sw.field.get(&snap.core);
            sw.picker
                .update(cx, |p, cx| p.set_value(hsla_from_rgb(rgb_val), window, cx));
            sw.hex_input.update(cx, |inp, cx| {
                inp.set_value(format_hex_rgb(rgb_val), window, cx);
            });
        }
        self.theme_editor_error = None;
        self.theme_editor_notice = None;
        apply_preview_theme(snap, window, cx);
        cx.notify();
    }

    fn save_theme_editor(&mut self, as_copy: bool, window: &mut Window, cx: &mut Context<Self>) {
        let existing_ids: Vec<String> = all_themes(cx)
            .into_iter()
            .filter(|t| !t.built_in)
            .map(|t| t.id)
            .collect();
        let Some(draft) = &mut self.theme_editor_draft else {
            return;
        };
        let typed_name = draft.name_input.read(cx).value().to_string();
        draft.state.set_name(typed_name);
        let candidate = draft.state.prepared_for_save(as_copy, &existing_ids);

        match save_custom_theme_and_activate(candidate, window, cx) {
            Ok(saved) => {
                draft.state.existing_id = Some(saved.id.clone());
                draft.state.initial = saved.clone();
                draft.state.current = saved.clone();
                draft
                    .name_input
                    .update(cx, |inp, cx| inp.set_value(saved.name.clone(), window, cx));
                self.theme_editor_error = None;
                self.theme_editor_notice = Some(format!("Saved \"{}\"", saved.name));
                cx.emit(SettingsEvent::ThemeCatalogChanged);
                cx.notify();
            }
            Err(err) => {
                self.theme_editor_error = Some(err);
                cx.notify();
            }
        }
    }

    fn export_theme_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let existing_ids: Vec<String> = all_themes(cx)
            .into_iter()
            .filter(|t| !t.built_in)
            .map(|t| t.id)
            .collect();
        let Some(draft) = &mut self.theme_editor_draft else {
            return;
        };
        let typed_name = draft.name_input.read(cx).value().to_string();
        draft.state.set_name(typed_name);
        let snapshot = draft.state.prepared_for_save(false, &existing_ids);
        let json = match export_theme_json(&snapshot) {
            Ok(json) => json,
            Err(err) => {
                self.theme_editor_error = Some(err);
                cx.notify();
                return;
            }
        };

        let dir = themes_dir(cx)
            .filter(|d| d.is_dir())
            .or_else(dirs::document_dir)
            .or_else(dirs::home_dir)
            .unwrap_or_default();
        let suggested = format!("{}.json", slugify_theme_id(&snapshot.name, &[]));
        let rx = cx.prompt_for_new_path(&dir, Some(&suggested));
        let bg = cx.background_executor().clone();
        cx.spawn_in(window, async move |this, cx| {
            let path = match rx.await {
                Ok(Ok(Some(path))) => path,
                Ok(Err(err)) => {
                    this.update(cx, |this, cx| {
                        this.theme_editor_error =
                            Some(format!("Could not open export dialog: {err}"));
                        cx.notify();
                    })
                    .ok();
                    return;
                }
                _ => return,
            };
            let write_path = path.clone();
            let res = bg.spawn(async move { std::fs::write(&write_path, json) }).await;
            this.update(cx, |this, cx| match res {
                Ok(()) => {
                    this.theme_editor_error = None;
                    this.theme_editor_notice =
                        Some(format!("Exported to {}", path.display()));
                    cx.notify();
                }
                Err(err) => {
                    this.theme_editor_error =
                        Some(format!("Failed to export {}: {err}", path.display()));
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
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

    fn handle_escape_action(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.handle_escape(window, cx) {
            self.close_settings(window, cx);
        }
        cx.stop_propagation();
    }

    pub fn handle_escape(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if let Some(draft) = &self.theme_editor_draft {
            let mut closed_picker = false;
            for sw in &draft.swatches {
                if sw.picker.read(cx).is_open() {
                    sw.picker.update(cx, |p, cx| p.set_open(false, cx));
                    closed_picker = true;
                }
            }
            if closed_picker {
                self.focus.focus(window, cx);
                cx.notify();
                return true;
            }
        }
        if self.adding_account_for.is_some() {
            self.adding_account_for = None;
            cx.notify();
            return true;
        }
        if self.confirm_delete_theme.is_some() {
            self.confirm_delete_theme = None;
            cx.notify();
            return true;
        }
        let had_search = !self.search_query.is_empty();
        let (consumed, clear_preview) = {
            let mut draft_state = self.theme_editor_draft.as_ref().map(|d| d.state.clone());
            escape_settings_route(
                &mut self.search_query,
                &mut self.route,
                &mut draft_state,
            )
        };
        if consumed {
            if clear_preview {
                self.theme_editor_draft = None;
                self.theme_editor_error = None;
                self.theme_editor_notice = None;
                clear_preview_theme(window, cx);
            }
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
                            .type_role(TypeRole::PageTitle)
                            .text_color(rgb(p.text))
                            .child(title),
                    )
                    .child(
                        div()
                            .type_role(TypeRole::Secondary)
                            .text_color(rgb(p.muted))
                            .child(subtitle),
                    ),
            )
            .children(trailing)
    }

    fn card(p: &Palette) -> Div {
        div()
            .corner_lg()
            .border_1()
            .border_color(rgb(dialog_border(p)))
            // A step off the dialog's `panel`; text/muted AA on it is guarded in ui_tokens.rs.
            .bg(rgb(p.bg))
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
            .min_h(ui_rem(52.))
            .px(ui_rem(16.))
            .py(ui_rem(12.))
            .when(divided, |d| d.border_t_1().border_color(rgb(dialog_border(p))))
            .flex()
            // A control too wide for the row wraps below the title instead of clipping.
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap_x(ui_rem(12.))
            .gap_y_2()
            .child(
                div()
                    .flex_grow(1.)
                    .flex_basis(ui_rem(130.))
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap_0p5()
                    .child(
                        div()
                            .text_role(TypeRole::SectionTitle)
                            .text_color(rgb(p.text))
                            .truncate()
                            .child(title.into()),
                    )
                    .when_some(description, |d, desc| {
                        d.child(
                            div()
                                .type_role(TypeRole::Secondary)
                                .line_height(ui_rem(17.))
                                .text_color(rgb(p.muted))
                                .child(desc),
                        )
                    }),
            )
            .child(div().flex_none().max_w_full().child(control))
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
            .pb(ui_rem(8.))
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
                                    .text_role(TypeRole::Body)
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
                                        .bg(rgb(dialog_hover(p)))
                                        .border_1()
                                        .border_color(rgb(dialog_border(p)))
                                        .type_role(TypeRole::Micro)
                                        .text_color(rgb(p.muted))
                                        .child(cnt),
                                )
                            }),
                    )
                    .when_some(subtitle, |d, sub| {
                        d.child(
                            div()
                                .type_role(TypeRole::Secondary)
                                .text_color(rgb(p.muted))
                                .child(sub),
                        )
                    }),
            )
            .children(trailing)
    }

    // ─── Nav & Breadcrumb ─────────────────────────────────────────────────────

    fn render_sidebar(&self, p: &Palette, cx: &mut Context<Self>) -> Div {
        let pending = self.pending_approvals;
        // Same look as the tab row's Approvals badge, which the backdrop covers while open.
        let approvals_chip = (pending > 0).then(|| {
            div()
                .id("settings-approvals-chip")
                .flex_none()
                .px_1p5()
                .rounded_full()
                .bg(rgb(p.accent_fill))
                .text_color(rgb(p.on_accent))
                .type_role(TypeRole::Micro)
                .cursor_pointer()
                .tooltip(|w, cx| tooltip_sized(Tooltip::new("Open Approvals")).build(w, cx))
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                    // Emitted before `Closed` so the shell still holds the subscription.
                    cx.emit(SettingsEvent::OpenApprovals);
                    this.close_settings(window, cx);
                }))
                .child(format!("{pending} needs approval"))
        });
        // The chip sits on its own line: beside the title it would not fit 190px.
        let header = div()
            .flex_none()
            .px(ui_rem(10.))
            .flex()
            .flex_col()
            .child(
                div()
                    .pt(ui_rem(6.))
                    .pb(ui_rem(12.))
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .px(ui_rem(10.))
                            .truncate()
                            .type_role(TypeRole::ModalTitle)
                            .text_color(rgb(p.text))
                            .child("Settings"),
                    )
                    .child(
                        icon_button("settings-close-btn", IconName::Close, "Close (Esc)")
                            .flex_none()
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.close_settings(window, cx);
                            })),
                    ),
            )
            .when_some(approvals_chip, |d, chip| d.child(div().flex().px(ui_rem(10.)).pb_2().child(chip)));

        let search_box = div()
            .px(ui_rem(10.))
            .pb_2p5()
            .pt_1()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .px_2()
                    .h(ui_rem(32.))
                    .corner_md()
                    .bg(rgb(p.bg))
                    .border_1()
                    .border_color(rgb(dialog_border(p)))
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
                            .child(
                                Input::new(&self.search_input)
                                    .appearance(false)
                                    .manta_input(InputSize::Regular)
                                    .h_full(),
                            ),
                    )
                    .child(
                        div()
                            .px_1p5()
                            .py(px(1.))
                            .corner_sm()
                            .bg(rgb(dialog_hover(p)))
                            .type_role(TypeRole::Micro)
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
                        .px(ui_rem(10.))
                        .py(ui_rem(7.))
                        .corner_md()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(ui_rem(10.))
                        .text_role(TypeRole::SectionTitle)
                        .cursor_pointer()
                        .when(active, |d| {
                            d.bg(rgb(control_fill(p))).text_color(rgb(p.text))
                        })
                        .when(!active, |d| {
                            d.text_color(rgb(p.muted))
                                .hover(|s| s.bg(rgb(dialog_hover(p))).text_color(rgb(p.text)))
                        })
                        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                            this.navigate(SettingsRoute::section(section), window, cx);
                        }))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(ui_rem(10.))
                                .min_w_0()
                                .child(
                                    Icon::new(Self::section_icon(section))
                                        .size(ui_rem(15.))
                                        .flex_none()
                                        .when(active, |i| i.text_color(rgb(p.accent))),
                                )
                                .child(div().truncate().child(section.label())),
                        )
                        .when_some(section.optional_badge(), |d, badge| {
                            d.child(
                                div()
                                    .px_1()
                                    .py(px(1.))
                                    .corner_sm()
                                    .bg(with_alpha(p.muted, 0.14))
                                    .text_role(TypeRole::Micro)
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
                        .type_role(TypeRole::GroupLabel)
                        .text_color(rgb(p.muted))
                        .child(group.title()),
                )
                .children(items)
        });

        div()
            .w(ui_rem(SIDEBAR_WIDTH))
            .flex_none()
            .h_full()
            .border_r_1()
            .border_color(rgb(dialog_border(p)))
            .flex()
            .flex_col()
            .child(header)
            .child(search_box)
            .child(
                div()
                    .id("settings-nav-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .px(ui_rem(10.))
                    .pb_4()
                    .flex()
                    .flex_col()
                    .gap(ui_rem(2.))
                    .children(nav_groups),
            )
    }

    /// Breadcrumb bar above sub-pages and search results; plain sections show none.
    fn render_breadcrumb(&self, p: &Palette, cx: &mut Context<Self>) -> Option<Div> {
        let crumb = if !self.search_query.trim().is_empty() {
            div()
                .flex()
                .items_center()
                .gap_2()
                .text_role(TypeRole::Body)
                .child(div().text_color(rgb(p.muted)).child("Settings"))
                .child(div().text_color(rgb(p.muted)).child("/"))
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_color(rgb(p.text))
                        .font_weight(FontWeight::MEDIUM)
                        .child(format!("Search \"{}\"", self.search_query.trim())),
                )
        } else if let Some(agent) = self.route.agent_detail {
            div()
                .flex()
                .items_center()
                .gap_2()
                .text_role(TypeRole::Body)
                .child(div().text_color(rgb(p.muted)).child("Settings"))
                .child(div().text_color(rgb(p.muted)).child("/"))
                .child(
                    div()
                        .id("settings-crumb-agents")
                        .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                        .px_1()
                        .corner_sm()
                        .text_color(rgb(p.muted))
                        .cursor_pointer()
                        .hover(|s| s.bg(rgb(dialog_hover(p))).text_color(rgb(p.text)))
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
        } else if self.route.theme_editor {
            let editor_crumb = if self
                .theme_editor_draft
                .as_ref()
                .is_some_and(|d| d.state.existing_id.is_some())
            {
                "Edit Theme"
            } else {
                "New Theme"
            };
            div()
                .flex()
                .items_center()
                .gap_2()
                .text_role(TypeRole::Body)
                .child(div().text_color(rgb(p.muted)).child("Settings"))
                .child(div().text_color(rgb(p.muted)).child("/"))
                .child(
                    div()
                        .id("settings-crumb-appearance")
                        .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                        .px_1()
                        .corner_sm()
                        .text_color(rgb(p.muted))
                        .cursor_pointer()
                        .hover(|s| s.bg(rgb(dialog_hover(p))).text_color(rgb(p.text)))
                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                            this.navigate(
                                SettingsRoute::section(SettingsSection::Appearance),
                                window,
                                cx,
                            );
                        }))
                        .child("Appearance & General"),
                )
                .child(div().text_color(rgb(p.muted)).child("/"))
                .child(
                    div()
                        .text_color(rgb(p.text))
                        .font_weight(FontWeight::MEDIUM)
                        .child(editor_crumb),
                )
        } else {
            return None;
        };

        Some(
            div()
                .h(ui_rem(HEADER_HEIGHT))
                .flex_none()
                .px_6()
                .border_b_1()
                .border_color(rgb(dialog_border(p)))
                .flex()
                .items_center()
                .child(crumb.min_w_0()),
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
                .type_role(TypeRole::Body)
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
                theme_editor: false,
            };
            div()
                .id(("settings-search-hit", idx))
                .px_4()
                .py_3()
                .when(idx > 0, |d| d.border_t_1().border_color(rgb(dialog_border(p))))
                .flex()
                .items_center()
                .justify_between()
                .gap_3()
                .cursor_pointer()
                .hover(|s| s.bg(rgb(dialog_hover(p))))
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
                                        .text_role(TypeRole::Body)
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(rgb(p.text))
                                        .child(item.title),
                                )
                                .child(
                                    div()
                                        .px_1p5()
                                        .py(px(1.))
                                        .corner_sm()
                                        .bg(rgb(dialog_hover(p)))
                                        .type_role(TypeRole::Micro)
                                        .text_color(rgb(p.muted))
                                        .child(item.section.label()),
                                ),
                        )
                        .child(
                            div()
                                .type_role(TypeRole::Secondary)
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

        let bar_switch = MantaSwitch::new("settings-agents-bottom-bar")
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
                    .corner_md()
                    .bg(rgb(dialog_hover(p)))
                    .border_1()
                    .border_color(rgb(dialog_border(p)))
                    .type_role(TypeRole::Secondary)
                    .text_color(rgb(p.text))
                    .child(default_label),
                false,
                p,
            ))
            .child(Self::card_row(
                "Usage meters in status bar",
                Some("Show live 5h/weekly quota meters in the status bar.".into()),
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
                .when(idx > 0, |d| d.border_t_1().border_color(rgb(dialog_border(p))))
                .flex()
                .items_center()
                .justify_between()
                .gap_3()
                .cursor_pointer()
                .hover(|s| s.bg(rgb(dialog_hover(p))))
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
                                .corner_md()
                                .bg(rgb(p.bg))
                                .border_1()
                                .border_color(rgb(dialog_border(p)))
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
                                                .text_role(TypeRole::Body)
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
                                        .type_role(TypeRole::Micro)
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
                                    .corner_md()
                                    .bg(rgb(p.bg))
                                    .border_1()
                                    .border_color(rgb(dialog_border(p)))
                                    .flex()
                                    .items_center()
                                    .gap_1p5()
                                    .type_role(TypeRole::Micro)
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
                                    MantaSwitch::new(("settings-agent-en", agent as usize))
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
                        .type_role(TypeRole::Secondary)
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
                    .when(idx > 0, |d| d.border_t_1().border_color(rgb(dialog_border(p))))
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
                                            .text_role(TypeRole::Body)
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
                                    .type_role(TypeRole::Micro)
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
                                MantaButton::new(("custom-def", idx))
                                    .label(if is_def { "Default" } else { "Set default" })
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
                                MantaSwitch::new(("custom-en", idx))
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
                                MantaButton::new(("custom-del", idx))
                                    .icon(IconName::Trash)
                                    .size(ButtonSize::Icon)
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
                d.border_t_1().border_color(rgb(dialog_border(p)))
            })
            .flex()
            .items_center()
            .gap_2()
            .child(
                div()
                    .w(px(150.))
                    .child(Input::new(&self.new_profile_name).manta_input(InputSize::Regular)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(Input::new(&self.new_profile_cmd).manta_input(InputSize::Regular)),
            )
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
            .gap(ui_rem(26.))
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
                                            .type_role(TypeRole::ModalTitle)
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
                                    .type_role(TypeRole::Secondary)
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
                MantaSwitch::new("settings-detail-enabled")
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
                        .type_role(TypeRole::Secondary)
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
                    .border_color(rgb(dialog_border(p)))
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
                                    .type_role(TypeRole::Secondary)
                                    .text_color(rgb(p.muted))
                                    .child("Binary Path Override"),
                            )
                            .child(
                                Input::new(&self.builtin_bin_input).manta_input(InputSize::Regular),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .type_role(TypeRole::Secondary)
                                    .text_color(rgb(p.muted))
                                    .child("Extra CLI Arguments"),
                            )
                            .child(
                                Input::new(&self.builtin_args_input)
                                    .manta_input(InputSize::Regular),
                            ),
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
            .gap(ui_rem(26.))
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
                .when(idx > 0, |d| d.border_t_1().border_color(rgb(dialog_border(p))))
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
                                                        .text_role(TypeRole::Body)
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
                                                    .type_role(TypeRole::Micro)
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
                                        MantaButton::new(SharedString::from(format!(
                                            "acct-del-{}-{}",
                                            provider.slug(),
                                            acct.id
                                        )))
                                        .icon(IconName::Trash)
                                        .size(ButtonSize::Icon)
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
                            div().pl(px(24.)).child(render_stacked_progress_rows(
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
                                .type_role(TypeRole::Secondary)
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
                .border_color(rgb(dialog_border(p)))
                .bg(rgb(p.bg))
                .flex()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(Input::new(&self.new_account_label).manta_input(InputSize::Regular)),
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
            .gap(ui_rem(26.))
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
                MantaButton::new(id)
                    .label(label)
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
                MantaButton::new(id)
                    .label(label)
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
                "Show usage meters in status bar",
                Some("Display live quota meters in the status bar.".into()),
                MantaSwitch::new("settings-usage-show-bar")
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
                .corner_lg()
                .border_1()
                .border_color(rgb(dialog_border(p)))
                .bg(rgb(dialog_fill(p)))
                .flex()
                .flex_col()
                .gap_1()
                .child(div().type_role(TypeRole::Secondary).text_color(rgb(p.muted)).child(label))
                .child(
                    div()
                        .type_role(TypeRole::PageTitle)
                        .text_color(rgb(p.text))
                        .child(value),
                )
                .child(div().type_role(TypeRole::Micro).text_color(rgb(p.muted)).child(sub))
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
                    let sync_note = (agent == BuiltInAgent::ClaudeCode
                        && s.status == manta_core::agent_usage::UsageStatus::LocalActivityOnly)
                        .then_some("Run Claude inside Manta to sync exact 5h & Weekly %.");
                    div()
                        .flex()
                        .flex_col()
                        .gap_2p5()
                        .child(render_stacked_progress_rows(
                            &s.windows,
                            self.ai_usage.display_mode,
                            6.,
                            p,
                        ))
                        .when_some(sync_note, |d, note| {
                            d.child(div().type_role(TypeRole::Secondary).text_color(rgb(p.muted)).child(note))
                        })
                        .into_any_element()
                }
                Some(s) => div()
                    .type_role(TypeRole::Secondary)
                    .text_color(rgb(p.muted))
                    .child(format_snapshot_compact(s, self.ai_usage.display_mode))
                    .into_any_element(),
                None => div()
                    .type_role(TypeRole::Secondary)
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
                        .hover(|s| s.bg(rgb(dialog_hover(p))))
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
                                                        .type_role(TypeRole::SectionTitle)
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
                                                    .type_role(TypeRole::Micro)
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
                                .type_role(TypeRole::Secondary)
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
                        .border_color(rgb(dialog_border(p)))
                        .child(meter_grid),
                )
        });

        div()
            .flex()
            .flex_col()
            .gap(ui_rem(26.))
            .child(Self::page_hero(
                "Usage & Limits",
                "Track 5-hour and weekly rate limits, model groups, and local CLI activity across accounts.",
                Some(
                    MantaButton::new("settings-usage-refresh")
                        .label(if self.usage_store.refreshing {
                            "Refreshing…"
                        } else {
                            "Refresh Now"
                        })
                        .icon(IconName::RefreshCw)
                        .ghost()
                        .loading(self.usage_store.refreshing)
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
                        MantaSwitch::new("settings-mcp-enabled")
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
                        .type_role(TypeRole::Secondary)
                        .text_color(rgb(p.muted))
                        .truncate()
                        .max_w(ui_rem(360.))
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
                            MantaButton::new(("settings-mcp-preset", preset as usize))
                                .label(preset.label())
                                .ghost()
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
                        .type_role(TypeRole::Secondary)
                        .text_color(rgb(p.muted))
                        .child(self.mcp_preset.hint()),
                )
                .child(
                    div()
                        .p_3()
                        .corner_md()
                        .border_1()
                        .border_color(rgb(dialog_border(p)))
                        .bg(rgb(p.bg))
                        .font_family(mono.clone())
                        .type_role(TypeRole::Secondary)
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
                                        .type_role(TypeRole::Secondary)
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
                    .type_role(TypeRole::Secondary)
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
                    .when(idx > 0, |d| d.border_t_1().border_color(rgb(dialog_border(p))))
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
                                    .type_role(TypeRole::Body)
                                    .text_color(rgb(if checked { p.text } else { p.muted }))
                                    .child(conn.name.clone()),
                            )
                            .child(access_pill(conn.access_mode, cx)),
                    )
                    .child(
                        MantaSwitch::new(("settings-mcp-conn-sw", idx))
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
            .gap(ui_rem(26.))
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

    // ─── Section 5: Appearance & General + Live Theme Editor ──────────────────

    fn render_appearance_section(&self, p: &Palette, cx: &mut Context<Self>) -> Div {
        let prefs = current_ui_prefs(cx);
        let active_def = active_theme_def(cx);
        let themes = all_themes(cx);
        let current_scale = ui_scale(cx);
        let current_mono = mono_font_size(cx);
        let mono = mono_font(cx);

        let all_count = themes.len();
        let dark_count = themes.iter().filter(|t| t.kind == ThemeKind::Dark).count();
        let light_count = themes.iter().filter(|t| t.kind == ThemeKind::Light).count();
        let custom_count = themes.iter().filter(|t| !t.built_in).count();

        let mode_switch = segmented_switch(
            p,
            [
                (ThemePref::System, "settings-theme-system", "System"),
                (ThemePref::Light, "settings-theme-light", "Light"),
                (ThemePref::Dark, "settings-theme-dark", "Dark"),
            ]
            .into_iter()
            .map(|(pref, id, label)| {
                MantaButton::new(id)
                    .label(label)
                    .ghost()
                    .selected(prefs.theme == pref)
                    .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                        cx.emit(SettingsEvent::SetTheme(pref));
                    }))
            }),
        );

        let active_for_new = active_def.clone();
        let gallery_top_row = div()
            .px_4()
            .py_3()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap_3()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2p5()
                    .child(
                        div()
                            .text_role(TypeRole::Body)
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(p.text))
                            .child("Mode"),
                    )
                    .child(mode_switch),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        outline_button("settings-import-theme", "Import Theme…", Some(IconName::Import))
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.trigger_import_theme(window, cx);
                            })),
                    )
                    .child(
                        primary_button("settings-new-theme", "New Theme", Some(IconName::Plus))
                            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                this.open_theme_editor(&active_for_new, true, window, cx);
                            })),
                    ),
            );

        let filter_switch = segmented_switch(
            p,
            ThemeGalleryFilter::ALL.into_iter().map(|filter| {
                let count = match filter {
                    ThemeGalleryFilter::All => all_count,
                    ThemeGalleryFilter::Dark => dark_count,
                    ThemeGalleryFilter::Light => light_count,
                    ThemeGalleryFilter::Custom => custom_count,
                };
                MantaButton::new(SharedString::from(format!("settings-theme-filter-{filter:?}")))
                    .label(format!("{} ({count})", filter.label()))
                    .ghost()
                    .selected(self.theme_filter == filter)
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.theme_filter = filter;
                        this.confirm_delete_theme = None;
                        cx.notify();
                    }))
            }),
        );

        let filter_row = div()
            .px_4()
            .py_2p5()
            .border_t_1()
            .border_color(rgb(dialog_border(p)))
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap_2()
            .child(filter_switch)
            .when(prefs.theme == ThemePref::System, |d| {
                d.child(
                    div()
                        .type_role(TypeRole::Micro)
                        .text_color(rgb(p.muted))
                        .child("System switches between System Dark and System Light."),
                )
            });

        let filtered: Vec<(usize, ThemeDefinition)> = themes
            .into_iter()
            .filter(|def| self.theme_filter.matches(def))
            .enumerate()
            .collect();

        let gallery_grid = if filtered.is_empty() {
            div()
                .p_6()
                .border_t_1()
                .border_color(rgb(dialog_border(p)))
                .flex()
                .items_center()
                .justify_center()
                .type_role(TypeRole::Secondary)
                .text_color(rgb(p.muted))
                .child("No custom themes yet. Click New Theme or Import Theme… to create one.")
        } else {
            let rows = filtered.chunks(3).map(|chunk| {
                let mut row_div = div().flex().items_stretch().gap_3();
                for (idx, def) in chunk {
                    let idx = *idx;
                    let card_p = derive_palette(def);
                    let is_active = def.id == active_def.id;
                    let is_sys_dark =
                        prefs.theme == ThemePref::System && def.id == prefs.dark_theme_id;
                    let is_sys_light =
                        prefs.theme == ThemePref::System && def.id == prefs.light_theme_id;
                    let highlighted = is_active || is_sys_dark || is_sys_light;
                    let confirming_del =
                        self.confirm_delete_theme.as_deref() == Some(def.id.as_str());

                    let select_id = def.id.clone();
                    let select_kind = def.kind;
                    let edit_def = def.clone();
                    let del_prompt_id = def.id.clone();
                    let del_confirm_id = def.id.clone();

                    let preview_strip = div()
                        .h(ui_rem(42.))
                        .corner_md()
                        .border_1()
                        .border_color(rgb(card_p.border))
                        .bg(rgb(card_p.bg))
                        .overflow_hidden()
                        .flex()
                        .child(
                            div()
                                .w(ui_rem(28.))
                                .h_full()
                                .bg(rgb(card_p.sidebar))
                                .border_r_1()
                                .border_color(rgb(card_p.border))
                                .p_1p5()
                                .flex()
                                .flex_col()
                                .gap_1()
                                .child(div().h(px(3.)).w_full().corner_sm().bg(rgb(card_p.accent)))
                                .child(
                                    div()
                                        .h(px(2.))
                                        .w(px(12.))
                                        .corner_sm()
                                        .bg(with_alpha(card_p.muted, 0.5)),
                                ),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .h_full()
                                .bg(rgb(card_p.panel))
                                .px_2()
                                .py_1p5()
                                .flex()
                                .flex_col()
                                .justify_between()
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_1()
                                        .child(
                                            div()
                                                .h(px(3.))
                                                .w(px(18.))
                                                .corner_sm()
                                                .bg(rgb(def.core.sql_keyword)),
                                        )
                                        .child(
                                            div()
                                                .h(px(3.))
                                                .w(px(22.))
                                                .corner_sm()
                                                .bg(rgb(def.core.sql_string)),
                                        )
                                        .child(
                                            div()
                                                .h(px(3.))
                                                .w(px(14.))
                                                .corner_sm()
                                                .bg(with_alpha(card_p.text, 0.7)),
                                        ),
                                )
                                .child(
                                    div().flex().items_center().gap_1().children(
                                        [
                                            def.core.sidebar,
                                            def.core.panel,
                                            def.core.accent,
                                            def.core.sql_keyword,
                                            def.core.sql_string,
                                        ]
                                        .into_iter()
                                        .map(|dot| {
                                            div()
                                                .w(px(8.))
                                                .h(px(8.))
                                                .rounded_full()
                                                .bg(rgb(dot))
                                                .border_1()
                                                .border_color(rgb(card_p.border))
                                        }),
                                    ),
                                ),
                        );

                    let kind_chip = div()
                        .px_1p5()
                        .py(px(1.))
                        .corner_sm()
                        .bg(rgb(dialog_hover(p)))
                        .type_role(TypeRole::Micro)
                        .text_color(rgb(p.muted))
                        .child(match def.kind {
                            ThemeKind::Dark => "Dark",
                            ThemeKind::Light => "Light",
                        });

                    let badges = div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_1()
                        .child(kind_chip)
                        .when(!def.built_in, |d| {
                            d.child(
                                div()
                                    .px_1p5()
                                    .py(px(1.))
                                    .corner_sm()
                                    .bg(with_alpha(p.muted, 0.14))
                                    .type_role(TypeRole::Micro)
                                    .text_color(rgb(p.muted))
                                    .child("Custom"),
                            )
                        })
                        .when(is_active, |d| {
                            d.child(pill(
                                "Active",
                                None,
                                p.accent,
                                with_alpha(p.accent, 0.16),
                            ))
                        })
                        .when(is_sys_dark, |d| {
                            d.child(pill(
                                "System Dark",
                                None,
                                p.text,
                                with_alpha(p.muted, 0.16),
                            ))
                        })
                        .when(is_sys_light, |d| {
                            d.child(pill(
                                "System Light",
                                None,
                                p.text,
                                with_alpha(p.muted, 0.16),
                            ))
                        });

                    let actions = div()
                        .pt_1()
                        .border_t_1()
                        .border_color(rgb(dialog_border(p)))
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_1()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(if confirming_del {
                            div()
                                .w_full()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap_1()
                                .child(
                                    danger_button(
                                        SharedString::from(format!("theme-del-yes-{idx}")),
                                        "Delete",
                                        None,
                                    )
                                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                        if let Err(err) = delete_custom_theme_and_fallback(
                                            &del_confirm_id,
                                            window,
                                            cx,
                                        ) {
                                            this.theme_import_error = Some(err);
                                        } else {
                                            this.theme_import_error = None;
                                            if this
                                                .theme_imported_banner
                                                .as_ref()
                                                .is_some_and(|(id, _)| id == &del_confirm_id)
                                            {
                                                this.theme_imported_banner = None;
                                            }
                                            cx.emit(SettingsEvent::ThemeCatalogChanged);
                                        }
                                        this.confirm_delete_theme = None;
                                        cx.notify();
                                    })),
                                )
                                .child(
                                    MantaButton::new(SharedString::from(format!("theme-del-no-{idx}")))
                                        .label("Cancel")
                                        .ghost()
                                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                            this.confirm_delete_theme = None;
                                            cx.notify();
                                        })),
                                )
                                .into_any_element()
                        } else {
                            div()
                                .w_full()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap_1()
                                .child(
                                    MantaButton::new(SharedString::from(format!("theme-customize-{idx}")))
                                        .label("Customize")
                                        .ghost()
                                        .on_click(cx.listener(
                                            move |this, _: &ClickEvent, window, cx| {
                                                this.open_theme_editor(&edit_def, false, window, cx);
                                            },
                                        )),
                                )
                                .when(!def.built_in, |d| {
                                    d.child(
                                        MantaButton::new(SharedString::from(format!("theme-delete-{idx}")))
                                            .icon(IconName::Trash)
                                            .size(ButtonSize::Icon)
                                            .ghost()
                                            .tooltip("Delete custom theme")
                                            .on_click(cx.listener(
                                                move |this, _: &ClickEvent, _, cx| {
                                                    this.confirm_delete_theme =
                                                        Some(del_prompt_id.clone());
                                                    cx.notify();
                                                },
                                            )),
                                    )
                                })
                                .into_any_element()
                        });

                    let card = div()
                        .id(("settings-theme-card", idx))
                        .flex_1()
                        .min_w_0()
                        .p_2p5()
                        .corner_md()
                        .border_1()
                        .border_color(if highlighted {
                            rgb(p.accent)
                        } else {
                            rgb(dialog_border(p))
                        })
                        .bg(if highlighted {
                            with_alpha(p.accent, 0.06)
                        } else {
                            rgb(p.bg)
                        })
                        .cursor_pointer()
                        .hover(|s| s.bg(rgb(dialog_hover(p))))
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.confirm_delete_theme = None;
                            this.theme_import_error = None;
                            cx.emit(SettingsEvent::SetThemeSelection {
                                id: select_id.clone(),
                                kind: select_kind,
                            });
                            cx.notify();
                        }))
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(preview_strip)
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap_1()
                                .child(
                                    div()
                                        .text_role(TypeRole::Body)
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(rgb(p.text))
                                        .truncate()
                                        .child(def.name.clone()),
                                )
                                .child(badges),
                        )
                        .child(actions);

                    row_div = row_div.child(card);
                }
                for _ in chunk.len()..3 {
                    row_div = row_div.child(div().flex_1().min_w_0());
                }
                row_div
            });

            div()
                .p_4()
                .border_t_1()
                .border_color(rgb(dialog_border(p)))
                .flex()
                .flex_col()
                .gap_3()
                .children(rows)
        };

        let gallery_card = Self::card(p)
            .child(gallery_top_row)
            .child(filter_row)
            .child(gallery_grid);

        let scale_switch = segmented_switch(
            p,
            UiScale::ALL.into_iter().map(|scale| {
                MantaButton::new(SharedString::from(format!("settings-ui-scale-{}", scale.percent())))
                    .label(scale.label())
                    .ghost()
                    .selected(current_scale == scale)
                    .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                        cx.emit(SettingsEvent::SetUiScale(scale));
                    }))
            }),
        );

        let mono_is_default = (current_mono - DEFAULT_MONO_FONT_SIZE).abs() < 0.05;
        let mono_label = if current_mono.fract().abs() < 0.05 {
            format!("{current_mono:.0}px")
        } else {
            format!("{current_mono:.1}px")
        };

        let mono_stepper = div()
            .flex()
            .items_center()
            .gap_2()
            .when(!mono_is_default, |d| {
                d.child(
                    ghost_button("settings-mono-reset", "Reset", None).on_click(cx.listener(
                        |_, _: &ClickEvent, _, cx| {
                            cx.emit(SettingsEvent::SetMonoFontSize(DEFAULT_MONO_FONT_SIZE));
                        },
                    )),
                )
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(2.))
                    .p(px(2.))
                    .corner_md()
                    .bg(rgb(p.bg))
                    .border_1()
                    .border_color(rgb(dialog_border(p)))
                    .child(
                        MantaButton::new("settings-mono-dec")
                            .label("−")
                            .ghost()
                            .size(ButtonSize::Icon)
                            .w(ui_rem(28.))
                            .h(ui_rem(28.))
                            .disabled(current_mono <= MIN_MONO_FONT_SIZE + 0.01)
                            .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                                cx.emit(SettingsEvent::SetMonoFontSize(step_mono_font_size(
                                    current_mono,
                                    -1,
                                )));
                            })),
                    )
                    .child(
                        div()
                            .min_w(ui_rem(46.))
                            .text_center()
                            .font_family(mono)
                            .text_role(TypeRole::Body)
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(p.text))
                            .child(mono_label),
                    )
                    .child(
                        MantaButton::new("settings-mono-inc")
                            .label("+")
                            .ghost()
                            .size(ButtonSize::Icon)
                            .w(ui_rem(28.))
                            .h(ui_rem(28.))
                            .disabled(current_mono >= MAX_MONO_FONT_SIZE - 0.01)
                            .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                                cx.emit(SettingsEvent::SetMonoFontSize(step_mono_font_size(
                                    current_mono,
                                    1,
                                )));
                            })),
                    ),
            );

        let density_switch = segmented_switch(
            p,
            [
                (GridDensity::Standard, "settings-density-standard", "Standard"),
                (GridDensity::Compact, "settings-density-compact", "Compact"),
            ]
            .into_iter()
            .map(|(density, id, label)| {
                MantaButton::new(id)
                    .label(label)
                    .ghost()
                    .selected(prefs.grid_density == density)
                    .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                        cx.emit(SettingsEvent::SetGridDensity(density));
                    }))
            }),
        );

        let scale_hint = if cfg!(target_os = "macos") {
            "Scales interface text, chrome toolbars, and dialog widths (⌘= / ⌘- / ⌘0)."
        } else {
            "Scales interface text, chrome toolbars, and dialog widths (Ctrl+= / Ctrl+- / Ctrl+0)."
        };

        let typography_card = Self::card(p)
            .child(Self::card_row(
                "UI Scale",
                Some(scale_hint.into()),
                scale_switch,
                false,
                p,
            ))
            .child(Self::card_row(
                "Data & Code Font Size",
                Some("Applies to Data Grid, SQL Editor, Cell Inspector, and Agent Terminal.".into()),
                mono_stepper,
                true,
                p,
            ))
            .child(Self::card_row(
                "Grid Density",
                Some("Row height in data tables and query result grids.".into()),
                density_switch,
                true,
                p,
            ));

        let imported_banner = self.theme_imported_banner.as_ref().map(|(id, name)| {
            let target_id = id.clone();
            div()
                .px_3()
                .py_2()
                .corner_md()
                .border_1()
                .border_color(with_alpha(p.success, 0.35))
                .bg(with_alpha(p.success, 0.1))
                .flex()
                .items_center()
                .justify_between()
                .gap_3()
                .child(
                    div()
                        .type_role(TypeRole::Secondary)
                        .text_color(rgb(p.success))
                        .child(format!("Imported \"{name}\" and activated it.")),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1p5()
                        .child(
                            outline_button("settings-edit-imported-theme", "Edit in Theme Editor", None)
                                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                    if let Some(def) =
                                        all_themes(cx).into_iter().find(|t| t.id == target_id)
                                    {
                                        this.open_theme_editor(&def, false, window, cx);
                                    }
                                })),
                        )
                        .child(
                            MantaButton::new("settings-dismiss-imported-banner")
                                .icon(IconName::Close)
                                .size(ButtonSize::Icon)
                                .ghost()
                                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                    this.theme_imported_banner = None;
                                    cx.notify();
                                })),
                        ),
                )
        });

        let error_banner = self.theme_import_error.as_ref().map(|err| {
            div()
                .px_3()
                .py_2()
                .corner_md()
                .border_1()
                .border_color(with_alpha(p.danger, 0.35))
                .bg(with_alpha(p.danger, 0.1))
                .flex()
                .items_center()
                .justify_between()
                .gap_3()
                .child(
                    div()
                        .type_role(TypeRole::Secondary)
                        .text_color(rgb(p.danger))
                        .child(err.clone()),
                )
                .child(
                    MantaButton::new("settings-dismiss-import-err")
                        .icon(IconName::Close)
                        .size(ButtonSize::Icon)
                        .ghost()
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.theme_import_error = None;
                            cx.notify();
                        })),
                )
        });

        div()
            .flex()
            .flex_col()
            .gap(ui_rem(26.))
            .child(Self::page_hero(
                "Appearance & General",
                "Personalize color themes, import VS Code themes, and tune typography scaling.",
                None,
                p,
            ))
            .children(error_banner)
            .children(imported_banner)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .child(Self::section_header(
                        "Theme Gallery",
                        Some(format!("{all_count} themes")),
                        Some("Click a theme to preview and activate it across chrome, SQL editor, and terminals."),
                        None,
                        p,
                    ))
                    .child(gallery_card),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .child(Self::section_header(
                        "Typography & Scaling",
                        None,
                        None,
                        None,
                        p,
                    ))
                    .child(typography_card),
            )
    }

    fn render_theme_editor(&self, p: &Palette, cx: &mut Context<Self>) -> Div {
        let Some(draft) = &self.theme_editor_draft else {
            return self.render_appearance_section(p, cx);
        };
        let mono = mono_font(cx);
        let preview_p = derive_palette(&draft.state.current);
        let is_dirty = draft.state.is_dirty();
        let is_existing_custom = draft.state.existing_id.is_some();

        let header = div()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap_3()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        ghost_button("theme-editor-back", "Appearance", Some(IconName::ArrowLeft))
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.navigate(
                                    SettingsRoute::section(SettingsSection::Appearance),
                                    window,
                                    cx,
                                );
                            })),
                    )
                    .child(
                        div()
                            .type_role(TypeRole::ModalTitle)
                            .text_color(rgb(p.text))
                            .child(if is_existing_custom {
                                "Edit Theme"
                            } else {
                                "New Theme"
                            }),
                    )
                    .when(is_dirty, |d| {
                        d.child(pill(
                            "Unsaved",
                            None,
                            p.warning,
                            with_alpha(p.warning, 0.14),
                        ))
                    }),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(
                        ghost_button("theme-editor-revert", "Revert", Some(IconName::RotateCcw))
                            .disabled(!is_dirty)
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.revert_theme_editor(window, cx);
                            })),
                    )
                    .child(
                        outline_button("theme-editor-export", "Export JSON", Some(IconName::Download))
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.export_theme_editor(window, cx);
                            })),
                    )
                    .child(
                        outline_button("theme-editor-save-copy", "Save as Copy", Some(IconName::Copy))
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.save_theme_editor(true, window, cx);
                            })),
                    )
                    .child(
                        primary_button("theme-editor-save", "Save", Some(IconName::Check))
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.save_theme_editor(false, window, cx);
                            })),
                    ),
            );

        let kind_switch = segmented_switch(
            p,
            [
                (ThemeKind::Dark, "theme-editor-kind-dark", "Dark"),
                (ThemeKind::Light, "theme-editor-kind-light", "Light"),
            ]
            .into_iter()
            .map(|(kind, id, label)| {
                MantaButton::new(id)
                    .label(label)
                    .ghost()
                    .selected(draft.state.current.kind == kind)
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        let preview = if let Some(draft) = &mut this.theme_editor_draft {
                            draft.state.set_kind(kind);
                            Some(draft.state.current.clone())
                        } else {
                            None
                        };
                        if let Some(def) = preview {
                            this.theme_editor_notice = None;
                            this.theme_editor_error = None;
                            apply_preview_theme(def, window, cx);
                            cx.notify();
                        }
                    }))
            }),
        );

        let identity_card = Self::card(p)
            .child(Self::card_row(
                "Theme Name",
                Some("Displayed in the Theme Gallery and saved as a JSON filename slug.".into()),
                div()
                    .w(ui_rem(240.))
                    .child(Input::new(&draft.name_input).manta_input(InputSize::Regular)),
                false,
                p,
            ))
            .child(Self::card_row(
                "Base Mode",
                Some("Determines dark/light derivation defaults and System slot pairing.".into()),
                kind_switch,
                true,
                p,
            ));

        let aa_badge = |label: &'static str, fg: u32, bg: u32| {
            let ratio = contrast(fg, bg);
            let pass = ratio >= 4.5;
            let color = if pass { p.success } else { p.warning };
            let text = if pass {
                format!("{label} {ratio:.1}:1 AA")
            } else {
                format!("{label} {ratio:.1}:1 Low")
            };
            pill(text, None, color, with_alpha(color, 0.14))
        };

        let comment_color = draft
            .state
            .current
            .overrides
            .sql_comment
            .unwrap_or(preview_p.muted);

        let preview_card = Self::card(p)
            .child(
                div()
                    .px_4()
                    .py_2p5()
                    .border_b_1()
                    .border_color(rgb(dialog_border(p)))
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .text_role(TypeRole::Body)
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(p.text))
                            .child("Live Preview"),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_1p5()
                            .child(aa_badge("Text/Panel", preview_p.text, preview_p.panel))
                            .child(aa_badge("Muted/Selected", preview_p.muted, preview_p.selected))
                            .child(aa_badge(
                                "Accent/OnAccent",
                                preview_p.on_accent,
                                preview_p.accent_fill,
                            )),
                    ),
            )
            .child(
                div()
                    .p_3()
                    .bg(rgb(preview_p.bg))
                    .flex()
                    .items_stretch()
                    .gap_3()
                    .child(
                        div()
                            .w(ui_rem(140.))
                            .flex_none()
                            .corner_md()
                            .border_1()
                            .border_color(rgb(preview_p.border))
                            // The app paints its sidebar with the canvas, not `p.sidebar`.
                            .bg(rgb(canvas_color(&preview_p)))
                            .p_2()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .type_role(TypeRole::GroupLabel)
                                    .text_color(rgb(preview_p.muted))
                                    .child("TABLES"),
                            )
                            .child(
                                div()
                                    .px_2()
                                    .py_1()
                                    .corner_sm()
                                    .bg(rgb(preview_p.selected))
                                    .text_role(TypeRole::Secondary)
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(preview_p.text))
                                    .child("invoices"),
                            )
                            .child(
                                div()
                                    .px_2()
                                    .py_1()
                                    .type_role(TypeRole::Secondary)
                                    .text_color(rgb(preview_p.muted))
                                    .child("customers"),
                            ),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .child(
                                div()
                                    .corner_md()
                                    .border_1()
                                    .border_color(rgb(preview_p.border))
                                    .overflow_hidden()
                                    .child(
                                        div()
                                            .px_2p5()
                                            .py_1()
                                            .bg(rgb(preview_p.thead))
                                            .border_b_1()
                                            .border_color(rgb(preview_p.grid_line))
                                            .flex()
                                            .items_center()
                                            .gap_4()
                                            .type_role(TypeRole::ColHeader)
                                            .text_color(rgb(preview_p.text))
                                            .child("id")
                                            .child("status")
                                            .child("total"),
                                    )
                                    .child(
                                        div()
                                            .px_2p5()
                                            .py_1()
                                            .bg(rgb(preview_p.panel))
                                            .flex()
                                            .items_center()
                                            .gap_4()
                                            .font_family(mono.clone())
                                            .type_role(TypeRole::Secondary)
                                            .child(div().text_color(rgb(preview_p.text)).child("42"))
                                            .child(
                                                div()
                                                    .px_1p5()
                                                    .corner_sm()
                                                    .bg(with_alpha(
                                                        preview_p.staged,
                                                        preview_p.staged_bg_alpha,
                                                    ))
                                                    .border_1()
                                                    .border_color(with_alpha(
                                                        preview_p.staged,
                                                        preview_p.staged_border_alpha,
                                                    ))
                                                    .text_color(rgb(preview_p.staged_text))
                                                    .child("paid"),
                                            )
                                            .child(
                                                div().text_color(rgb(preview_p.muted)).child("$128.00"),
                                            ),
                                    ),
                            )
                            .child(
                                div()
                                    .px_2p5()
                                    .py_1p5()
                                    .corner_md()
                                    .border_1()
                                    .border_color(rgb(preview_p.border))
                                    .bg(rgb(preview_p.panel))
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap_2()
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .font_family(mono.clone())
                                            .type_role(TypeRole::Secondary)
                                            .flex()
                                            .items_center()
                                            .gap_1()
                                            .child(
                                                div()
                                                    .text_color(rgb(draft.state.current.core.sql_keyword))
                                                    .child("SELECT"),
                                            )
                                            .child(div().text_color(rgb(preview_p.text)).child("id,"))
                                            .child(
                                                div()
                                                    .text_color(rgb(draft.state.current.core.sql_string))
                                                    .child("'paid'"),
                                            )
                                            .child(
                                                div()
                                                    .text_color(rgb(draft.state.current.core.sql_keyword))
                                                    .child("FROM"),
                                            )
                                            .child(div().text_color(rgb(preview_p.text)).child("invoices"))
                                            .child(
                                                div()
                                                    .text_color(rgb(comment_color))
                                                    .child("-- active"),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .px_2p5()
                                            .py_1()
                                            .corner_md()
                                            .bg(rgb(preview_p.accent_fill))
                                            .text_role(TypeRole::Micro)
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(rgb(preview_p.on_accent))
                                            .child("Apply"),
                                    ),
                            ),
                    ),
            );

        let swatch_groups: [(&'static str, &[CoreColorField]); 3] = [
            (
                "Surfaces",
                &[
                    CoreColorField::Bg,
                    CoreColorField::Sidebar,
                    CoreColorField::Panel,
                    CoreColorField::Border,
                ],
            ),
            (
                "Text & Accent",
                &[
                    CoreColorField::Text,
                    CoreColorField::Muted,
                    CoreColorField::Accent,
                ],
            ),
            (
                "Semantics & SQL Syntax",
                &[
                    CoreColorField::Success,
                    CoreColorField::Warning,
                    CoreColorField::Danger,
                    CoreColorField::SqlKeyword,
                    CoreColorField::SqlString,
                ],
            ),
        ];

        let group_sections = swatch_groups.into_iter().map(|(group_title, fields)| {
            let rows = fields.iter().enumerate().map(|(idx, field)| {
                let sw = draft.swatch(*field);
                let rgb_val = field.get(&draft.state.current.core);
                div()
                    .px_4()
                    .py_2p5()
                    .when(idx > 0, |d| d.border_t_1().border_color(rgb(dialog_border(p))))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_4()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2p5()
                            .child(
                                div()
                                    .w(ui_rem(14.))
                                    .h(ui_rem(14.))
                                    .corner_sm()
                                    .bg(rgb(rgb_val))
                                    .border_1()
                                    .border_color(rgb(dialog_border(p))),
                            )
                            .child(
                                div()
                                    .text_role(TypeRole::Body)
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(p.text))
                                    .child(field.label()),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .w(ui_rem(96.))
                                    .font_family(mono.clone())
                                    .child(
                                        Input::new(&sw.hex_input).manta_input(InputSize::Regular),
                                    ),
                            )
                            .child(
                                ColorPicker::new(&sw.picker)
                                    .small()
                                    .accessibility_label(field.label()),
                            ),
                    )
            });

            div()
                .flex()
                .flex_col()
                .child(Self::section_header(group_title, None, None, None, p))
                .child(Self::card(p).children(rows))
        });

        div()
            .flex()
            .flex_col()
            .gap(ui_rem(26.))
            .child(header)
            .when_some(self.theme_editor_error.clone(), |d, err| {
                d.child(warning_banner(p.danger, err))
            })
            .when_some(self.theme_editor_notice.clone(), |d, msg| {
                d.child(warning_banner(p.success, msg))
            })
            .child(identity_card)
            .child(preview_card)
            .children(group_sections)
    }

    // ─── Section 6: Data Grid & Explorer ──────────────────────────────────────

    fn render_grid_section(&self, p: &Palette, cx: &mut Context<Self>) -> Div {
        let page_size_switch = segmented_switch(
            p,
            PageSize::ALL.into_iter().map(|ps| {
                let id = SharedString::from(format!("settings-pagesize-{}", ps.as_usize()));
                let label = SharedString::from(ps.as_usize().to_string());
                MantaButton::new(id)
                    .label(label)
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
                MantaButton::new(id)
                    .label(limit.label())
                    .ghost()
                    .selected(self.query_row_limit == limit)
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.query_row_limit = limit;
                        cx.emit(SettingsEvent::SetQueryRowLimit(limit));
                        cx.notify();
                    }))
            }),
        );

        div()
            .flex()
            .flex_col()
            .gap(ui_rem(26.))
            .child(Self::page_hero(
                "Data Grid & Explorer",
                "Control pagination and SQL query row caps.",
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
                        )),
                ),
        )
    }

    // ─── Section 7: Query History ─────────────────────────────────────────────

    fn render_history_section(&self, p: &Palette, cx: &mut Context<Self>) -> Div {
        let paused_switch = MantaSwitch::new("settings-history-paused")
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
                MantaButton::new(id)
                    .label(label)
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
            .gap(ui_rem(26.))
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
                            .type_role(TypeRole::Secondary)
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
        let themes_dir_str = self
            .paths
            .themes_dir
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
            ("Custom Themes", themes_dir_str),
            ("Table Preferences", table_prefs_str),
            ("Query History DB", history_db_str),
            ("Agent Session Bundles", sessions_str),
            ("Isolated AI Accounts", accounts_str),
        ];

        div()
            .flex()
            .flex_col()
            .gap(ui_rem(26.))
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
                                .when(idx > 0, |d| d.border_t_1().border_color(rgb(dialog_border(p))))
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
                                                .text_role(TypeRole::Body)
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(rgb(p.text))
                                                .child(label),
                                        )
                                        .child(
                                            div()
                                                .font_family(mono.clone())
                                                .type_role(TypeRole::Micro)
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
        .corner_md()
        .border_1()
        .border_color(with_alpha(color, 0.35))
        .bg(with_alpha(color, 0.1))
        .type_role(TypeRole::Secondary)
        .text_color(rgb(color))
        .child(text)
}

impl Render for SettingsPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette(cx);
        let corners = window_frame::chrome(window).corners;
        let viewport = window.viewport_size();

        let body_content = if !self.search_query.trim().is_empty() {
            self.render_search_results(&p, cx)
        } else {
            match self.route.section {
                SettingsSection::Agents => match self.route.agent_detail {
                    Some(agent) => self.render_agent_detail(agent, &p, cx),
                    None => self.render_agents_master(&p, cx),
                },
                SettingsSection::Accounts => self.render_accounts_section(&p, cx),
                SettingsSection::Usage => self.render_usage_section(&p, cx),
                SettingsSection::McpServer => self.render_mcp_section(&p, cx),
                SettingsSection::Appearance => {
                    if self.route.theme_editor && self.theme_editor_draft.is_some() {
                        self.render_theme_editor(&p, cx)
                    } else {
                        self.render_appearance_section(&p, cx)
                    }
                }
                SettingsSection::DataGrid => self.render_grid_section(&p, cx),
                SettingsSection::QueryHistory => self.render_history_section(&p, cx),
                SettingsSection::Storage => self.render_storage_section(&p, cx),
            }
        };

        div()
            .id("settings-full-page")
            .track_focus(&self.focus)
            .focus_trap("settings-page-trap", &self.focus)
            .on_action(cx.listener(|this, _: &CloseOverlay, window, cx| {
                this.handle_escape_action(window, cx);
            }))
            .on_action(cx.listener(|this, _: &Escape, window, cx| {
                this.handle_escape_action(window, cx);
            }))
            .on_action(cx.listener(|this, _: &Cancel, window, cx| {
                this.handle_escape_action(window, cx);
            }))
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                let is_find = ev.keystroke.key == "f"
                    && (ev.keystroke.modifiers.control || ev.keystroke.modifiers.platform);
                if is_find {
                    this.search_input.focus_handle(cx).focus(window, cx);
                    cx.stop_propagation();
                }
            }))
            .absolute()
            .top(px(0.))
            .left_0()
            .right_0()
            .bottom_0()
            // Presses must not reach the shell beneath (drag areas, tab row, panes).
            .occlude()
            .bg(rgba(BACKDROP_RGBA))
            // The scrim covers the whole window, so it rounds the window's corners itself.
            .rounded_tl(px(corners.top_left))
            .rounded_tr(px(corners.top_right))
            .rounded_bl(px(corners.bottom_left))
            .rounded_br(px(corners.bottom_right))
            .flex()
            .items_center()
            .justify_center()
            // A press on the scrim outside the dialog closes it unless input would be lost;
            // popovers occlude the scrim, so presses on them never land here.
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _: &MouseDownEvent, window, cx| {
                    if !window.default_prevented() && !this.has_unsaved(cx) {
                        this.close_settings(window, cx);
                    }
                }),
            )
            .child(
                div()
                    .id("settings-dialog")
                    .w(ui_rem(DIALOG_WIDTH))
                    .max_w(viewport.width - px(80.))
                    .h(ui_rem(DIALOG_HEIGHT))
                    .max_h(viewport.height - px(80.))
                    .corner_lg()
                    .border_1()
                    .border_color(rgb(dialog_border(&p)))
                    .bg(rgb(dialog_fill(&p)))
                    .shadow_lg()
                    .text_color(rgb(p.text))
                    .flex()
                    .overflow_hidden()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(self.render_sidebar(&p, cx))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .flex()
                            .flex_col()
                            .children(self.render_breadcrumb(&p, cx))
                            .child(
                                div()
                                    .id("settings-page-scroll")
                                    .flex_1()
                                    .min_h_0()
                                    .overflow_y_scroll()
                                    .px(ui_rem(28.))
                                    .py(ui_rem(22.))
                                    .child(div().w_full().pb_4().child(body_content)),
                            ),
                    ),
            )
    }
}

/// The CLI inputs hold text that differs from the saved override, as "Save CLI Config" would
/// store it (trimmed).
fn cli_inputs_differ(saved: &BuiltInAgentOverride, bin: &str, args: &str) -> bool {
    let saved_bin = saved.binary_path.as_ref().map(|p| p.to_string_lossy()).unwrap_or_default();
    bin.trim() != saved_bin.trim() || args.trim() != saved.extra_args.trim()
}

#[cfg(test)]
mod tests {
    use super::cli_inputs_differ;
    use manta_core::agent::BuiltInAgentOverride;
    use manta_app::settings_state::{
        SettingsRoute, SettingsSection, ThemeEditorDraftState, escape_settings_route,
        navigate_settings_route,
    };
    use manta_app::ui::theme_catalog::{CoreColorField, apply_core_edit, find_built_in};

    #[test]
    fn draft_from_built_in_starts_in_memory_without_existing_id() {
        let dracula = find_built_in("dracula").expect("dracula built-in preset exists");
        let draft = ThemeEditorDraftState::from_customize(&dracula, &[]);

        assert_eq!(draft.existing_id, None);
        assert_eq!(draft.current.name, "Dracula Copy");
        assert!(!draft.current.built_in);
        assert_eq!(draft.initial, draft.current);
    }

    #[test]
    fn draft_revert_restores_initial_snapshot() {
        let manta_dark = find_built_in("manta-dark").expect("manta-dark built-in preset exists");
        let mut draft = ThemeEditorDraftState::from_customize(&manta_dark, &[]);
        let initial_core = draft.initial.core;
        let initial_overrides = draft.initial.overrides.clone();

        apply_core_edit(&mut draft.current, CoreColorField::Bg, 0x101112);
        apply_core_edit(&mut draft.current, CoreColorField::Accent, 0x3366ff);
        assert_ne!(draft.current.core, initial_core);
        assert_ne!(draft.current.overrides, initial_overrides);

        draft.revert();
        assert_eq!(draft.current.core, initial_core);
        assert_eq!(draft.current.overrides, initial_overrides);
    }

    #[test]
    fn leaving_theme_editor_route_clears_draft() {
        let dracula = find_built_in("dracula").expect("dracula built-in preset exists");

        // Leaving via section switch clears draft and signals clear_preview_theme.
        let mut route = SettingsRoute::theme_editor();
        let mut query = "bg".to_string();
        let mut draft = Some(ThemeEditorDraftState::from_customize(&dracula, &[]));
        let clear_preview = navigate_settings_route(
            &mut route,
            &mut query,
            &mut draft,
            SettingsRoute::section(SettingsSection::DataGrid),
        );
        assert!(clear_preview);
        assert!(!route.theme_editor);
        assert_eq!(route.section, SettingsSection::DataGrid);
        assert!(draft.is_none());

        // Leaving via Esc (after clearing active search query first) resets route.theme_editor = false
        // and signals clear_preview_theme.
        let mut route = SettingsRoute::theme_editor();
        let mut query = "accent".to_string();
        let mut draft = Some(ThemeEditorDraftState::from_customize(&dracula, &[]));

        let (consumed, clear_preview) = escape_settings_route(&mut query, &mut route, &mut draft);
        assert!(consumed);
        assert!(!clear_preview);
        assert!(route.theme_editor);
        assert!(draft.is_some());

        let (consumed, clear_preview) = escape_settings_route(&mut query, &mut route, &mut draft);
        assert!(consumed);
        assert!(clear_preview);
        assert!(!route.theme_editor);
        assert_eq!(route.section, SettingsSection::Appearance);
        assert!(draft.is_none());
    }

    #[test]
    fn cli_inputs_differ_ignores_whitespace_and_flags_real_edits() {
        let saved = BuiltInAgentOverride {
            binary_path: Some("/usr/bin/claude".into()),
            extra_args: "--verbose".into(),
            ..Default::default()
        };
        assert!(!cli_inputs_differ(&saved, " /usr/bin/claude ", "--verbose\n"));
        assert!(cli_inputs_differ(&saved, "/opt/claude", "--verbose"));
        assert!(cli_inputs_differ(&saved, "/usr/bin/claude", ""));
        assert!(!cli_inputs_differ(&BuiltInAgentOverride::default(), "", "  "));
        assert!(cli_inputs_differ(&BuiltInAgentOverride::default(), "claude", ""));
    }
}
