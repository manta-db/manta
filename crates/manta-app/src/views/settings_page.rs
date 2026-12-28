//! Settings dialog, centered over a dimmed, click-to-close backdrop:
//! - Dialog `min(880, window − 80)` × `min(640, window − 80)`.
//! - 190px left nav: `Settings` title with a close button, then six flat sections
//!   (Appearance, Agents, Accounts, MCP, Data, License, Updates).
//! - Scrolling page: a stack of groups (heading, rounded card of rows, optional caption); each
//!   row is title + muted description on the left, the control on the right. An agent's row
//!   expands in place; the theme editor is a sub-page that starts with a "← Appearance" link.

use manta_app::i18n::tr;
use manta_app::trf;
use manta_app::ui::chrome::CornerExt as _;
use manta_app::ui::components::{InputSize, MantaInputExt as _};
use std::collections::{HashMap, HashSet};
use std::cell::Cell;
use std::time::Duration;
use std::rc::Rc;
use std::path::PathBuf;

use gpui_kit::assets::IconName;
use gpui_kit::base::FocusTrapElement as _;
use gpui_kit::base::actions::Cancel;
use manta_app::ui::button::{ButtonSize, MantaButton};
use gpui_kit::component::color_picker::{ColorPicker, ColorPickerEvent, ColorPickerState};
use gpui_kit::component::input::{Escape, Input, InputEvent, InputState};
use gpui_kit::component::popover::Popover;
use manta_app::ui::switch::MantaSwitch;
use gpui_kit::component::{Icon, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use manta_app::i18n::Language;
use manta_app::license;
use manta_app::update::fetch::Channel;
use manta_app::update::model::effective_channel;
use manta_app::update::version::VERSION;
use manta_app::account_login::LoginView;
use manta_app::mcp::{McpClientPreset, client_snippet};
use manta_app::settings_state::{
    AgentsPopover, RevertAction, SettingsRoute, SettingsSection, ThemeEditorDraftState,
    UpdateStatusLine, agent_to_commit, default_agent_options, escape_settings_route,
    format_hex_rgb, navigate_settings_route, next_agents_popover, parse_hex_rgb,
    step_mono_font_size, step_ui_scale,
};
use manta_app::ui::brand::{agent_accent_color, agent_icon};
use manta_app::ui::chrome::{BACKDROP_RGBA, TypeStyleExt as _, ui_rem};
use manta_app::ui::components::{
    access_pill, danger_button, engine_badge, env_dot, ghost_button, icon_button, outline_button,
    pill, popover_frame, primary_button,
};
use manta_app::ui::menu::{DropdownMenuExt as _, MenuItem};
use manta_app::ui::prefs::{
    AiAgentPrefs, AiUsagePrefs, HistoryRetentionDays, PageSize, QueryRowLimit, ThemePref, UiPrefs,
    UsageDisplayMode, UsagePopoverDensity,
};
use manta_app::ui::shortcuts::CloseOverlay;
use manta_app::ui::theme_catalog::{
    CoreColorField, ThemeDefinition, ThemeKind, derive_palette,
};
use manta_app::ui::theme_runtime::{
    active_theme_def, adopt_custom_theme, all_themes, apply_preview_theme, clear_preview_theme,
    current_ui_prefs, forget_custom_theme, hsla_from_rgb, mono_font,
    mono_font_size, palette, save_custom_theme_and_activate, set_theme_selection, themes_dir,
    ui_scale, with_alpha,
};
use manta_app::ui::theme_store::{
    delete_custom_theme, export_theme_json, save_custom_theme, slugify_theme_id,
};
use manta_app::ui::theme_vscode::import_theme_json;
use manta_app::ui::tokens::{
    DEFAULT_MONO_FONT_SIZE, GridDensity, MAX_MONO_FONT_SIZE, MIN_MONO_FONT_SIZE, Palette,
    TypeRole, UiScale, canvas_color, contrast, control_fill, dialog_border, dialog_fill,
    dialog_hover,
};
use manta_app::usage_state::{
    UsageStore, format_snapshot_compact, headline_metric_badge, meter_tone,
    visual_fill_fraction,
};
use manta_core::agent::{
    AgentId, AgentPermissionMode, BuiltInAgent, BuiltInAgentOverride, CustomAgentProfile,
    builtin_command_preview, permission_launch_effect,
};
use manta_core::agent_account::{
    current_user_home, isolation_env_label, resolve_provider_accounts, supports_multi_account,
};
use manta_core::connection::ConnectionConfig;

use crate::views::usage_bar::{
    agent_icon_tile, meter_color, progress_track, render_stacked_progress_rows,
};
use crate::views::window_frame;

/// Called with the segment a `segmented` picker was clicked on.
type OnPick<T> = Rc<dyn Fn(&T, &mut Window, &mut App)>;
type OnPickPermission =
    Rc<dyn Fn(Option<AgentPermissionMode>, &mut SettingsPage, &mut Context<SettingsPage>)>;

const SIDEBAR_WIDTH: f32 = 190.;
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
    pub agent_cross_connection: bool,
    pub connected_ids: HashSet<String>,
}

pub enum SettingsEvent {
    UpdateAutoCheck(bool),
    UpdateChannel(Channel),
    CheckForUpdates,
    SetLanguage(Option<Language>),
    SetTheme(ThemePref),
    SetThemeSelection {
        id: String,
        kind: ThemeKind,
    },
    SetUiScale(UiScale),
    SetMonoFontSize(f32),
    ThemeCatalogChanged,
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
    /// Stop the background sign-in in progress.
    CancelAccountLogin,
    ToggleMcpEnabled(bool),
    ToggleMcpConnection(String),
    ToggleAgentCrossConnection(bool),
    RegenerateMcpToken,
    Closed,
}

impl EventEmitter<SettingsEvent> for SettingsPage {}

