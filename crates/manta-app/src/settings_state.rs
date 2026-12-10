//! Pure routing and theme-editor state for Settings (GPUI-free for unit testing).

use manta_core::agent::BuiltInAgent;

use crate::ui::theme_catalog::{CoreColorField, ThemeDefinition, ThemeKind, apply_core_edit};
use crate::ui::theme_store::slugify_theme_id;
use crate::ui::tokens::{MAX_MONO_FONT_SIZE, MIN_MONO_FONT_SIZE, UiScale, clamp_mono_font_size};

/// Top-level pages of Settings, in nav order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SettingsSection {
    Appearance,
    Agents,
    Accounts,
    Mcp,
    Data,
    Updates,
}

impl SettingsSection {
    pub const ALL: [Self; 6] = [
        Self::Appearance,
        Self::Agents,
        Self::Accounts,
        Self::Mcp,
        Self::Data,
        Self::Updates,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Appearance => "Appearance",
            Self::Agents => "Agents",
            Self::Accounts => "Accounts",
            Self::Mcp => "MCP",
            Self::Data => "Data",
            Self::Updates => "Updates",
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
    fn six_flat_sections_in_order() {
        use SettingsSection::*;
        assert_eq!(SettingsSection::ALL, [Appearance, Agents, Accounts, Mcp, Data, Updates]);
        let labels: Vec<_> = SettingsSection::ALL.iter().map(|s| s.label()).collect();
        assert_eq!(labels, ["Appearance", "Agents", "Accounts", "MCP", "Data", "Updates"]);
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
