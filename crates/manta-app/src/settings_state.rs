//! Pure routing and theme-editor state for Settings (GPUI-free for unit testing).

use crate::i18n::tr;
use crate::trf;
use std::collections::HashMap;
use std::path::PathBuf;

use manta_core::agent::{AgentId, BuiltInAgent};

use crate::ui::prefs::AiAgentPrefs;

use crate::ui::theme_catalog::{CoreColorField, ThemeDefinition, ThemeKind, apply_core_edit};
use crate::ui::theme_store::slugify_theme_id;
use crate::ui::tokens::{MAX_MONO_FONT_SIZE, MIN_MONO_FONT_SIZE, UiScale, clamp_mono_font_size};

/// Which dropdown popover on Settings → Agents is currently open (at most one).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentsPopover {
    DefaultAgent,
    GlobalPermissions,
    AgentPermissions(BuiltInAgent),
}

/// Updates the active Settings → Agents popover state; a close event for a non-active popover
/// leaves any newly opened sibling popover intact.
pub fn next_agents_popover(
    current: Option<AgentsPopover>,
    key: AgentsPopover,
    is_open: bool,
) -> Option<AgentsPopover> {
    if is_open {
        Some(key)
    } else if current == Some(key) {
        None
    } else {
        current
    }
}

/// One entry in the Settings → Agents → Default agent dropdown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DefaultAgentOption {
    pub id: Option<AgentId>,
    pub label: String,
    pub note: Option<&'static str>,
}

/// Ordered options for the Default agent dropdown: `Auto (first installed)`, enabled installed
/// built-in agents, enabled custom profiles, plus the currently saved default if it is currently
/// disabled or not found so the dropdown stays consistent with the trigger label.
pub fn default_agent_options(
    prefs: &AiAgentPrefs,
    detected: &HashMap<BuiltInAgent, Option<PathBuf>>,
) -> Vec<DefaultAgentOption> {
    let mut out = vec![DefaultAgentOption {
        id: None,
        label: tr("Auto (first installed)").into(),
        note: None,
    }];
    for agent in BuiltInAgent::ALL {
        let installed = detected.get(&agent).and_then(Option::as_ref).is_some();
        if prefs.is_builtin_enabled(agent) && installed {
            out.push(DefaultAgentOption {
                id: Some(AgentId::BuiltIn(agent)),
                label: agent.display_name().into(),
                note: None,
            });
        }
    }
    for prof in &prefs.custom_profiles {
        if prof.enabled && !prof.name.trim().is_empty() && !prof.command.trim().is_empty() {
            out.push(DefaultAgentOption {
                id: Some(AgentId::CustomProfile(prof.id.clone())),
                label: prof.name.clone(),
                note: None,
            });
        }
    }
    if let Some(selected) = &prefs.default_agent
        && !out.iter().any(|o| o.id.as_ref() == Some(selected))
    {
        match selected {
            AgentId::BuiltIn(agent) => {
                let installed = detected.get(agent).and_then(Option::as_ref).is_some();
                let note = if !installed {
                    Some(tr("not found"))
                } else {
                    Some(tr("disabled"))
                };
                out.push(DefaultAgentOption {
                    id: Some(selected.clone()),
                    label: agent.display_name().into(),
                    note,
                });
            }
            AgentId::CustomProfile(id) => {
                if let Some(prof) = prefs.custom_profile(id) {
                    out.push(DefaultAgentOption {
                        id: Some(selected.clone()),
                        label: prof.name.clone(),
                        note: Some(tr("disabled")),
                    });
                }
            }
            AgentId::AdHocCustom => {}
        }
    }
    out
}

/// Top-level pages of Settings, in nav order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SettingsSection {
    Appearance,
    Agents,
    Accounts,
    Mcp,
    Data,
    License,
    Updates,
}

impl SettingsSection {
    pub const ALL: [Self; 7] = [
        Self::Appearance,
        Self::Agents,
        Self::Accounts,
        Self::Mcp,
        Self::Data,
        Self::License,
        Self::Updates,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Appearance => tr("Appearance"),
            Self::Agents => tr("Agents"),
            Self::Accounts => tr("Accounts"),
            Self::Mcp => "MCP",
            Self::Data => tr("Data"),
            Self::License => tr("License"),
            Self::Updates => tr("Updates"),
        }
    }
}

/// Active route inside Settings: the page, the agent whose row is expanded on Agents, and
/// whether the theme editor is open.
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