pub struct SettingsPage {
    route: SettingsRoute,
    /// The theme editor has a change not yet written; `theme_save_task` writes it 300ms later.
    theme_save_pending: bool,
    theme_save_task: Option<Task<()>>,
    /// Last queued theme-file write or delete; each new one waits for it, so they land in order.
    theme_io: Option<Task<()>>,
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
    update_auto_check: bool,
    update_channel: Channel,
    update_status: UpdateStatusLine,
    usage_store: UsageStore,
    detected_agents: HashMap<BuiltInAgent, Option<PathBuf>>,
    builtin_bin_input: Entity<InputState>,
    builtin_args_input: Entity<InputState>,
    /// Commit program/arguments on Enter or blur.
    _cli_subs: [Subscription; 2],
    /// Not installed shows its first rows until "more" is clicked.
    show_all_not_installed: bool,
    /// Open dropdown popover on the Agents page (at most one at a time).
    agents_popover: Option<AgentsPopover>,
    page_scroll: ScrollHandle,
    /// Set when an agent is opened; the expanded block scrolls itself into view once.
    reveal_agent: Rc<Cell<bool>>,
    new_profile_name: Entity<InputState>,
    new_profile_cmd: Entity<InputState>,
    /// The background sign-in in progress, and the last one's error (per provider).
    account_login: Option<LoginView>,
    account_login_error: Option<(BuiltInAgent, String)>,
    /// The account whose name is being edited, and its input (Enter or leaving it saves).
    renaming: Option<(BuiltInAgent, String)>,
    rename_input: Entity<InputState>,
    license_input: Entity<InputState>,
    license_error: Option<String>,
    license_busy: Option<&'static str>,
    license_manage_url: Option<String>,
    _license_sub: Subscription,
    _rename_sub: Subscription,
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
        let builtin_bin_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr("Optional custom binary path…"))
        });
        let builtin_args_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(tr("Extra CLI args (supports {{skill_file}}, {{mcp_config}})"))
        });
        let _cli_subs = [&builtin_bin_input, &builtin_args_input].map(|input| {
            cx.subscribe(input, |this, _, ev: &InputEvent, cx| {
                if matches!(ev, InputEvent::PressEnter { .. } | InputEvent::Blur)
                    && let Some(agent) = this.route.agent_detail
                {
                    this.commit_cli_inputs(agent, cx);
                }
            })
        });
        let new_profile_name =
            cx.new(|cx| InputState::new(window, cx).placeholder(tr("Profile name")));
        let new_profile_cmd = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(r#"Command (e.g. amp --context "{{skill_file}}")"#)
        });
        let rename_input =
            cx.new(|cx| InputState::new(window, cx).placeholder(tr("Leave empty to use the email")));
        let _rename_sub = cx.subscribe(&rename_input, |this, _, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::PressEnter { .. } | InputEvent::Blur) {
                this.commit_rename(cx);
            }
        });

        let license_input =
            cx.new(|cx| InputState::new(window, cx).placeholder(tr("Paste your license key")));
        let _license_sub = cx.subscribe(&license_input, |this, _, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::Change) {
                let cleared_err = this.license_error.take().is_some();
                let cleared_url = this.license_manage_url.take().is_some();
                if cleared_err || cleared_url {
                    cx.notify();
                }
            }
        });

        let active_def = active_theme_def(cx);
        let mut page = Self {
            route: initial_route,
            confirm_delete_theme: None,
            theme_save_pending: false,
            theme_save_task: None,
            theme_io: None,
            theme_import_error: None,
            theme_imported_banner: None,
            theme_editor_draft: None,
            theme_editor_error: None,
            theme_editor_notice: None,
            default_page_size: prefs.default_page_size,
            query_row_limit: prefs.query_row_limit,
            history_paused: prefs.history_paused,
            history_retention_days: prefs.history_retention_days,
            ai_agents: prefs.ai_agents.clone(),
            ai_usage: prefs.ai_usage,
            update_auto_check: prefs.updates.auto_check,
            update_channel: effective_channel(prefs.updates.channel, VERSION).0,
            update_status: UpdateStatusLine::default(),
            usage_store,
            detected_agents,
            builtin_bin_input,
            builtin_args_input,
            _cli_subs,
            show_all_not_installed: false,
            agents_popover: None,
            page_scroll: ScrollHandle::new(),
            reveal_agent: Rc::new(Cell::new(initial_route.agent_detail.is_some())),
            new_profile_name,
            new_profile_cmd,
            account_login: None,
            account_login_error: None,
            renaming: None,
            rename_input,
            _rename_sub,
            license_input,
            license_error: None,
            license_busy: None,
            license_manage_url: None,
            _license_sub,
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
        if let Some(agent) = agent_to_commit(&self.route, &route) {
            self.commit_cli_inputs(agent, cx);
        }
        let exited_editor = {
            let mut draft_state = self.theme_editor_draft.as_ref().map(|d| d.state.clone());
            let mut next_route = self.route;
            let exited = navigate_settings_route(
                &mut next_route,
                &mut draft_state,
                route,
            );
            self.route = next_route;
            exited
        };
        if exited_editor {
            self.flush_theme_autosave(window, cx);
            self.theme_editor_draft = None;
            self.theme_editor_error = None;
            self.theme_editor_notice = None;
            clear_preview_theme(window, cx);
        }
        self.commit_rename(cx);
        self.agents_popover = None;
        self.confirm_reset_layouts = false;
        self.confirm_delete_theme = None;
        self.mcp_confirm_regen = false;
        if let Some(agent) = route.agent_detail {
            self.load_agent_inputs(agent, window, cx);
            self.reveal_agent.set(true);
        }
        if route.theme_editor && self.theme_editor_draft.is_none() {
            let active = active_theme_def(cx);
            self.open_theme_editor(&active, true, window, cx);
            return;
        }
        cx.notify();
    }

    /// Input a scrim click would throw away: an account name being edited, or agent CLI edits
    /// not yet committed (Enter or leaving the field commits them). Theme edits save on close.
    fn has_unsaved(&self, cx: &App) -> bool {
        self.renaming.is_some()
            || self.route.agent_detail.is_some_and(|agent| {
                cli_inputs_differ(
                    &self.ai_agents.builtin_override(agent),
                    &self.builtin_bin_input.read(cx).value(),
                    &self.builtin_args_input.read(cx).value(),
                )
            })
    }

    fn close_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.agents_popover = None;
        if let Some(agent) = self.route.agent_detail {
            self.commit_cli_inputs(agent, cx);
        }
        self.flush_theme_autosave(window, cx);
        // Writes still queued finish after the dialog is gone.
        if let Some(io) = self.theme_io.take() {
            io.detach();
        }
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
            prompt: Some(tr("Import Theme (.json / VS Code JSONC)").into()),
        });
        let bg = cx.background_executor().clone();
        cx.spawn_in(window, async move |this, cx| {
            let path = match rx.await {
                Ok(Ok(Some(paths))) => paths.into_iter().next(),
                Ok(Err(err)) => {
                    this.update(cx, |this, cx| {
                        this.theme_import_error =
                            Some(trf!("Could not open theme file picker: {err}", err = err));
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
                        this.theme_import_error = Some(trf!("Could not read {path}: {err}", path = path.display(), err = err));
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

        let name_input = cx.new(|cx| InputState::new(window, cx).placeholder(tr("Theme name")));
        name_input.update(cx, |inp, cx| inp.set_value(state.current.name.clone(), window, cx));
        let _name_sub = cx.subscribe_in(
            &name_input,
            window,
            |this, input, ev: &InputEvent, window, cx| {
                let Some(draft) = &mut this.theme_editor_draft else {
                    return;
                };
                if matches!(ev, InputEvent::Change) {
                    draft.state.set_name(input.read(cx).value().to_string());
                    this.theme_editor_notice = None;
                    this.theme_editor_error = None;
                    this.schedule_theme_autosave(window, cx);
                    cx.notify();
                }
            },
        );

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
                        this.schedule_theme_autosave(window, cx);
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
                                this.schedule_theme_autosave(window, cx);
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
                                this.schedule_theme_autosave(window, cx);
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
        self.confirm_delete_theme = None;
        self.theme_imported_banner = None;
        self.theme_editor_error = None;
        self.theme_editor_notice = None;
        apply_preview_theme(preview_def, window, cx);
        cx.notify();
    }

    /// Marks the edited theme as changed; it is written 300ms after the last change.
    fn schedule_theme_autosave(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.theme_save_pending = true;
        self.theme_save_task = Some(cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(300)).await;
            this.update_in(cx, |this, window, cx| this.flush_theme_autosave(window, cx))
                .ok();
        }));
    }

    /// Writes a pending theme change and makes it the active theme. A built-in is copied only
    /// once the draft differs from it.
    fn flush_theme_autosave(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !std::mem::take(&mut self.theme_save_pending) {
            return;
        }
        self.theme_save_task = None;
        // Built-in ids too, so a renamed copy never takes a built-in's id.
        let taken: Vec<String> = all_themes(cx).into_iter().map(|t| t.id).collect();
        let Some(draft) = &mut self.theme_editor_draft else {
            return;
        };
        if !draft.state.should_autosave() {
            return;
        }
        let def = draft.state.autosave_def(&taken);
        let typed = draft.name_input.read(cx).value().trim().to_string();
        // Show the "(custom)" name the first save gave; leave a field being cleared alone.
        if !typed.is_empty() && typed != def.name {
            let name = def.name.clone();
            draft
                .name_input
                .update(cx, |inp, cx| inp.set_value(name, window, cx));
        }
        self.write_theme_file(def.clone(), cx);
        adopt_custom_theme(def, window, cx);
        cx.emit(SettingsEvent::ThemeCatalogChanged);
        cx.notify();
    }

    fn write_theme_file(&mut self, def: ThemeDefinition, cx: &mut Context<Self>) {
        let Some(dir) = themes_dir(cx) else {
            self.theme_editor_error = Some(tr("Custom themes directory is unavailable").into());
            return;
        };
        let what = trf!("Failed to save theme '{def}'", def = def.name);
        self.queue_theme_io(what, move || save_custom_theme(&dir, &def).map(|_| ()), cx);
    }

    /// Runs `op` on a background thread after every earlier queued theme write or delete.
    fn queue_theme_io(
        &mut self,
        what: String,
        op: impl FnOnce() -> std::io::Result<()> + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        let prev = self.theme_io.take();
        self.theme_io = Some(cx.spawn(async move |this, cx| {
            if let Some(prev) = prev {
                prev.await;
            }
            let res = cx.background_executor().spawn(async move { op() }).await;
            if let Err(err) = res {
                this.update(cx, |this, cx| {
                    this.theme_editor_error = Some(format!("{what}: {err}"));
                    cx.notify();
                })
                .ok();
            }
        }));
    }

    /// Deletes custom theme `id`: from memory now, from disk after queued writes.
    fn delete_custom_theme_queued(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dir) = themes_dir(cx) else {
            self.theme_editor_error = Some(tr("Custom themes directory is unavailable").into());
            return;
        };
        forget_custom_theme(&id, window, cx);
        let what = trf!("Failed to delete theme '{id}'", id = id);
        self.queue_theme_io(what, move || delete_custom_theme(&dir, &id), cx);
    }

    /// Puts the theme back as it was when the editor opened. A copy made from a built-in is
    /// deleted and the built-in selected again.
    fn revert_theme_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.theme_save_pending = false;
        self.theme_save_task = None;
        let Some(draft) = &mut self.theme_editor_draft else {
            return;
        };
        let action = draft.state.revert_action();
        draft.state.revert();
        match action {
            RevertAction::Nothing => {}
            RevertAction::Restore => {
                let def = draft.state.current.clone();
                self.write_theme_file(def.clone(), cx);
                adopt_custom_theme(def, window, cx);
            }
            RevertAction::DeleteCopy { copy_id, restore_id, kind } => {
                draft.state = ThemeEditorDraftState::from_customize(&draft.state.initial, &[]);
                self.delete_custom_theme_queued(copy_id, window, cx);
                set_theme_selection(&restore_id, kind, window, cx);
            }
        }
        let Some(draft) = &self.theme_editor_draft else {
            return;
        };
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
        self.theme_editor_notice = None;
        apply_preview_theme(snap, window, cx);
        cx.emit(SettingsEvent::ThemeCatalogChanged);
        cx.notify();
    }

    /// Saves the edited theme, then opens and saves a copy of it ("<Name> Copy").
    fn duplicate_theme_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.flush_theme_autosave(window, cx);
        let Some(source) = self.theme_editor_draft.as_ref().map(|d| d.state.current.clone()) else {
            return;
        };
        self.open_theme_editor(&source, true, window, cx);
        self.theme_save_pending = true;
        self.flush_theme_autosave(window, cx);
        if let Some(draft) = &self.theme_editor_draft {
            self.theme_editor_notice = Some(trf!("Duplicated as \"{current}\"", current = draft.state.current.name));
        }
    }

    /// Deletes the edited custom theme (after the confirm) and goes back to Appearance.
    fn delete_theme_editor(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        self.theme_save_pending = false;
        self.theme_save_task = None;
        self.confirm_delete_theme = None;
        self.delete_custom_theme_queued(id, window, cx);
        cx.emit(SettingsEvent::ThemeCatalogChanged);
        self.navigate(SettingsRoute::section(SettingsSection::Appearance), window, cx);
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
                            Some(trf!("Could not open export dialog: {err}", err = err));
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
                        Some(trf!("Exported to {path}", path = path.display()));
                    cx.notify();
                }
                Err(err) => {
                    this.theme_editor_error =
                        Some(trf!("Failed to export {path}: {err}", path = path.display(), err = err));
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

    pub fn sync_account_login(
        &mut self,
        view: Option<LoginView>,
        error: Option<(BuiltInAgent, String)>,
        cx: &mut Context<Self>,
    ) {
        if view.is_some() || error.is_some() {
            self.account_login_error = error;
        }
        self.account_login = view;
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

    pub fn sync_update_status(&mut self, status: UpdateStatusLine, cx: &mut Context<Self>) {
        self.update_status = status;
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
        if self.agents_popover.take().is_some() {
            cx.notify();
            return true;
        }
        if self.renaming.take().is_some() {
            cx.notify();
            return true;
        }
        if self.confirm_delete_theme.is_some() {
            self.confirm_delete_theme = None;
            cx.notify();
            return true;
        }
        if let Some(agent) = self.route.agent_detail {
            self.commit_cli_inputs(agent, cx);
        }
        let (consumed, clear_preview) = {
            let mut draft_state = self.theme_editor_draft.as_ref().map(|d| d.state.clone());
            escape_settings_route(&mut self.route, &mut draft_state)
        };
        if consumed {
            if clear_preview {
                self.flush_theme_autosave(window, cx);
                self.theme_editor_draft = None;
                self.theme_editor_error = None;
                self.theme_editor_notice = None;
                clear_preview_theme(window, cx);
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

    /// Saves the expanded agent's program and arguments when they differ from what is stored.
    fn commit_cli_inputs(&mut self, agent: BuiltInAgent, cx: &mut Context<Self>) {
        if cli_inputs_differ(
            &self.ai_agents.builtin_override(agent),
            &self.builtin_bin_input.read(cx).value(),
            &self.builtin_args_input.read(cx).value(),
        ) {
            self.save_builtin_override(agent, cx);
        }
    }

    /// Expands `agent`'s row on Agents, or collapses it if it is the expanded one. The row being
    /// left commits its inputs first.
    fn toggle_agent(&mut self, agent: BuiltInAgent, window: &mut Window, cx: &mut Context<Self>) {
        self.agents_popover = None;
        if let Some(open) = self.route.agent_detail {
            self.commit_cli_inputs(open, cx);
        }
        if self.route.agent_detail == Some(agent) {
            self.route.agent_detail = None;
            cx.notify();
        } else {
            self.navigate(SettingsRoute::agent_detail(agent), window, cx);
        }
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
            ov.permission_mode = None;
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

    /// Starts editing the name of managed account `id`.
    fn begin_rename(
        &mut self,
        provider: BuiltInAgent,
        id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.commit_rename(cx);
        let current = self
            .ai_agents
            .managed_accounts
            .iter()
            .find(|a| a.provider == provider && a.id == id)
            .map(|a| a.label.clone())
            .unwrap_or_default();
        self.rename_input
            .update(cx, |inp, cx| inp.set_value(current, window, cx));
        self.rename_input.focus_handle(cx).focus(window, cx);
        self.renaming = Some((provider, id));
        cx.notify();
    }

    /// Saves the name being edited; an empty name goes back to showing the email.
    fn commit_rename(&mut self, cx: &mut Context<Self>) {
        let Some((provider, id)) = self.renaming.take() else {
            return;
        };
        let label = self.rename_input.read(cx).value().trim().to_string();
        if let Some(acct) = self
            .ai_agents
            .managed_accounts
            .iter_mut()
            .find(|a| a.provider == provider && a.id == id)
            && acct.label != label
        {
            acct.label = label;
            self.emit_ai_agents(cx);
        }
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
            SettingsSection::Appearance => IconName::Palette,
            SettingsSection::Agents => IconName::Bot,
            SettingsSection::Accounts => IconName::Shield,
            SettingsSection::Mcp => IconName::Plug,
            SettingsSection::Data => IconName::Database,
            SettingsSection::License => IconName::KeyRound,
            SettingsSection::Updates => IconName::RefreshCw,
        }
    }

    // ─── Orca Card Primitives ─────────────────────────────────────────────────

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

    /// A group's heading: semibold title, an optional plain muted count, an optional control at
    /// the far right.
    fn heading(
        title: impl Into<SharedString>,
        count: Option<String>,
        trailing: Option<AnyElement>,
        p: &Palette,
    ) -> Div {
        div()
            .flex()
            .items_center()
            .gap(ui_rem(6.))
            .px(ui_rem(2.))
            .pb(ui_rem(8.))
            .text_role(TypeRole::Body)
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(rgb(p.text))
            .child(title.into())
            .when_some(count, |d, cnt| {
                d.child(
                    div()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(p.muted))
                        .child(cnt),
                )
            })
            .when_some(trailing, |d, t| {
                d.child(
                    div()
                        .ml_auto()
                        .font_weight(FontWeight::NORMAL)
                        .child(t),
                )
            })
    }

    /// Muted note under a group's card.
    fn caption(text: impl Into<SharedString>, p: &Palette) -> Div {
        div()
            .px(ui_rem(2.))
            .pt(ui_rem(8.))
            .type_role(TypeRole::Secondary)
            .line_height(ui_rem(17.))
            .text_color(rgb(p.muted))
            .child(text.into())
    }

    /// `− value +` with 28px buttons on the control fill.
    fn stepper(
        id: &'static str,
        value: impl Into<SharedString>,
        can_step: (bool, bool),
        on_minus: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
        on_plus: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
        p: &Palette,
    ) -> Div {
        let button = |suffix: &'static str, label: &'static str, enabled: bool| {
            div()
                .id(SharedString::from(format!("{id}-{suffix}")))
                .w(ui_rem(28.))
                .h(ui_rem(28.))
                .flex()
                .items_center()
                .justify_center()
                .text_color(rgb(p.muted))
                .when(enabled, |d| {
                    d.cursor_pointer()
                        .hover(|s| s.bg(rgb(dialog_hover(p))).text_color(rgb(p.text)))
                })
                .when(!enabled, |d| d.opacity(0.4))
                .child(label)
        };
        let (can_minus, can_plus) = can_step;
        div()
            .flex()
            .flex_none()
            .items_center()
            .corner_md()
            .overflow_hidden()
            .bg(rgb(control_fill(p)))
            .border_1()
            .border_color(rgb(dialog_border(p)))
            .child(button("minus", "−", can_minus).when(can_minus, |d| d.on_click(on_minus)))
            .child(
                div()
                    .w(ui_rem(54.))
                    .text_center()
                    .text_role(TypeRole::Body)
                    .text_color(rgb(p.text))
                    .child(value.into()),
            )
            .child(button("plus", "+", can_plus).when(can_plus, |d| d.on_click(on_plus)))
    }

    /// One-of-several picker: inset track, the chosen segment on the control fill.
    fn segmented<T: Copy + PartialEq + 'static>(
        id: &'static str,
        items: Vec<(T, SharedString)>,
        selected: T,
        on_pick: OnPick<T>,
        p: &Palette,
    ) -> Div {
        let border = dialog_border(p);
        let control = control_fill(p);
        let (text, muted) = (p.text, p.muted);
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(2.))
            .p(px(2.))
            .corner_md()
            .bg(rgb(p.bg))
            .border_1()
            .border_color(rgb(border))
            .children(items.into_iter().enumerate().map(|(i, (value, label))| {
                let on_pick = on_pick.clone();
                let active = value == selected;
                div()
                    .id(SharedString::from(format!("{id}-{i}")))
                    .px(ui_rem(10.))
                    .py(ui_rem(4.))
                    .corner_sm()
                    .border_1()
                    .type_role(TypeRole::Secondary)
                    .cursor_pointer()
                    .when(active, |d| {
                        d.bg(rgb(control)).border_color(rgb(border)).text_color(rgb(text))
                    })
                    .when(!active, |d| {
                        d.border_color(gpui_kit::transparent_black())
                            .text_color(rgb(muted))
                            .hover(|s| s.text_color(rgb(text)))
                    })
                    .on_click(move |_, window, cx| on_pick(&value, window, cx))
                    .child(label)
            }))
    }

    // ─── Nav & Breadcrumb ─────────────────────────────────────────────────────

    fn render_sidebar(&self, p: &Palette, cx: &mut Context<Self>) -> Div {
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
                            .child(tr("Settings")),
                    )
                    .child(
                        icon_button("settings-close-btn", IconName::Close, tr("Close (Esc)"))
                            .flex_none()
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.close_settings(window, cx);
                            })),
                    ),
            );

        let nav_items = SettingsSection::ALL.into_iter().map(|section| {
            let active = self.route.section == section;
            div()
                .id(SharedString::from(format!("settings-nav-{section:?}")))
                .px(ui_rem(10.))
                .py(ui_rem(7.))
                .corner_md()
                .flex()
                .items_center()
                .gap(ui_rem(10.))
                .text_role(TypeRole::SectionTitle)
                .cursor_pointer()
                .when(active, |d| d.bg(rgb(control_fill(p))).text_color(rgb(p.text)))
                .when(!active, |d| {
                    d.text_color(rgb(p.muted))
                        .hover(|s| s.bg(rgb(dialog_hover(p))).text_color(rgb(p.text)))
                })
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                    this.navigate(SettingsRoute::section(section), window, cx);
                }))
                .child(
                    Icon::new(Self::section_icon(section))
                        .size(ui_rem(15.))
                        .flex_none()
                        .when(active, |i| i.text_color(rgb(p.accent))),
                )
                .child(div().truncate().child(section.label()))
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
                    .children(nav_items),
            )
    }

    /// "← Appearance" link at the top of the theme editor; none elsewhere.
    fn render_back_link(&self, p: &Palette, cx: &mut Context<Self>) -> Option<Div> {
        let (label, parent) = if self.route.theme_editor {
            (tr("← Appearance"), SettingsSection::Appearance)
        } else {
            return None;
        };
        Some(
            div().flex().pb(ui_rem(12.)).child(
                div()
                    .id("settings-back-link")
                    .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                    .type_role(TypeRole::Secondary)
                    .text_color(rgb(p.muted))
                    .cursor_pointer()
                    .hover(|s| s.text_color(rgb(p.text)))
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        this.navigate(SettingsRoute::section(parent), window, cx);
                    }))
                    .child(label),
            ),
        )
    }

    // ─── Agents ───────────────────────────────────────────────────────────────

    fn permission_icon(mode: AgentPermissionMode) -> IconName {
        match mode {
            AgentPermissionMode::Ask => IconName::Shield,
            AgentPermissionMode::ApproveForMe => IconName::ShieldCheck,
            AgentPermissionMode::FullAccess => IconName::ShieldAlert,
            AgentPermissionMode::AgentDefault => IconName::Terminal,
        }
    }

    fn permission_color(mode: AgentPermissionMode, p: &Palette) -> u32 {
        match mode {
            AgentPermissionMode::FullAccess => p.warning,
            _ => p.text,
        }
    }

    fn render_default_agent_popover(&self, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let open = self.agents_popover == Some(AgentsPopover::DefaultAgent);
        let options = default_agent_options(&self.ai_agents, &self.detected_agents);
        let selected_opt = options
            .iter()
            .find(|o| o.id == self.ai_agents.default_agent)
            .unwrap_or(&options[0]);
        let trigger_icon = match &selected_opt.id {
            Some(AgentId::BuiltIn(b)) => {
                Icon::new(agent_icon(&AgentId::BuiltIn(*b))).text_color(rgb(agent_accent_color(*b)))
            }
            Some(id) => Icon::new(agent_icon(id)).text_color(rgb(p.muted)),
            None => Icon::new(IconName::Bot).text_color(rgb(p.muted)),
        };
        let trigger = MantaButton::new("settings-default-agent-trigger")
            .outline()
            .icon(trigger_icon)
            .label(selected_opt.label.clone())
            .dropdown_caret(true)
            .selected(open)
            .min_w(ui_rem(180.));

        let weak = cx.entity().downgrade();
        Popover::new("settings-default-agent-popover")
            .anchor(Anchor::TopRight)
            .open(open)
            .on_open_change(move |is_open, _, cx| {
                weak.update(cx, |this, cx| {
                    let next = next_agents_popover(
                        this.agents_popover,
                        AgentsPopover::DefaultAgent,
                        *is_open,
                    );
                    if this.agents_popover != next {
                        this.agents_popover = next;
                        cx.notify();
                    }
                })
                .ok();
            })
            .trigger(trigger)
            .map(|pop| popover_frame(pop, cx))
            .when(open, |pop| {
                let mut rows: Vec<AnyElement> = Vec::with_capacity(options.len() + 1);
                for (idx, opt) in options.into_iter().enumerate() {
                    if idx == 1 {
                        rows.push(
                            div()
                                .my_1()
                                .h(px(1.))
                                .bg(rgb(dialog_border(p)))
                                .into_any_element(),
                        );
                    }
                    let is_active = opt.id == self.ai_agents.default_agent;
                    let target = opt.id.clone();
                    let row_icon = match &opt.id {
                        Some(AgentId::BuiltIn(b)) => Icon::new(agent_icon(&AgentId::BuiltIn(*b)))
                            .size_3p5()
                            .flex_none()
                            .text_color(rgb(agent_accent_color(*b)))
                            .into_any_element(),
                        Some(id) => Icon::new(agent_icon(id))
                            .size_3p5()
                            .flex_none()
                            .text_color(rgb(p.muted))
                            .into_any_element(),
                        None => Icon::new(IconName::Bot)
                            .size_3p5()
                            .flex_none()
                            .text_color(rgb(p.muted))
                            .into_any_element(),
                    };
                    rows.push(
                        div()
                            .id(("settings-default-agent-opt", idx))
                            .px_2p5()
                            .py_1p5()
                            .corner_md()
                            .cursor_pointer()
                            .hover(|s| s.bg(rgb(dialog_hover(p))))
                            .flex()
                            .items_center()
                            .gap_2()
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.ai_agents.default_agent = target.clone();
                                this.agents_popover = None;
                                this.emit_ai_agents(cx);
                            }))
                            .child(
                                div()
                                    .w(px(6.))
                                    .h(px(6.))
                                    .flex_none()
                                    .rounded_full()
                                    .when(is_active, |d| d.bg(rgb(p.text))),
                            )
                            .child(row_icon)
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .type_role(TypeRole::Secondary)
                                    .text_color(rgb(p.text))
                                    .truncate()
                                    .child(opt.label),
                            )
                            .when_some(opt.note, |d, note| {
                                d.child(
                                    div()
                                        .type_role(TypeRole::Micro)
                                        .text_color(rgb(p.muted))
                                        .child(note),
                                )
                            })
                            .into_any_element(),
                    );
                }
                pop.child(
                    div()
                        .w(ui_rem(240.))
                        .flex()
                        .flex_col()
                        .children(rows),
                )
            })
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn render_permission_popover(
        &self,
        id: &'static str,
        key: AgentsPopover,
        selected: Option<AgentPermissionMode>,
        inherit_global: Option<AgentPermissionMode>,
        on_pick: OnPickPermission,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let open = self.agents_popover == Some(key);
        let effective = selected.or(inherit_global).unwrap_or_default();
        let trigger_label = match (selected, inherit_global) {
            (None, Some(global)) => trf!("Use default ({label})", label = tr(global.label())),
            (Some(mode), _) => tr(mode.label()).to_string(),
            (None, None) => tr(AgentPermissionMode::AgentDefault.label()).to_string(),
        };
        let tone = Self::permission_color(effective, p);
        let trigger = MantaButton::new((id, 0usize))
            .outline()
            .icon(Icon::new(Self::permission_icon(effective)).text_color(rgb(tone)))
            .label(trigger_label)
            .dropdown_caret(true)
            .selected(open)
            .when(effective == AgentPermissionMode::FullAccess, |b| {
                b.text_color(rgb(p.warning))
            });

        let weak = cx.entity().downgrade();
        Popover::new(id)
            .anchor(Anchor::TopRight)
            .open(open)
            .on_open_change(move |is_open, _, cx| {
                weak.update(cx, |this, cx| {
                    let next = next_agents_popover(this.agents_popover, key, *is_open);
                    if this.agents_popover != next {
                        this.agents_popover = next;
                        cx.notify();
                    }
                })
                .ok();
            })
            .trigger(trigger)
            .map(|pop| popover_frame(pop, cx))
            .when(open, |pop| {
                let mut rows: Vec<AnyElement> = Vec::new();
                if let Some(global) = inherit_global {
                    let is_active = selected.is_none();
                    let on_pick_inherit = on_pick.clone();
                    rows.push(
                        div()
                            .id((id, 100usize))
                            .px_2p5()
                            .py_1p5()
                            .corner_md()
                            .cursor_pointer()
                            .hover(|s| s.bg(rgb(dialog_hover(p))))
                            .flex()
                            .items_center()
                            .gap_2()
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.agents_popover = None;
                                on_pick_inherit(None, this, cx);
                            }))
                            .child(
                                div()
                                    .w(px(6.))
                                    .h(px(6.))
                                    .flex_none()
                                    .rounded_full()
                                    .when(is_active, |d| d.bg(rgb(p.text))),
                            )
                            .child(
                                Icon::new(Self::permission_icon(global))
                                    .size_3p5()
                                    .flex_none()
                                    .text_color(rgb(p.muted)),
                            )
                            .child(
                                div()
                                    .type_role(TypeRole::Secondary)
                                    .text_color(rgb(p.text))
                                    .child(trf!("Use default ({label})", label = tr(global.label()))),
                            )
                            .into_any_element(),
                    );
                    rows.push(
                        div()
                            .my_1()
                            .h(px(1.))
                            .bg(rgb(dialog_border(p)))
                            .into_any_element(),
                    );
                }

                for (idx, mode) in AgentPermissionMode::ALL_MENU_ORDER.into_iter().enumerate() {
                    if mode == AgentPermissionMode::AgentDefault {
                        rows.push(
                            div()
                                .my_1()
                                .h(px(1.))
                                .bg(rgb(dialog_border(p)))
                                .into_any_element(),
                        );
                    }
                    let is_active = selected == Some(mode);
                    let color = Self::permission_color(mode, p);
                    let on_pick_mode = on_pick.clone();
                    rows.push(
                        div()
                            .id((id, idx + 1))
                            .px_2p5()
                            .py_1p5()
                            .corner_md()
                            .cursor_pointer()
                            .hover(|s| s.bg(rgb(dialog_hover(p))))
                            .flex()
                            .items_center()
                            .gap_2()
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.agents_popover = None;
                                on_pick_mode(Some(mode), this, cx);
                            }))
                            .child(
                                div()
                                    .w(px(6.))
                                    .h(px(6.))
                                    .flex_none()
                                    .rounded_full()
                                    .when(is_active, |d| d.bg(rgb(p.text))),
                            )
                            .child(
                                Icon::new(Self::permission_icon(mode))
                                    .size_3p5()
                                    .flex_none()
                                    .text_color(rgb(color)),
                            )
                            .child(
                                div()
                                    .type_role(TypeRole::Secondary)
                                    .text_color(rgb(color))
                                    .child(tr(mode.label())),
                            )
                            .into_any_element(),
                    );
                }

                pop.child(
                    div()
                        .min_w(ui_rem(240.))
                        .flex()
                        .flex_col()
                        .children(rows),
                )
            })
            .into_any_element()
    }

    fn render_agents_page(&self, p: &Palette, cx: &mut Context<Self>) -> Div {
        let mono = mono_font(cx);
        let (installed, available) = agent_groups(&self.detected_agents);

        let global_perm_popover = self.render_permission_popover(
            "settings-global-perm-popover",
            AgentsPopover::GlobalPermissions,
            Some(self.ai_agents.permission_mode),
            None,
            Rc::new(|picked, this, cx| {
                this.ai_agents.permission_mode = picked.unwrap_or_default();
                this.emit_ai_agents(cx);
            }),
            p,
            cx,
        );

        let defaults_card = Self::card(p)
            .child(Self::card_row(
                tr("Default agent"),
                Some(tr("Opened first when clicking + or launching an AI agent tab.").into()),
                self.render_default_agent_popover(p, cx),
                false,
                p,
            ))
            .child(Self::card_row(
                tr("Permissions"),
                Some(
                    tr("What every agent may do without asking. You can set one agent differently below.")
                        .into(),
                ),
                global_perm_popover,
                true,
                p,
            ));

        let render_agent_row = |idx: usize, agent: BuiltInAgent, dimmed: bool, cx: &mut Context<Self>| {
            let enabled = self.ai_agents.is_builtin_enabled(agent);
            let is_default = self.ai_agents.default_agent == Some(AgentId::BuiltIn(agent));
            let ov = self.ai_agents.builtin_override(agent);
            let effective_mode = self.ai_agents.effective_permission_mode(agent);
            let cmd_preview = builtin_command_preview(agent, &ov, effective_mode, !dimmed)
                .replace("Not found on PATH", tr("Not found on PATH"));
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
                    this.toggle_agent(agent, window, cx);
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
                                                tr("Default"),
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
                        .when(
                            !dimmed
                                && (supports_multi_account(agent)
                                    || agent == BuiltInAgent::Antigravity),
                            |d| {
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
                                    .child(div().max_w(ui_rem(160.)).truncate().child(acct_label))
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
                            Icon::new(if self.route.agent_detail == Some(agent) {
                                IconName::ChevronDown
                            } else {
                                IconName::ChevronRight
                            })
                            .size_4()
                            .text_color(rgb(p.muted)),
                        ),
                )
        };
        // A row, then its settings under it when it is the expanded one.
        let agent_rows = |agents: &[BuiltInAgent], dimmed: bool, cx: &mut Context<Self>| {
            let mut out: Vec<AnyElement> = Vec::new();
            for (i, a) in agents.iter().enumerate() {
                out.push(render_agent_row(i, *a, dimmed, cx).into_any_element());
                if self.route.agent_detail == Some(*a) {
                    out.push(self.render_agent_expanded(*a, p, cx).into_any_element());
                }
            }
            out
        };

        let installed_section = div()
            .flex()
            .flex_col()
            .child(Self::heading(
                tr("Installed"),
                Some(installed.len().to_string()),
                Some(
                    ghost_button("settings-agents-refresh", tr("Refresh"), Some(IconName::RefreshCw))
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
                        .child(tr("No built-in CLI agents found on PATH. Click one under Not installed to set its program path.")),
                )
            } else {
                Self::card(p).children(agent_rows(&installed, false, cx))
            });

        // First 3, plus a deep-linked agent beyond them, until "more" is clicked.
        let shown_available: Vec<BuiltInAgent> = if self.show_all_not_installed {
            available.clone()
        } else {
            available
                .iter()
                .enumerate()
                .filter(|(i, a)| *i < 3 || self.route.agent_detail == Some(**a))
                .map(|(_, a)| *a)
                .collect()
        };
        let hidden_available = available.len() - shown_available.len();
        let available_section = div()
            .flex()
            .flex_col()
            .child(Self::heading(
                tr("Not installed"),
                Some(available.len().to_string()),
                None,
                p,
            ))
            .child(Self::card(p).children(agent_rows(&shown_available, true, cx)).when(
                hidden_available > 0,
                |d| {
                    d.child(
                        div()
                            .id("settings-agents-more")
                            .px_4()
                            .py_3()
                            .border_t_1()
                            .border_color(rgb(dialog_border(p)))
                            .flex()
                            .items_center()
                            .justify_between()
                            .cursor_pointer()
                            .hover(|s| s.bg(rgb(dialog_hover(p))))
                            .type_role(TypeRole::Secondary)
                            .text_color(rgb(p.muted))
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.show_all_not_installed = true;
                                cx.notify();
                            }))
                            .child(trf!("{hidden_available} more", hidden_available = hidden_available))
                            .child(Icon::new(IconName::ChevronDown).size_4()),
                    )
                },
            ))
            .child(Self::caption(
                tr("Click an agent to set its program path or launch arguments."),
                p,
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
                                            tr("Default"),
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
                                    .label(if is_def { tr("Default") } else { tr("Set default") })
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
                primary_button("settings-add-custom", tr("Add"), Some(IconName::Plus)).on_click(
                    cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.add_custom_profile(window, cx);
                    }),
                ),
            );

        let custom_section = div()
            .flex()
            .flex_col()
            .child(Self::heading(
                tr("Custom Agent Profiles"),
                (!self.ai_agents.custom_profiles.is_empty())
                    .then(|| format!("{}", self.ai_agents.custom_profiles.len())),
                None,
                p,
            ))
            .child(Self::card(p).children(custom_rows).child(add_custom_row))
            .child(Self::caption(
                tr("Supports {{skill_file}}, {{mcp_config}}, {{session_dir}}, {{database}}, and {{engine}} placeholders."),
                p,
            ));

        div()
            .flex()
            .flex_col()
            .gap(ui_rem(26.))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .child(Self::heading(tr("New agents"), None, None, p))
                    .child(defaults_card)
                    .child(Self::caption(tr("Defaults applied when opening new agent tabs."), p)),
            )
            .child(installed_section)
            .child(available_section)
            .child(custom_section)
    }

    /// Settings of the expanded agent, shown under its row.
    fn render_agent_expanded(&self, agent: BuiltInAgent, p: &Palette, cx: &mut Context<Self>) -> Div {
        let mono = mono_font(cx);
        let is_default = self.ai_agents.default_agent == Some(AgentId::BuiltIn(agent));
        let ov = self.ai_agents.builtin_override(agent);
        let effective_mode = self.ai_agents.effective_permission_mode(agent);
        let perm_unsupported = !permission_launch_effect(agent, effective_mode).supported;
        let agent_perm_popover = self.render_permission_popover(
            "settings-detail-perm-popover",
            AgentsPopover::AgentPermissions(agent),
            ov.permission_mode,
            Some(self.ai_agents.permission_mode),
            Rc::new(move |picked, this, cx| {
                this.ai_agents
                    .builtin_overrides
                    .entry(agent)
                    .or_default()
                    .permission_mode = picked;
                this.emit_ai_agents(cx);
            }),
            p,
            cx,
        );
        let detected = self.detected_agents.get(&agent).and_then(Option::as_ref).cloned();
        let field = |input: &Entity<InputState>| {
            div()
                .w(ui_rem(260.))
                .child(Input::new(input).manta_input(InputSize::Regular))
        };
        let (scroll, reveal) = (self.page_scroll.clone(), self.reveal_agent.clone());
        div()
            .relative()
            .pl(ui_rem(44.))
            .border_t_1()
            .border_color(rgb(dialog_border(p)))
            .bg(rgb(dialog_fill(p)))
            .flex()
            .flex_col()
            .child(
                canvas(
                    move |bounds, window, _| {
                        if !reveal.replace(false) {
                            return;
                        }
                        // GPUI scroll offsets are negative going down.
                        let view = scroll.bounds();
                        let mut offset = scroll.offset();
                        if bounds.top() < view.top() {
                            offset.y += view.top() - bounds.top();
                        } else if bounds.bottom() > view.bottom() {
                            let below = bounds.bottom() - view.bottom() + px(16.);
                            offset.y -= below.min(bounds.top() - view.top());
                        } else {
                            return;
                        }
                        scroll.set_offset(offset);
                        window.refresh();
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .size_full(),
            )
            .child(Self::card_row(
                tr("Default agent"),
                Some(tr("Opens first from + and when launching an agent tab.").into()),
                ghost_button(
                    "settings-detail-default",
                    if is_default { tr("Default") } else { tr("Set as default") },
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
                false,
                p,
            ))
            .child(Self::card_row(
                tr("Permissions"),
                perm_unsupported.then(|| {
                    tr("This CLI has no permission flag; the preset is ignored.").into()
                }),
                agent_perm_popover,
                true,
                p,
            ))
            .when_some(detected, |d, path| {
                d.child(Self::card_row(
                    tr("Found at"),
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
            .child(Self::card_row(tr("Program"), None, field(&self.builtin_bin_input), true, p))
            .child(Self::card_row(
                tr("Extra arguments"),
                None,
                field(&self.builtin_args_input),
                true,
                p,
            ))
            .when(supports_multi_account(agent), |d| {
                d.child(Self::card_row(
                    tr("Accounts"),
                    Some(trf!("Using {active_account_label}", active_account_label = self.ai_agents.active_account_label(agent)).into()),
                    ghost_button("settings-detail-accounts", tr("Manage accounts"), None).on_click(
                        cx.listener(|this, _: &ClickEvent, window, cx| {
                            this.navigate(SettingsRoute::section(SettingsSection::Accounts), window, cx);
                        }),
                    ),
                    true,
                    p,
                ))
            })
            .child(Self::card_row(
                tr("Defaults"),
                Some(tr("Program and arguments save when you press Enter or leave the field.").into()),
                ghost_button("settings-detail-reset", tr("Reset defaults"), None).on_click(
                    cx.listener(move |this, _: &ClickEvent, window, cx| {
                        this.reset_builtin_override(agent, window, cx);
                    }),
                ),
                true,
                p,
            ))
    }

    /// One provider's accounts: a row each with its quota, and "Add account" on the heading.
    fn render_provider_accounts_block(
        &self,
        provider: BuiltInAgent,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let user_home = current_user_home();
        let accounts = resolve_provider_accounts(
            provider,
            &self.ai_agents.managed_accounts,
            &self.paths.data_dir,
            user_home.as_deref(),
        );
        let active_id = self.ai_agents.active_account_id(provider);

        let login = self.account_login.as_ref().filter(|l| l.provider == provider);
        let rows = accounts.iter().enumerate().map(|(idx, acct)| {
            let is_active = acct.id == active_id;
            let signing_in = login.is_some_and(|l| !l.is_new && l.account_id == acct.id);
            let renaming = self.renaming.as_ref() == Some(&(provider, acct.id.clone()));
            let snap = self.usage_store.get(provider, &acct.id);
            let key = |what: &str| SharedString::from(format!("acct-{what}-{}-{}", provider.slug(), acct.id));
            // The name already is the email when no one renamed the account.
            let mut sub: Vec<String> = Vec::new();
            sub.extend(acct.email.clone().filter(|e| *e != acct.label));
            sub.extend(acct.organization.clone());
            sub.extend(acct.plan_type.clone());
            let sub = if signing_in {
                tr("Signing in… finish in your browser.").to_string()
            } else if !sub.is_empty() {
                sub.join(" · ")
            } else if acct.is_system {
                acct.home_dir.as_ref().map(|d| d.display().to_string()).unwrap_or_default()
            } else {
                tr("Not signed in yet").to_string()
            };

            let id_switch = acct.id.clone();
            let radio = div()
                .id(key("use"))
                .w(px(14.))
                .h(px(14.))
                .mt(px(3.))
                .flex_none()
                .rounded_full()
                .border_1()
                .border_color(rgb(if is_active { p.accent } else { p.muted }))
                .flex()
                .items_center()
                .justify_center()
                .when(is_active, |d| {
                    d.child(div().w(px(6.)).h(px(6.)).rounded_full().bg(rgb(p.accent)))
                })
                .when(!is_active, |d| {
                    d.cursor_pointer().on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                        cx.emit(SettingsEvent::SwitchAccount {
                            provider,
                            account_id: id_switch.clone(),
                        });
                    }))
                });

            let name = if renaming {
                div()
                    .w(ui_rem(240.))
                    .child(Input::new(&self.rename_input).manta_input(InputSize::Regular))
                    .into_any_element()
            } else {
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .min_w_0()
                    .child(
                        div()
                            .text_role(TypeRole::Body)
                            .text_color(rgb(p.text))
                            .truncate()
                            .child(if acct.is_system {
                                tr("System default").to_string()
                            } else {
                                acct.label.clone()
                            }),
                    )
                    .when(is_active, |d| {
                        d.child(pill(tr("In use"), None, p.success, with_alpha(p.success, 0.14)))
                    })
                    .into_any_element()
            };

            let (id_rename, id_login, id_remove) = (acct.id.clone(), acct.id.clone(), acct.id.clone());
            let actions = if signing_in {
                Self::login_actions(login.and_then(|l| l.link.clone()), cx)
            } else {
                div()
                .flex_none()
                .flex()
                .items_center()
                .gap_1()
                .when(!acct.is_system && !renaming, |d| {
                    d.child(ghost_button(key("rename"), tr("Rename"), Some(IconName::Pencil)).on_click(
                        cx.listener(move |this, _: &ClickEvent, window, cx| {
                            this.begin_rename(provider, id_rename.clone(), window, cx);
                        }),
                    ))
                })
                .child(
                    ghost_button(key("login"), tr("Sign in"), Some(IconName::Terminal)).on_click(
                        cx.listener(move |_, _: &ClickEvent, _, cx| {
                            cx.emit(SettingsEvent::LaunchAccountLogin {
                                provider,
                                account_id: id_login.clone(),
                            });
                        }),
                    ),
                )
                .when(!acct.is_system, |d| {
                    d.child(
                        MantaButton::new(key("del"))
                            .icon(IconName::Trash)
                            .size(ButtonSize::Icon)
                            .ghost()
                            .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                                cx.emit(SettingsEvent::RemoveAccount {
                                    provider,
                                    account_id: id_remove.clone(),
                                });
                            })),
                    )
                })
            };

            div()
                .px_4()
                .py_3()
                .when(idx > 0, |d| d.border_t_1().border_color(rgb(dialog_border(p))))
                .flex()
                .flex_col()
                .gap_2p5()
                .child(
                    div()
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
                                .child(name)
                                .child(
                                    div()
                                        .type_role(TypeRole::Secondary)
                                        .text_color(rgb(p.muted))
                                        .truncate()
                                        .child(sub),
                                ),
                        )
                        .child(actions),
                )
                .when_some(snap, |d, s| {
                    d.child(div().pl(px(24.)).child(if s.windows.is_empty() {
                        div()
                            .type_role(TypeRole::Secondary)
                            .text_color(rgb(p.muted))
                            .child(format_snapshot_compact(s, self.ai_usage.display_mode))
                    } else {
                        render_stacked_progress_rows(&s.windows, self.ai_usage.display_mode, 5., p)
                    }))
                })
        })
        .collect::<Vec<_>>();

        // A new account's sign-in shows as a row of its own until it finishes.
        let new_login_row = login.filter(|l| l.is_new).map(|l| {
            div()
                .px_4()
                .py_3()
                .border_t_1()
                .border_color(rgb(dialog_border(p)))
                .flex()
                .items_center()
                .gap_2p5()
                .child(
                    Icon::new(IconName::LoaderCircle)
                        .size_3p5()
                        .text_color(rgb(p.muted)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap_0p5()
                        .child(div().text_role(TypeRole::Body).text_color(rgb(p.text)).child(tr("Signing in…")))
                        .child(
                            div()
                                .type_role(TypeRole::Secondary)
                                .text_color(rgb(p.muted))
                                .child(if l.link.is_some() {
                                    tr("Finish in the browser tab that just opened.")
                                } else {
                                    tr("Starting the sign-in…")
                                }),
                        ),
                )
                .child(Self::login_actions(l.link.clone(), cx))
        });
        let error = self
            .account_login_error
            .as_ref()
            .filter(|(prov, _)| *prov == provider)
            .map(|(_, err)| warning_banner(p.danger, err.clone()));

        let add = supports_multi_account(provider).then(|| {
            ghost_button(
                SharedString::from(format!("acct-add-btn-{}", provider.slug())),
                tr("Add account"),
                Some(IconName::Plus),
            )
            .disabled(self.account_login.is_some())
            .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                cx.emit(SettingsEvent::AddAccount {
                    provider,
                    label: String::new(),
                });
            }))
            .into_any_element()
        });

        let mut caption = isolation_env_label(provider)
            .map(|env| {
                trf!("Added accounts sign in in a new tab and take their email as the name. Each runs in its own folder ({env}), so several subscriptions work side by side. Your system account is never changed or deleted.", env = env)
            })
            .unwrap_or_default();
        if provider == BuiltInAgent::ClaudeCode {
            caption.push_str(tr(" 5h and weekly percentages are exact only after Claude has run inside Manta."));
        }
        div()
            .flex()
            .flex_col()
            .child(Self::heading(
                provider.display_name(),
                Some(accounts.len().to_string()),
                add,
                p,
            ))
            .child(Self::card(p).children(rows).children(new_login_row))
            .children(error.map(|e| div().pt_2().child(e)))
            .when(!caption.is_empty(), |d| d.child(Self::caption(caption.trim_start().to_string(), p)))
    }

    /// "Copy link" (once the CLI has produced it) and "Cancel" for a sign-in in progress.
    fn login_actions(link: Option<String>, cx: &mut Context<Self>) -> Div {
        div()
            .flex_none()
            .flex()
            .items_center()
            .gap_1()
            .when_some(link, |d, link| {
                d.child(
                    ghost_button("acct-login-copy", tr("Copy link"), Some(IconName::Copy)).on_click(
                        cx.listener(move |_, _: &ClickEvent, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(link.clone()));
                        }),
                    ),
                )
            })
            .child(ghost_button("acct-login-cancel", tr("Cancel"), None).on_click(cx.listener(
                |_, _: &ClickEvent, _, cx| cx.emit(SettingsEvent::CancelAccountLogin),
            )))
    }

    // ─── Accounts ─────────────────────────────────────────────────────────────

    /// Accounts page: one group per provider (each account with its quota), then status-bar
    /// options.
    fn render_accounts_page(&self, p: &Palette, cx: &mut Context<Self>) -> Div {
        div()
            .flex()
            .flex_col()
            .gap(ui_rem(26.))
            .child(self.render_accounts_section(p, cx))
            .child(self.render_usage_section(p, cx))
    }

    fn render_accounts_section(&self, p: &Palette, cx: &mut Context<Self>) -> Div {
        let providers: Vec<BuiltInAgent> = BuiltInAgent::ALL
            .into_iter()
            .filter(|a| {
                // The usage-tracked providers always; others once found or given accounts.
                matches!(
                    a,
                    BuiltInAgent::ClaudeCode | BuiltInAgent::Antigravity | BuiltInAgent::Codex
                ) || (supports_multi_account(*a)
                    && (self.detected_agents.get(a).and_then(Option::as_ref).is_some()
                        || self.ai_agents.managed_accounts.iter().any(|m| m.provider == *a)))
            })
            .collect();

        div()
            .flex()
            .flex_col()
            .gap(ui_rem(26.))
            .children(
                providers
                    .into_iter()
                    .map(|prov| self.render_provider_accounts_block(prov, p, cx)),
            )
    }

    // ─── Accounts: limits and status bar ──────────────────────────────────────

    fn render_usage_section(&self, p: &Palette, cx: &mut Context<Self>) -> Div {
        let mode_switch = Self::segmented(
            "usage-mode",
            vec![
                (UsageDisplayMode::Used, tr("Used").into()),
                (UsageDisplayMode::Remaining, tr("Left").into()),
            ],
            self.ai_usage.display_mode,
            Rc::new(cx.listener(|this, mode: &UsageDisplayMode, _, cx| {
                this.ai_usage.display_mode = *mode;
                this.emit_usage_prefs(cx);
            })),
            p,
        );

        let density_switch = Self::segmented(
            "usage-density",
            vec![
                (UsagePopoverDensity::Detailed, tr("Detailed").into()),
                (UsagePopoverDensity::Compact, tr("Compact").into()),
            ],
            self.ai_usage.popover_density,
            Rc::new(cx.listener(|this, dens: &UsagePopoverDensity, _, cx| {
                this.ai_usage.popover_density = *dens;
                this.emit_usage_prefs(cx);
            })),
            p,
        );

        let display_card = Self::card(p)
            .child(Self::card_row(
                tr("Show usage meters"),
                Some(tr("Live 5h and weekly quota in the status bar.").into()),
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
                tr("Show as"),
                Some(tr("Percent used, or percent left before the window resets.").into()),
                mode_switch,
                true,
                p,
            ))
            .child(Self::card_row(
                tr("Usage density"),
                Some(tr("Popover and status bar. Compact: one line per agent, no progress tracks.").into()),
                density_switch,
                true,
                p,
            ));

        div()
            .flex()
            .flex_col()
            .child(Self::heading(
                tr("Status bar"),
                None,
                Some(
                    MantaButton::new("settings-usage-refresh")
                        .label(if self.usage_store.refreshing {
                            tr("Refreshing…")
                        } else {
                            tr("Refresh now")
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
            .child(display_card)
    }

    // ─── MCP ──────────────────────────────────────────────────────────────────

    fn render_mcp_section(&self, p: &Palette, cx: &mut Context<Self>) -> Div {
        let mono = mono_font(cx);
        let active =
            self.mcp.enabled && self.mcp.bridge_error.is_none() && self.mcp.token.is_some();
        let status_pill = if active {
            pill(tr("Running"), None, p.success, with_alpha(p.success, 0.14))
        } else if self.mcp.bridge_error.is_some() {
            pill(
                tr("Bridge unavailable"),
                None,
                p.danger,
                with_alpha(p.danger, 0.14),
            )
        } else {
            pill(tr("Off"), None, p.muted, with_alpha(p.muted, 0.14))
        };

        let server_card = Self::card(p)
            .child(Self::card_row(
                tr("Enable local MCP bridge"),
                Some(tr("Expose active database schemas and guarded query tools to external agents over stdio.").into()),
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
            .child(Self::card_row(
                tr("In-app agents can query other connections"),
                Some(tr("Agent tabs still default to their own database. When on, agents can query connections that are open and allowed below. Each connection keeps its own access mode. Running tabs need a restart to see the new tools.").into()),
                MantaSwitch::new("settings-agent-cross")
                    .checked(self.mcp.agent_cross_connection)
                    .on_click(cx.listener(|_, checked: &bool, _, cx| {
                        cx.emit(SettingsEvent::ToggleAgentCrossConnection(*checked));
                    })),
                false,
                p,
            ))
            .when_some(self.mcp.socket_path.clone(), |d, sock| {
                d.child(Self::card_row(
                    tr("Endpoint"),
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
                            tr("Enable MCP Server to generate a token and client config.").to_string()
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
                                if self.mcp_copied { tr("Copied") } else { tr("Copy config") },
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
                                        .child(tr("Revoke old token?")),
                                )
                                .child(
                                    danger_button("settings-mcp-regen-yes", tr("Regenerate"), None)
                                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                            this.mcp_copied = false;
                                            this.mcp_confirm_regen = false;
                                            cx.emit(SettingsEvent::RegenerateMcpToken);
                                        })),
                                )
                                .child(
                                    ghost_button("settings-mcp-regen-no", tr("Cancel"), None)
                                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                            this.mcp_confirm_regen = false;
                                            cx.notify();
                                        })),
                                )
                                .into_any_element()
                        } else {
                            ghost_button("settings-mcp-regen", tr("Regenerate token"), None)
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
                    .child(tr("No saved connections yet.")),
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
                            .child({
                                let c = if self.mcp.connected_ids.contains(&conn.id) {
                                    p.success
                                } else {
                                    p.muted
                                };
                                div()
                                    .size(px(7.))
                                    .flex_none()
                                    .rounded_full()
                                    .border_1()
                                    .border_color(rgb(c))
                                    .when(self.mcp.connected_ids.contains(&conn.id), |d| d.bg(rgb(c)))
                            })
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
            .when_some(self.mcp.bridge_error.clone(), |d, err| {
                d.child(warning_banner(
                    p.danger,
                    trf!("Agent bridge unavailable: {err}", err = err),
                ))
            })
            .when(!self.mcp.cli_present, |d| {
                d.child(warning_banner(
                    p.warning,
                    trf!("`manta` CLI binary was not found at {cli_path}. Build or install `manta-cli` beside the app binary.", cli_path = self.mcp.cli_path.display()),
                ))
            })
            .when_some(self.mcp.token_error.clone(), |d, err| {
                d.child(warning_banner(
                    p.danger,
                    trf!("Cannot read/write MCP token: {err}", err = err),
                ))
            })
            .child(
                div()
                    .flex()
                    .flex_col()
                    .child(Self::heading(tr("Bridge"), None, None, p))
                    .child(server_card),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .child(Self::heading(
                        tr("Clients"),
                        Some(McpClientPreset::ALL.len().to_string()),
                        None,
                        p,
                    ))
                    .child(client_card),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .child(Self::heading(
                        tr("Allowed connections"),
                        Some(trf!("{enabled_count} of {count}", enabled_count = enabled_count, count = self.mcp.connections.len())),
                        None,
                        p,
                    ))
                    .child(conns_card)
                    .child(Self::caption(
                        tr("Writes always follow each connection's Access Mode and appear in Approvals."),
                        p,
                    ))
                    .child(Self::caption(
                        tr("Applies to external MCP clients and in-app agents."),
                        p,
                    )),
            )
    }

    // ─── Appearance and theme editor ──────────────────────────────────────────

    fn render_appearance_section(&self, p: &Palette, cx: &mut Context<Self>) -> Div {
        let prefs = current_ui_prefs(cx);
        let active_def = active_theme_def(cx);
        let themes = all_themes(cx);
        let current_scale = ui_scale(cx);
        let current_mono = mono_font_size(cx);

        let mode_switch = Self::segmented(
            "settings-theme",
            vec![
                (ThemePref::System, tr("System").into()),
                (ThemePref::Light, tr("Light").into()),
                (ThemePref::Dark, tr("Dark").into()),
            ],
            prefs.theme,
            Rc::new(cx.listener(|_, pref: &ThemePref, _, cx| {
                cx.emit(SettingsEvent::SetTheme(*pref));
            })),
            p,
        );

        let system = trf!("System ({native_name})", native_name = Language::system().native_name());
        let chosen = prefs.language;
        let page = cx.entity().downgrade();
        let language_label = chosen.map_or(system.clone(), |l| l.native_name().to_string());
        let language_picker =
            outline_button("settings-language", language_label, Some(IconName::ChevronDown))
                .dropdown_menu(move |mut menu, _, _| {
                    let all = Language::ALL.iter().copied().map(Some);
                    for choice in std::iter::once(None).chain(all) {
                        let label =
                            choice.map_or(system.clone(), |l| l.native_name().to_string());
                        let page = page.clone();
                        menu = menu.item(
                            MenuItem::new(label).checked(choice == chosen).on_click(
                                move |_, _, cx| {
                                    page.update(cx, |_, cx| {
                                        cx.emit(SettingsEvent::SetLanguage(choice));
                                    })
                                    .ok();
                                },
                            ),
                        );
                    }
                    menu
                });
        let language_card = Self::card(p).child(Self::card_row(
            tr("Interface language"),
            Some(tr("Database errors and SQL stay in English.").into()),
            language_picker,
            false,
            p,
        ));

        let edit_active = active_def.clone();
        let your_themes = div()
            .flex()
            .items_center()
            .gap_2()
            .child(
                outline_button("settings-import-theme", tr("Import VS Code theme"), Some(IconName::Import))
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.trigger_import_theme(window, cx);
                    })),
            )
            .child(
                outline_button("settings-edit-theme", tr("Edit theme"), Some(IconName::Pencil))
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        this.open_theme_editor(&edit_active, false, window, cx);
                    })),
            );

        let theme_card = Self::card(p)
            .child(Self::card_row(
                tr("Mode"),
                Some(tr("Follow the system, or stay light or dark.").into()),
                mode_switch,
                false,
                p,
            ))
            .child(Self::card_row(
                tr("Dark"),
                None,
                self.theme_tiles(&themes, ThemeKind::Dark, &prefs.dark_theme_id, p, cx),
                true,
                p,
            ))
            .child(Self::card_row(
                tr("Light"),
                None,
                self.theme_tiles(&themes, ThemeKind::Light, &prefs.light_theme_id, p, cx),
                true,
                p,
            ))
            .child(Self::card_row(
                tr("Your themes"),
                Some(tr("Import one from VS Code, or change the colors of the one you use.").into()),
                your_themes,
                true,
                p,
            ));

        let scale_switch = div()
            .flex()
            .items_center()
            .gap_2()
            .child(Self::stepper(
                "settings-ui-scale",
                format!("{}%", current_scale.percent()),
                (current_scale != UiScale::ALL[0], current_scale != UiScale::ALL[UiScale::ALL.len() - 1]),
                cx.listener(move |_, _: &ClickEvent, _, cx| {
                    cx.emit(SettingsEvent::SetUiScale(step_ui_scale(current_scale, -1)));
                }),
                cx.listener(move |_, _: &ClickEvent, _, cx| {
                    cx.emit(SettingsEvent::SetUiScale(step_ui_scale(current_scale, 1)));
                }),
                p,
            ))
            .child(
                outline_button("settings-ui-scale-reset", tr("Reset"), None)
                    .disabled(current_scale == UiScale::default())
                    .on_click(cx.listener(|_, _: &ClickEvent, _, cx| {
                        cx.emit(SettingsEvent::SetUiScale(UiScale::default()));
                    })),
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
            .child(Self::stepper(
                "settings-mono",
                mono_label,
                (
                    current_mono > MIN_MONO_FONT_SIZE + 0.01,
                    current_mono < MAX_MONO_FONT_SIZE - 0.01,
                ),
                cx.listener(move |_, _: &ClickEvent, _, cx| {
                    cx.emit(SettingsEvent::SetMonoFontSize(step_mono_font_size(current_mono, -1)));
                }),
                cx.listener(move |_, _: &ClickEvent, _, cx| {
                    cx.emit(SettingsEvent::SetMonoFontSize(step_mono_font_size(current_mono, 1)));
                }),
                p,
            ))
            .child(
                outline_button("settings-mono-reset", tr("Reset"), None)
                    .disabled(mono_is_default)
                    .on_click(cx.listener(|_, _: &ClickEvent, _, cx| {
                        cx.emit(SettingsEvent::SetMonoFontSize(DEFAULT_MONO_FONT_SIZE));
                    })),
            );

        let density_switch = Self::segmented(
            "settings-density",
            vec![
                (GridDensity::Standard, tr("Standard").into()),
                (GridDensity::Compact, tr("Compact").into()),
            ],
            prefs.grid_density,
            Rc::new(cx.listener(|_, density: &GridDensity, _, cx| {
                cx.emit(SettingsEvent::SetGridDensity(*density));
            })),
            p,
        );

        let scale_hint = if cfg!(target_os = "macos") {
            tr("Sidebar, tabs, dialogs and menus (⌘= / ⌘- / ⌘0).")
        } else {
            tr("Sidebar, tabs, dialogs and menus (Ctrl+= / Ctrl+- / Ctrl+0).")
        };

        let typography_card = Self::card(p)
            .child(Self::card_row(
                tr("UI scale"),
                Some(scale_hint.into()),
                scale_switch,
                false,
                p,
            ))
            .child(Self::card_row(
                tr("Data and code font size"),
                Some(tr("Data grid, SQL editor, cell inspector, agent terminal.").into()),
                mono_stepper,
                true,
                p,
            ))
            .child(Self::card_row(
                tr("Grid density"),
                Some(tr("Row height in tables and query results.").into()),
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
                        .child(trf!("Imported \"{name}\" and activated it.", name = name)),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1p5()
                        .child(
                            outline_button("settings-edit-imported-theme", tr("Edit in Theme Editor"), None)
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
            .child(
                div()
                    .flex()
                    .flex_col()
                    .child(Self::heading(tr("Language"), None, None, p))
                    .child(language_card),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .child(Self::heading(tr("Theme"), None, None, p))
                    .child(theme_card)
                    .child(Self::caption(
                        tr("In System mode Manta swaps between your light and dark pick."),
                        p,
                    ))
                    .children(error_banner.map(|b| b.mt_2()))
                    .children(imported_banner.map(|b| b.mt_2())),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .child(Self::heading(tr("Text and density"), None, None, p))
                    .child(typography_card),
            )
    }

    /// Theme tiles of one `kind` (built-ins first, then custom); `selected_id` gets the accent
    /// border and a click makes a tile that slot's pick.
    fn theme_tiles(
        &self,
        themes: &[ThemeDefinition],
        kind: ThemeKind,
        selected_id: &str,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        div()
            .flex()
            .flex_wrap()
            .gap(ui_rem(8.))
            .children(themes.iter().filter(|t| t.kind == kind).map(|def| {
                let card_p = derive_palette(def);
                let selected = def.id == selected_id;
                let id = def.id.clone();
                div()
                    .id(SharedString::from(format!("settings-theme-tile-{}", def.id)))
                    .w(ui_rem(92.))
                    .p(ui_rem(4.))
                    .corner_md()
                    .border(px(1.5))
                    .border_color(gpui_kit::transparent_black())
                    .when(selected, |d| d.border_color(rgb(p.accent)))
                    .cursor_pointer()
                    .hover(|s| s.bg(rgb(dialog_hover(p))))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.theme_import_error = None;
                        cx.emit(SettingsEvent::SetThemeSelection { id: id.clone(), kind });
                        cx.notify();
                    }))
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(ui_rem(5.))
                    .child(
                        div()
                            .w_full()
                            .h(ui_rem(34.))
                            .corner_sm()
                            .border_1()
                            .border_color(rgb(card_p.border))
                            .bg(rgb(card_p.bg))
                            .p(ui_rem(7.))
                            .flex()
                            .flex_col()
                            .gap(ui_rem(4.))
                            .child(div().h(px(3.)).w(relative(0.6)).corner_sm().bg(rgb(card_p.accent)))
                            .child(
                                div()
                                    .h(px(3.))
                                    .w(relative(0.4))
                                    .corner_sm()
                                    .bg(rgb(def.core.sql_keyword)),
                            ),
                    )
                    .child(
                        div()
                            .w_full()
                            .text_center()
                            .truncate()
                            .type_role(TypeRole::Micro)
                            .text_color(rgb(if selected { p.text } else { p.muted }))
                            .child(def.name.clone()),
                    )
            }))
    }

    fn render_theme_editor(&self, p: &Palette, cx: &mut Context<Self>) -> Div {
        let Some(draft) = &self.theme_editor_draft else {
            return self.render_appearance_section(p, cx);
        };
        let mono = mono_font(cx);
        let preview_p = derive_palette(&draft.state.current);
        let can_revert = draft.state.revert_action() != RevertAction::Nothing
            || draft.state.is_dirty();
        let saved_id = draft.state.existing_id.clone();
        let confirming_delete = saved_id.is_some() && self.confirm_delete_theme == saved_id;

        let actions = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .child(
                ghost_button("theme-editor-revert", tr("Revert to when opened"), Some(IconName::RotateCcw))
                    .disabled(!can_revert)
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.revert_theme_editor(window, cx);
                    })),
            )
            .child(
                outline_button("theme-editor-duplicate", tr("Duplicate"), Some(IconName::Copy))
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.duplicate_theme_editor(window, cx);
                    })),
            )
            .child(
                outline_button("theme-editor-export", tr("Export…"), Some(IconName::Download))
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.export_theme_editor(window, cx);
                    })),
            )
            .when_some(saved_id.clone().filter(|_| !confirming_delete), |d, id| {
                d.child(
                    ghost_button("theme-editor-delete", tr("Delete theme"), Some(IconName::Trash))
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.confirm_delete_theme = Some(id.clone());
                            cx.notify();
                        })),
                )
            });

        let header = div()
            .flex()
            .flex_col()
            .gap_1()
            .child(actions)
            .child(Self::caption(tr("Changes save as you make them."), p))
            .when_some(saved_id.filter(|_| confirming_delete), |d, id| {
                d.child(
                    div()
                        .mt_2()
                        .flex()
                        .items_center()
                        .gap_2()
                        .type_role(TypeRole::Secondary)
                        .text_color(rgb(p.text))
                        .child(trf!("Delete \"{current}\"? This removes its file.", current = draft.state.current.name))
                        .child(
                            ghost_button("theme-editor-delete-cancel", tr("Cancel"), None).on_click(
                                cx.listener(|this, _: &ClickEvent, _, cx| {
                                    this.confirm_delete_theme = None;
                                    cx.notify();
                                }),
                            ),
                        )
                        .child(
                            danger_button("theme-editor-delete-yes", tr("Delete"), None).on_click(
                                cx.listener(move |this, _: &ClickEvent, window, cx| {
                                    this.delete_theme_editor(id.clone(), window, cx);
                                }),
                            ),
                        ),
                )
            });

        let kind_switch = Self::segmented(
            "theme-editor-kind",
            vec![(ThemeKind::Dark, tr("Dark").into()), (ThemeKind::Light, tr("Light").into())],
            draft.state.current.kind,
            Rc::new(cx.listener(|this, kind: &ThemeKind, window, cx| {
                let preview = if let Some(draft) = &mut this.theme_editor_draft {
                    draft.state.set_kind(*kind);
                    Some(draft.state.current.clone())
                } else {
                    None
                };
                if let Some(def) = preview {
                    this.theme_editor_notice = None;
                    this.theme_editor_error = None;
                    apply_preview_theme(def, window, cx);
                    this.schedule_theme_autosave(window, cx);
                    cx.notify();
                }
            })),
            p,
        );

        let identity_card = Self::card(p)
            .child(Self::card_row(
                tr("Name"),
                Some(tr("Editing a built-in theme saves your changes as a copy.").into()),
                div()
                    .w(ui_rem(240.))
                    .child(Input::new(&draft.name_input).manta_input(InputSize::Regular)),
                false,
                p,
            ))
            .child(Self::card_row(
                tr("Base"),
                Some(tr("Dark themes fill the Dark slot, light themes the Light slot.").into()),
                kind_switch,
                true,
                p,
            ));

        let aa_badge = |label: &'static str, fg: u32, bg: u32| {
            let ratio = contrast(fg, bg);
            let pass = ratio >= 4.5;
            let color = if pass { p.success } else { p.warning };
            let text = if pass {
                trf!("{label} {ratio}:1 AA", label = label, ratio = format!("{:.1}", ratio))
            } else {
                trf!("{label} {ratio}:1 Low", label = label, ratio = format!("{:.1}", ratio))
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
                            .child(tr("Live Preview")),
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
                                            .child(tr("Apply")),
                                    ),
                            ),
                    ),
            );

        let swatch_groups: [(&'static str, &[CoreColorField]); 3] = [
            (
                tr("Surfaces"),
                &[
                    CoreColorField::Bg,
                    CoreColorField::Sidebar,
                    CoreColorField::Panel,
                    CoreColorField::Border,
                ],
            ),
            (
                tr("Text & Accent"),
                &[
                    CoreColorField::Text,
                    CoreColorField::Muted,
                    CoreColorField::Accent,
                ],
            ),
            (
                tr("Semantics & SQL Syntax"),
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
                .child(Self::heading(group_title, None, None, p))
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

    // ─── Data: grid ───────────────────────────────────────────────────────────

    /// Data page: grid, history, table layouts and storage paths.
    fn render_data_page(&self, p: &Palette, cx: &mut Context<Self>) -> Div {
        div()
            .flex()
            .flex_col()
            .gap(ui_rem(26.))
            .child(self.render_grid_group(p, cx))
            .child(self.render_history_group(p, cx))
            .child(self.render_storage_groups(p, cx))
    }

    fn render_grid_group(&self, p: &Palette, cx: &mut Context<Self>) -> Div {
        let page_size_switch = Self::segmented(
            "settings-pagesize",
            PageSize::ALL
                .into_iter()
                .map(|ps| (ps, ps.as_usize().to_string().into()))
                .collect(),
            self.default_page_size,
            Rc::new(cx.listener(|this, ps: &PageSize, _, cx| {
                this.default_page_size = *ps;
                cx.emit(SettingsEvent::SetDefaultPageSize(*ps));
                cx.notify();
            })),
            p,
        );

        let query_limit_switch = Self::segmented(
            "settings-query-limit",
            QueryRowLimit::ALL
                .into_iter()
                .map(|limit| (limit, limit.label().into()))
                .collect(),
            self.query_row_limit,
            Rc::new(cx.listener(|this, limit: &QueryRowLimit, _, cx| {
                this.query_row_limit = *limit;
                cx.emit(SettingsEvent::SetQueryRowLimit(*limit));
                cx.notify();
            })),
            p,
        );

        div()
            .flex()
            .flex_col()
            .child(Self::heading(tr("Grid"), None, None, p))
            .child(
                Self::card(p)
                    .child(Self::card_row(
                        tr("Rows per page"),
                        Some(tr("Fetched when you open a table.").into()),
                        page_size_switch,
                        false,
                        p,
                    ))
                    .child(Self::card_row(
                        tr("Query row limit"),
                        Some(tr("Most rows one SQL run fetches (up to 500,000).").into()),
                        query_limit_switch,
                        true,
                        p,
                    )),
            )
    }

    // ─── Data: history ────────────────────────────────────────────────────────

    fn render_history_group(&self, p: &Palette, cx: &mut Context<Self>) -> Div {
        let record_switch = MantaSwitch::new("settings-history-record")
            .checked(!self.history_paused)
            .on_click(cx.listener(|this, checked: &bool, _, cx| {
                this.history_paused = !*checked;
                cx.emit(SettingsEvent::SetHistoryPaused(!*checked));
                cx.notify();
            }));

        let retention_switch = Self::segmented(
            "settings-retention",
            HistoryRetentionDays::ALL
                .into_iter()
                .map(|days| (days, trf!("{days} days", days = days.days()).into()))
                .collect(),
            self.history_retention_days,
            Rc::new(cx.listener(|this, days: &HistoryRetentionDays, _, cx| {
                this.history_retention_days = *days;
                cx.emit(SettingsEvent::SetHistoryRetentionDays(*days));
                cx.notify();
            })),
            p,
        );

        div()
            .flex()
            .flex_col()
            .child(Self::heading(tr("History"), None, None, p))
            .child(
                Self::card(p)
                    .child(Self::card_row(
                        tr("Record queries"),
                        Some(tr("Keep every query you run in local history.").into()),
                        record_switch,
                        false,
                        p,
                    ))
                    .child(Self::card_row(
                        tr("Keep for"),
                        Some(tr("Older runs are pruned after this.").into()),
                        retention_switch,
                        true,
                        p,
                    )),
            )
    }

    // ─── Data: storage and layouts ────────────────────────────────────────────

    fn render_storage_groups(&self, p: &Palette, cx: &mut Context<Self>) -> Div {
        let mono = mono_font(cx);

        let reset_control = if self.confirm_reset_layouts {
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    ghost_button("settings-reset-cancel", tr("Cancel"), None).on_click(cx.listener(
                        |this, _: &ClickEvent, _, cx| {
                            this.confirm_reset_layouts = false;
                            cx.notify();
                        },
                    )),
                )
                .child(
                    danger_button(
                        "settings-reset-confirm",
                        tr("Confirm Reset"),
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
                            .child(tr("Reset complete")),
                    )
                })
                .child(
                    danger_button(
                        "settings-reset-layouts",
                        tr("Reset Layouts"),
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
            .map_or_else(|| tr("Not persisted").to_string(), |p| p.display().to_string());
        let themes_dir_str = self
            .paths
            .themes_dir
            .as_ref()
            .map_or_else(|| tr("Not persisted").to_string(), |p| p.display().to_string());
        let table_prefs_str = self
            .paths
            .table_prefs
            .as_ref()
            .map_or_else(|| tr("Not persisted").to_string(), |p| p.display().to_string());
        let history_db_str = self.paths.history_db.display().to_string();
        let sessions_str = self.paths.data_dir.join("sessions").display().to_string();
        let accounts_str = self.paths.data_dir.join("accounts").display().to_string();

        let path_rows = [
            (tr("UI Preferences"), ui_prefs_str),
            (tr("Custom Themes"), themes_dir_str),
            (tr("Table Preferences"), table_prefs_str),
            (tr("Query History DB"), history_db_str),
            (tr("Agent Session Bundles"), sessions_str),
            (tr("Isolated AI Accounts"), accounts_str),
        ];

        div()
            .flex()
            .flex_col()
            .gap(ui_rem(26.))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .child(Self::heading(tr("Table layouts"), None, None, p))
                    .child(Self::card(p).child(Self::card_row(
                        tr("Reset column layouts"),
                        Some(tr("Clears saved widths, order, hidden and pinned columns. Filters and highlights stay.").into()),
                        reset_control,
                        false,
                        p,
                    ))),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .child(Self::heading(tr("Where Manta keeps things"), None, None, p))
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
                                        if copied { tr("Copied") } else { tr("Copy") },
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

impl SettingsPage {
    fn activate_license_key(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.license_busy.is_some() {
            return;
        }
        let key: String = self.license_input.read(cx).value().split_whitespace().collect();
        let Some(pk) = license::PUBLIC_KEY else {
            self.license_error = Some(license::LicenseError::NoPublicKey.to_string());
            self.license_manage_url = None;
            cx.notify();
            return;
        };
        let parsed = match license::verify_with(&pk, &key) {
            Ok(parsed) => parsed,
            Err(err) => {
                self.license_error = Some(err.to_string());
                self.license_manage_url = None;
                cx.notify();
                return;
            }
        };
        let parsed_email = parsed.email;
        let prev_key = license::current_key(cx);
        let api_base = license::http::api_base();
        self.license_busy = Some(tr("Activating..."));
        self.license_error = None;
        self.license_manage_url = None;
        cx.notify();

        let bg = cx.background_executor().clone();
        cx.spawn_in(window, async move |this, cx| {
            let key_req = key.clone();
            let res = bg
                .spawn(async move {
                    let dev_name = license::device::device_name();
                    license::http::request_activate(
                        &api_base,
                        &pk,
                        &key_req,
                        license::device::device_id(),
                        &dev_name,
                        license::device::device_os(),
                    )
                })
                .await;

            match res {
                Ok((lease_token, lease)) => {
                    if this
                        .update_in(cx, |this, window, cx| {
                            match license::apply_activated(&key, &lease_token, lease.clone(), cx) {
                                Ok(_) => {
                                    this.license_input
                                        .update(cx, |i, cx| i.set_value("", window, cx));
                                    this.license_error = None;
                                    this.license_manage_url = None;
                                }
                                Err(e) => this.license_error = Some(e),
                            }
                            this.license_busy = None;
                            cx.notify();
                        })
                        .is_err()
                    {
                        let _ = cx.update(|_, cx| {
                            if license::current_key(cx) == prev_key {
                                let _ = license::apply_activated(&key, &lease_token, lease, cx);
                            }
                        });
                    }
                }
                Err(license::http::ActivateError::LimitReached {
                    message,
                    manage_url,
                    ..
                }) => {
                    let _ = this.update(cx, |this, cx| {
                        this.license_error = Some(message);
                        this.license_manage_url =
                            Some(license::manage_url_with_email(&manage_url, &parsed_email));
                        this.license_busy = None;
                        cx.notify();
                    });
                }
                Err(
                    license::http::ActivateError::Rejected(msg)
                    | license::http::ActivateError::Network(msg),
                ) => {
                    let _ = this.update(cx, |this, cx| {
                        this.license_error = Some(msg);
                        this.license_manage_url = None;
                        this.license_busy = None;
                        cx.notify();
                    });
                }
            }
        })
        .detach();
    }

    fn remove_license_key(&mut self, cx: &mut Context<Self>) {
        if self.license_busy.is_some() {
            return;
        }
        match (license::current(cx), license::current_key(cx)) {
            (
                license::LicenseStatus::Pro(l) | license::LicenseStatus::Lapsed(l),
                Some(key),
            ) => {
                let api_base = license::http::api_base();
                let activation_id = l.activation_id;
                let device_id = l.device_id;
                let email = l.email;
                self.license_busy = Some(tr("Removing..."));
                self.license_error = None;
                self.license_manage_url = None;
                cx.notify();

                cx.spawn(async move |this, cx| {
                    let key_req = key.clone();
                    let act_req = activation_id.clone();
                    let net_res = cx
                        .background_executor()
                        .spawn(async move {
                            license::http::request_deactivate(
                                &api_base,
                                &key_req,
                                &act_req,
                                &device_id,
                            )
                        })
                        .await;

                    let should_clear = move |cx: &App| -> bool {
                        match (license::current(cx), license::current_key(cx)) {
                            (
                                license::LicenseStatus::Pro(cur)
                                | license::LicenseStatus::Lapsed(cur),
                                Some(k),
                            ) => k == key && cur.activation_id == activation_id,
                            (license::LicenseStatus::Invalid(_), _) => true,
                            _ => false,
                        }
                    };

                    if this
                        .update(cx, |this, cx| {
                            if should_clear(cx) {
                                if let Err(disk_err) = license::apply_deactivated(cx) {
                                    this.license_error = Some(disk_err);
                                    this.license_manage_url = None;
                                } else if net_res.is_err() {
                                    this.license_error = Some(
                                        tr("Removed from this device, but couldn't reach billing.mantadb.dev. Remove it in Manage devices to free the slot.")
                                            .into(),
                                    );
                                    this.license_manage_url =
                                        Some(license::manage_url_for(Some(&email)));
                                }
                            }
                            this.license_busy = None;
                            cx.notify();
                        })
                        .is_err()
                    {
                        let _ = cx.update(|cx| {
                            if should_clear(cx) {
                                let _ = license::apply_deactivated(cx);
                            }
                        });
                    }
                })
                .detach();
            }
            _ => {
                self.license_error = license::apply_deactivated(cx).err();
                self.license_manage_url = None;
                cx.notify();
            }
        }
    }

    fn render_license_page(&self, p: &Palette, _window: &mut Window, cx: &mut Context<Self>) -> Div {
        let busy = self.license_busy.is_some();
        let status = license::current(cx);
        let remove_label = if self.license_busy == Some(tr("Removing...")) {
            tr("Removing...")
        } else if matches!(status, license::LicenseStatus::Invalid(_)) {
            tr("Dismiss")
        } else {
            tr("Remove key")
        };
        let remove = || {
            outline_button("settings-license-remove", remove_label, None)
                .disabled(busy)
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    this.remove_license_key(cx);
                }))
        };
        let manage = |email: String| {
            outline_button("settings-license-manage", tr("Manage devices"), None).on_click(
                move |_: &ClickEvent, _, cx| {
                    cx.open_url(&license::manage_url_for(Some(&email)));
                },
            )
        };
        let key_actions = |email: String| {
            div()
                .flex()
                .items_center()
                .gap(ui_rem(8.))
                .child(manage(email))
                .child(remove())
        };
        let activate_label = if self.license_busy == Some(tr("Activating...")) {
            tr("Activating...")
        } else {
            tr("Activate")
        };
        let activate = primary_button("settings-license-activate", activate_label, None)
            .disabled(busy)
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                this.activate_license_key(window, cx);
            }));
        let input_row = Self::card_row(
            tr("License key"),
            None,
            div()
                .flex()
                .items_center()
                .gap(ui_rem(8.))
                .child(
                    div()
                        .w(ui_rem(260.))
                        .child(Input::new(&self.license_input).manta_input(InputSize::Regular)),
                )
                .child(activate),
            true,
            p,
        );
        let (card, notice) = match &status {
            license::LicenseStatus::Pro(l) => (
                Self::card(p).child(Self::card_row(
                    trf!("Pro — {email}", email = l.email),
                    Some(
                        trf!("Updates until {updates_until} · {active_devices} of {max_devices} devices", updates_until = l.updates_until, active_devices = l.active_devices, max_devices = l.max_devices)
                        .into(),
                    ),
                    key_actions(l.email.clone()),
                    false,
                    p,
                )),
                self.license_error.clone(),
            ),
            license::LicenseStatus::Lapsed(l) => (
                Self::card(p)
                    .child(Self::card_row(
                        trf!("Your key covers builds released through {updates_until}. This build is newer: renew, or download a build from before that date.", updates_until = l.updates_until),
                        None,
                        primary_button("settings-license-renew", tr("Renew"), None).on_click(
                            |_: &ClickEvent, _, cx| cx.open_url(license::RENEW_URL),
                        ),
                        false,
                        p,
                    ))
                    .child(Self::card_row(
                        tr("Key"),
                        None,
                        key_actions(l.email.clone()),
                        true,
                        p,
                    ))
                    .child(input_row),
                self.license_error.clone(),
            ),
            free => {
                let invalid = match free {
                    license::LicenseStatus::Invalid(msg) => Some(msg.clone()),
                    _ => None,
                };
                let is_invalid = invalid.is_some();
                let mut card = Self::card(p).child(Self::card_row(
                    tr("Free"),
                    None,
                    primary_button("settings-license-buy", tr("Buy Pro"), None)
                        .on_click(|_: &ClickEvent, _, cx| cx.open_url(license::BUY_URL)),
                    false,
                    p,
                ));
                if is_invalid {
                    card = card.child(Self::card_row(tr("Key"), None, remove(), true, p));
                }
                let card = card.child(input_row);
                (card, self.license_error.clone().or(invalid))
            }
        };
        div()
            .flex()
            .flex_col()
            .child(Self::heading(tr("Manta Pro"), None, None, p))
            .child(card)
            .when_some(notice, |d, msg| {
                let manage_url = self.license_manage_url.clone();
                d.child(
                    div()
                        .px(ui_rem(2.))
                        .pt(ui_rem(8.))
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap(ui_rem(8.))
                        .child(
                            div()
                                .min_w_0()
                                .max_w_full()
                                .type_role(TypeRole::Secondary)
                                .line_height(ui_rem(17.))
                                .text_color(rgb(p.danger))
                                .child(msg),
                        )
                        .when_some(manage_url, |row, url| {
                            row.child(
                                outline_button(
                                    "settings-license-error-manage",
                                    tr("Manage devices"),
                                    None,
                                )
                                .on_click(move |_: &ClickEvent, _, cx| cx.open_url(&url)),
                            )
                        }),
                )
            })
    }

    fn render_updates_page(&self, p: &Palette, cx: &mut Context<Self>) -> Div {
        let version = Self::card(p).child(Self::card_row(
            trf!("Version {display_version}", display_version = manta_app::update::version::display_version()),
            Some(format!("{} {}", std::env::consts::OS, std::env::consts::ARCH).into()),
            outline_button("settings-whats-new", tr("What's new"), None).disabled(true),
            false,
            p,
        ));
        let disabled = self.update_status.disabled;
        let auto = MantaSwitch::new("settings-update-auto")
            .checked(self.update_auto_check)
            .disabled(disabled)
            .on_click(cx.listener(|this, checked: &bool, _, cx| {
                this.update_auto_check = *checked;
                cx.emit(SettingsEvent::UpdateAutoCheck(*checked));
                cx.notify();
            }));
        let channel = Self::segmented(
            "update-channel",
            vec![
                (Channel::Stable, tr("Stable").into()),
                (Channel::Beta, tr("Beta").into()),
            ],
            self.update_channel,
            Rc::new(cx.listener(|this, c: &Channel, _, cx| {
                if this.update_status.disabled {
                    return;
                }
                this.update_channel = *c;
                cx.emit(SettingsEvent::UpdateChannel(*c));
                cx.notify();
            })),
            p,
        )
        .when(disabled, |d| d.opacity(0.55));
        let check = outline_button("settings-update-check", tr("Check now"), None)
            .disabled(disabled || self.update_status.checking)
            .on_click(cx.listener(|_, _, _, cx| cx.emit(SettingsEvent::CheckForUpdates)));
        let checks = Self::card(p)
            .when(disabled, |d| d.opacity(0.55))
            .child(Self::card_row(
                tr("Check for updates automatically"),
                None,
                auto,
                false,
                p,
            ))
            .child(Self::card_row(tr("Channel"), None, channel, true, p))
            .child(Self::card_row(tr("Check now"), None, check, true, p));
        div()
            .flex()
            .flex_col()
            .gap(ui_rem(26.))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .child(Self::heading(tr("Manta"), None, None, p))
                    .child(version),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .child(Self::heading(tr("Checking for updates"), None, None, p))
                    .child(checks)
                    .child(Self::caption(self.update_status.text.clone(), p)),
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

        let body_content = match self.route.section {
            SettingsSection::Appearance => {
                if self.route.theme_editor && self.theme_editor_draft.is_some() {
                    self.render_theme_editor(&p, cx)
                } else {
                    self.render_appearance_section(&p, cx)
                }
            }
            SettingsSection::Agents => self.render_agents_page(&p, cx),
            SettingsSection::Accounts => self.render_accounts_page(&p, cx),
            SettingsSection::Mcp => self.render_mcp_section(&p, cx),
            SettingsSection::Data => self.render_data_page(&p, cx),
            SettingsSection::License => self.render_license_page(&p, window, cx),
            SettingsSection::Updates => self.render_updates_page(&p, cx),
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
                            .child(
                                div()
                                    .id("settings-page-scroll")
                                    .flex_1()
                                    .min_h_0()
                                    .overflow_y_scroll()
                                    .track_scroll(&self.page_scroll)
                                    .px(ui_rem(28.))
                                    .py(ui_rem(22.))
                                    .child(
                                        div()
                                            .w_full()
                                            .pb_4()
                                            .children(self.render_back_link(&p, cx))
                                            .child(body_content),
                                    ),
                            ),
                    ),
            )
    }
}

/// Built-in agents split into (found on PATH, not found), each in `BuiltInAgent::ALL` order.
fn agent_groups(
    detected: &HashMap<BuiltInAgent, Option<PathBuf>>,
) -> (Vec<BuiltInAgent>, Vec<BuiltInAgent>) {
    BuiltInAgent::ALL
        .into_iter()
        .partition(|a| detected.get(a).and_then(Option::as_ref).is_some())
}

/// The CLI inputs hold text that differs from the saved override, as committing would store
/// it (trimmed).
fn cli_inputs_differ(saved: &BuiltInAgentOverride, bin: &str, args: &str) -> bool {
    let saved_bin = saved.binary_path.as_ref().map(|p| p.to_string_lossy()).unwrap_or_default();
    bin.trim() != saved_bin.trim() || args.trim() != saved.extra_args.trim()
}

#[cfg(test)]
mod tests {
    use super::{agent_groups, cli_inputs_differ};
    use manta_core::agent::BuiltInAgent;
    use std::collections::HashMap;
    use std::path::PathBuf;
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

        // Opening a built-in writes nothing; the first change makes the copy.
        assert_eq!(draft.existing_id, None);
        assert_eq!(draft.origin_built_in.as_deref(), Some("dracula"));
        assert_eq!(draft.current.name, "Dracula");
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
        let mut draft = Some(ThemeEditorDraftState::from_customize(&dracula, &[]));
        let clear_preview = navigate_settings_route(
            &mut route,
            &mut draft,
            SettingsRoute::section(SettingsSection::Data),
        );
        assert!(clear_preview);
        assert!(!route.theme_editor);
        assert_eq!(route.section, SettingsSection::Data);
        assert!(draft.is_none());

        // Leaving via Esc resets route.theme_editor = false and signals clear_preview_theme.
        let mut route = SettingsRoute::theme_editor();
        let mut draft = Some(ThemeEditorDraftState::from_customize(&dracula, &[]));
        let (consumed, clear_preview) = escape_settings_route(&mut route, &mut draft);
        assert!(consumed);
        assert!(clear_preview);
        assert!(!route.theme_editor);
        assert_eq!(route.section, SettingsSection::Appearance);
        assert!(draft.is_none());
    }

    #[test]
    fn agents_split_into_installed_and_not_installed() {
        let mut d = HashMap::new();
        d.insert(BuiltInAgent::Codex, Some(PathBuf::from("/usr/bin/codex")));
        d.insert(BuiltInAgent::ClaudeCode, None);
        let (inst, not) = agent_groups(&d);
        assert_eq!(inst, vec![BuiltInAgent::Codex]);
        assert!(not.contains(&BuiltInAgent::ClaudeCode) && not.contains(&BuiltInAgent::Pi));
        assert!(!not.contains(&BuiltInAgent::Codex));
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