/// The expanded agent whose program and arguments must be committed before moving to `next`.
pub fn agent_to_commit(current: &SettingsRoute, next: &SettingsRoute) -> Option<BuiltInAgent> {
    current.agent_detail.filter(|a| next.agent_detail != Some(*a))
}

/// Handles `Esc` inside Settings: collapses an expanded agent, or leaves the theme editor for
/// Appearance. Returns `false` at the top level so the caller closes Settings.
pub fn step_back_on_escape(route: &mut SettingsRoute) -> bool {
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

/// Theme editor state. Every change is saved as it is made: [`Self::autosave_def`] gives the
/// definition to write, and the first one on a built-in names its copy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThemeEditorDraftState {
    /// Id of the custom theme being edited; `None` until a built-in's copy is first written.
    pub existing_id: Option<String>,
    /// Id of the built-in this draft started from, if any.
    pub origin_built_in: Option<String>,
    pub initial: ThemeDefinition,
    pub current: ThemeDefinition,
}

/// What "Revert to when opened" does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RevertAction {
    Nothing,
    /// Write `initial` back (a custom theme edited since it was opened).
    Restore,
    /// Delete the copy made from a built-in and select the built-in again.
    DeleteCopy { copy_id: String, restore_id: String, kind: ThemeKind },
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
            origin_built_in: None,
            initial: cloned.clone(),
            current: cloned,
        }
    }

    /// Opens a custom theme in place (`existing_id = Some(id)`), or a built-in unchanged
    /// (`existing_id = None`, `origin_built_in = Some(id)`) until the first change copies it.
    pub fn from_customize(source: &ThemeDefinition, _existing_ids: &[String]) -> Self {
        if source.built_in {
            return Self {
                existing_id: None,
                origin_built_in: Some(source.id.clone()),
                initial: source.clone(),
                current: source.clone(),
            };
        }
        Self {
            existing_id: Some(source.id.clone()),
            origin_built_in: None,
            initial: source.clone(),
            current: source.clone(),
        }
    }

    /// The definition to write now. The first call names a built-in's copy "<Name> (custom)"
    /// and fixes its id (unique among `existing_ids`); later calls keep that id whatever the
    /// name becomes, so the file is never renamed.
    pub fn autosave_def(&mut self, existing_ids: &[String]) -> ThemeDefinition {
        let mut out = self.current.clone();
        out.built_in = false;
        let trimmed = out.name.trim();
        out.name = if trimmed.is_empty() {
            self.initial.name.clone()
        } else {
            trimmed.to_string()
        };
        match &self.existing_id {
            Some(id) => out.id = id.clone(),
            None => {
                if self.origin_built_in.is_some() && out.name == self.initial.name {
                    out.name = format!("{} (custom)", out.name);
                }
                out.id = slugify_theme_id(&out.name, existing_ids);
                self.existing_id = Some(out.id.clone());
                self.current.name = out.name.clone();
            }
        }
        out
    }

    /// A custom theme writes on every change; a built-in only once the draft differs from it.
    pub fn should_autosave(&self) -> bool {
        self.existing_id.is_some() || self.is_dirty()
    }

    pub fn revert_action(&self) -> RevertAction {
        match (&self.origin_built_in, &self.existing_id) {
            (Some(origin), Some(copy)) => RevertAction::DeleteCopy {
                copy_id: copy.clone(),
                restore_id: origin.clone(),
                kind: self.initial.kind,
            },
            (None, Some(_)) if self.is_dirty() => RevertAction::Restore,
            _ => RevertAction::Nothing,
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

/// Navigates to `next` and drops any theme editor draft when leaving the editor. Returns `true`
/// when `clear_preview_theme` must be called.
pub fn navigate_settings_route(
    route: &mut SettingsRoute,
    draft: &mut Option<ThemeEditorDraftState>,
    next: SettingsRoute,
) -> bool {
    let exited_editor = (route.theme_editor || draft.is_some()) && !next.theme_editor;
    *route = next;
    if exited_editor {
        *draft = None;
    }
    exited_editor
}

/// Applies `Esc` step-back to `(route, draft)` and returns `(consumed, should_clear_preview)`.
pub fn escape_settings_route(
    route: &mut SettingsRoute,
    draft: &mut Option<ThemeEditorDraftState>,
) -> (bool, bool) {
    let was_editor = route.theme_editor;
    let consumed = step_back_on_escape(route);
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

/// What the Settings > Updates page shows about the update checker.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct UpdateStatusLine {
    pub disabled: bool,
    pub checking: bool,
    pub text: String,
}

/// Caption under the update controls. `last_checked` is already formatted `HH:MM`;
/// `available` is the offered version, if any.
pub fn status_text(
    disabled: bool,
    error: Option<&str>,
    last_checked: Option<&str>,
    available: Option<&str>,
) -> String {
    if disabled {
        return tr("Updates are off for this build.").to_string();
    }
    if let Some(e) = error {
        return e.to_string();
    }
    match (last_checked, available) {
        (Some(t), Some(v)) => trf!("Last checked {time} · v{version} available", time = t, version = v),
        (Some(t), None) => trf!("Last checked {time} · up to date", time = t),
        (None, _) => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_line_text() {
        assert_eq!(status_text(true, Some("x"), Some("09:05"), None), "Updates are off for this build.");
        assert_eq!(status_text(false, Some("Could not reach GitHub."), Some("09:05"), None), "Could not reach GitHub.");
        assert_eq!(status_text(false, None, Some("09:05"), None), "Last checked 09:05 \u{b7} up to date");
        assert_eq!(status_text(false, None, Some("09:05"), Some("0.2.1")), "Last checked 09:05 \u{b7} v0.2.1 available");
        assert_eq!(status_text(false, None, None, None), "");
    }

    #[test]
    fn ui_scale_steps_one_notch_and_stops_at_the_ends() {
        assert_eq!(step_ui_scale(UiScale::S100, 1), UiScale::S110);
        assert_eq!(step_ui_scale(UiScale::S100, -1), UiScale::S90);
        assert_eq!(step_ui_scale(UiScale::S90, -1), UiScale::S90);
        assert_eq!(step_ui_scale(UiScale::S130, 1), UiScale::S130);
    }

    #[test]
    fn seven_flat_sections_in_order() {
        use SettingsSection::*;
        assert_eq!(SettingsSection::ALL, [Appearance, Agents, Accounts, Mcp, Data, License, Updates]);
        let labels: Vec<_> = SettingsSection::ALL.iter().map(|s| s.label()).collect();
        assert_eq!(labels, ["Appearance", "Agents", "Accounts", "MCP", "Data", "License", "Updates"]);
    }

    #[test]
    fn escape_collapses_agent_then_closes() {
        let mut r = SettingsRoute::agent_detail(BuiltInAgent::Codex);
        assert!(step_back_on_escape(&mut r));
        assert_eq!(r, SettingsRoute::section(SettingsSection::Agents));
        assert!(!step_back_on_escape(&mut r));
    }

    #[test]
    fn escape_leaves_theme_editor_to_appearance_and_drops_draft() {
        let dracula = crate::ui::theme_catalog::find_built_in("dracula").unwrap();
        let mut r = SettingsRoute::theme_editor();
        let mut draft = Some(ThemeEditorDraftState::from_customize(&dracula, &[]));
        assert_eq!(escape_settings_route(&mut r, &mut draft), (true, true));
        assert_eq!(r, SettingsRoute::section(SettingsSection::Appearance));
        assert!(draft.is_none());
    }

    #[test]
    fn first_autosave_of_builtin_makes_named_copy_with_stable_id() {
        let builtin = crate::ui::theme_catalog::find_built_in("manta-dark").unwrap();
        let mut d = ThemeEditorDraftState::from_customize(&builtin, &[]);
        d.set_core_color(CoreColorField::Accent, 0x112233);
        let first = d.autosave_def(&[]);
        assert_eq!(first.name, format!("{} (custom)", builtin.name));
        assert!(!first.built_in);
        d.set_name("Renamed");
        let second = d.autosave_def(std::slice::from_ref(&first.id));
        assert_eq!(second.id, first.id);
        assert_eq!(second.name, "Renamed");
    }

    #[test]
    fn copy_id_avoids_taken_ids() {
        let builtin = crate::ui::theme_catalog::find_built_in("manta-dark").unwrap();
        let mut d = ThemeEditorDraftState::from_customize(&builtin, &[]);
        let taken = vec![slugify_theme_id(&format!("{} (custom)", builtin.name), &[])];
        assert_ne!(d.autosave_def(&taken).id, taken[0]);
    }

    #[test]
    fn revert_deletes_copy_of_builtin_but_restores_custom() {
        let builtin = crate::ui::theme_catalog::find_built_in("manta-dark").unwrap();
        let mut d = ThemeEditorDraftState::from_customize(&builtin, &[]);
        assert_eq!(d.revert_action(), RevertAction::Nothing);
        d.set_core_color(CoreColorField::Accent, 0x112233);
        let saved = d.autosave_def(&[]);
        assert_eq!(
            d.revert_action(),
            RevertAction::DeleteCopy {
                copy_id: saved.id.clone(),
                restore_id: builtin.id.clone(),
                kind: builtin.kind,
            }
        );

        let mut c = ThemeEditorDraftState::from_customize(&saved, std::slice::from_ref(&saved.id));
        c.set_core_color(CoreColorField::Accent, 0x445566);
        assert_eq!(c.revert_action(), RevertAction::Restore);
    }

    #[test]
    fn leaving_an_expanded_agent_commits_it() {
        let open = SettingsRoute::agent_detail(BuiltInAgent::Codex);
        let accounts = SettingsRoute::section(SettingsSection::Accounts);
        assert_eq!(agent_to_commit(&open, &accounts), Some(BuiltInAgent::Codex));
        assert_eq!(
            agent_to_commit(&open, &SettingsRoute::agent_detail(BuiltInAgent::ClaudeCode)),
            Some(BuiltInAgent::Codex)
        );
        assert_eq!(agent_to_commit(&open, &open), None);
        assert_eq!(agent_to_commit(&accounts, &open), None);
    }

    #[test]
    fn built_in_draft_saves_only_once_it_differs() {
        let builtin = crate::ui::theme_catalog::find_built_in("manta-dark").unwrap();
        let mut d = ThemeEditorDraftState::from_customize(&builtin, &[]);
        d.set_kind(ThemeKind::Light);
        d.set_kind(ThemeKind::Dark);
        assert!(!d.should_autosave(), "toggled back: nothing to save");
        d.set_name("Renamed");
        assert!(d.should_autosave(), "a typed name is a change");

        let custom = d.autosave_def(&[]);
        let c = ThemeEditorDraftState::from_customize(&custom, &[]);
        assert!(c.should_autosave(), "a custom theme always writes in place");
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

    #[test]
    fn default_agent_options_lists_auto_installed_custom_and_retains_unavailable_selected() {
        let mut detected = std::collections::HashMap::new();
        detected.insert(
            BuiltInAgent::ClaudeCode,
            Some(std::path::PathBuf::from("/bin/claude")),
        );
        detected.insert(
            BuiltInAgent::Antigravity,
            Some(std::path::PathBuf::from("/bin/agy")),
        );
        detected.insert(BuiltInAgent::Codex, None);

        let mut prefs = crate::ui::prefs::AiAgentPrefs {
            default_agent: Some(manta_core::agent::AgentId::BuiltIn(BuiltInAgent::Codex)),
            ..Default::default()
        };
        prefs.builtin_overrides.insert(
            BuiltInAgent::Antigravity,
            manta_core::agent::BuiltInAgentOverride {
                enabled: false,
                ..Default::default()
            },
        );
        prefs.custom_profiles.push(manta_core::agent::CustomAgentProfile {
            id: "p1".into(),
            name: "My CLI".into(),
            command: "my-cli".into(),
            enabled: true,
        });

        let opts = default_agent_options(&prefs, &detected);
        assert_eq!(opts[0].id, None);
        assert_eq!(opts[0].label, "Auto (first installed)");
        assert!(opts
            .iter()
            .any(|o| o.id == Some(manta_core::agent::AgentId::BuiltIn(BuiltInAgent::ClaudeCode))));
        assert!(!opts
            .iter()
            .any(|o| o.id == Some(manta_core::agent::AgentId::BuiltIn(BuiltInAgent::Antigravity))));
        assert!(opts
            .iter()
            .any(|o| o.id == Some(manta_core::agent::AgentId::CustomProfile("p1".into()))));
        let codex = opts
            .iter()
            .find(|o| o.id == Some(manta_core::agent::AgentId::BuiltIn(BuiltInAgent::Codex)))
            .unwrap();
        assert_eq!(codex.note, Some("not found"));
    }

    #[test]
    fn closing_previous_agents_popover_does_not_clobber_newly_opened_one() {
        let mut open = Some(AgentsPopover::DefaultAgent);
        open = next_agents_popover(open, AgentsPopover::GlobalPermissions, true);
        assert_eq!(open, Some(AgentsPopover::GlobalPermissions));
        // Stale close event from DefaultAgent must leave GlobalPermissions open.
        open = next_agents_popover(open, AgentsPopover::DefaultAgent, false);
        assert_eq!(open, Some(AgentsPopover::GlobalPermissions));
        // Close event for the active popover closes it.
        open = next_agents_popover(open, AgentsPopover::GlobalPermissions, false);
        assert_eq!(open, None);
    }
}
