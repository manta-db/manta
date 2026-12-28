//! Active theme: resolves the palette, syntax highlight theme, terminal palette,
//! and typography scale from `UiPrefs`, custom themes, and optional live preview,
//! applying them to `gpui-component` and following OS appearance changes.

use crate::i18n::tr;
use crate::trf;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use gpui_kit::component::highlighter::{HighlightTheme, SyntaxColors, ThemeStyle};
use gpui_kit::component::{Theme, ThemeColor, ThemeMode};
use gpui_kit::{App, FontFallbacks, Global, Hsla, Rgba, SharedString, Window, WindowAppearance, px, rgb};
use manta_terminal::colors::{TERMINAL_DARK, TerminalPalette};

use crate::i18n::Language;

use super::prefs::{PrefsWriter, ThemePref, UiPrefs};
use super::theme_catalog::{
    DEFAULT_DARK_THEME_ID, DEFAULT_LIGHT_THEME_ID, ThemeDefinition, ThemeKind, built_in_themes,
    derive_palette, derive_terminal_palette, find_built_in, mix_rgb,
};
use super::theme_store::{
    default_themes_dir, delete_custom_theme, load_custom_themes, save_custom_theme,
    slugify_theme_id,
};
use super::tokens::{
    BASE_REM_PX, DARK, DEFAULT_MONO_FONT_SIZE, LIGHT, Palette, RADIUS_LG, RADIUS_MD, UiScale,
    clamp_mono_font_size,
    contrast,
};
use super::window_chrome::{ChromeOs, WINDOW_RADIUS};

/// Legacy static palette resolver for `pref`; `System` follows the OS appearance.
pub fn resolve_palette(pref: ThemePref, os_dark: bool) -> &'static Palette {
    match pref {
        ThemePref::Dark => &DARK,
        ThemePref::Light => &LIGHT,
        ThemePref::System if os_dark => &DARK,
        ThemePref::System => &LIGHT,
    }
}

fn default_dark_theme() -> ThemeDefinition {
    find_built_in(DEFAULT_DARK_THEME_ID)
        .or_else(|| built_in_themes().into_iter().next())
        .expect("built-in themes non-empty")
}

/// Pure theme resolver for `prefs` + OS appearance + loaded custom themes.
///
/// Under `ThemePref::System`, `os_dark = true` resolves `prefs.dark_theme_id` and
/// `os_dark = false` resolves `prefs.light_theme_id`. Missing, deleted, or
/// opposite-kind theme IDs silently fall back to `"manta-dark"` / `"manta-light"`.
pub fn resolve_theme_for_prefs(
    prefs: &UiPrefs,
    os_dark: bool,
    custom: &[ThemeDefinition],
) -> ThemeDefinition {
    let want_dark = match prefs.theme {
        ThemePref::Dark => true,
        ThemePref::Light => false,
        ThemePref::System => os_dark,
    };
    let (id, want_kind, fallback_id) = if want_dark {
        (
            prefs.dark_theme_id.as_str(),
            ThemeKind::Dark,
            DEFAULT_DARK_THEME_ID,
        )
    } else {
        (
            prefs.light_theme_id.as_str(),
            ThemeKind::Light,
            DEFAULT_LIGHT_THEME_ID,
        )
    };
    find_built_in(id)
        .or_else(|| custom.iter().find(|t| t.id == id).cloned())
        .filter(|t| t.kind == want_kind)
        .or_else(|| find_built_in(fallback_id))
        .unwrap_or_else(default_dark_theme)
}

fn is_dark(appearance: WindowAppearance) -> bool {
    matches!(
        appearance,
        WindowAppearance::Dark | WindowAppearance::VibrantDark
    )
}

fn syntax_style(rgb_hex: u32, italic: bool) -> Option<ThemeStyle> {
    let hex = format!("#{:06x}", rgb_hex & 0x00ff_ffff);
    let value = if italic {
        serde_json::json!({ "color": hex, "font_style": "italic" })
    } else {
        serde_json::json!({ "color": hex })
    };
    serde_json::from_value(value).ok()
}

fn apply_syntax_colors(def: &ThemeDefinition, syntax: &mut SyntaxColors) {
    let c = &def.core;
    let o = &def.overrides;

    let keyword = syntax_style(c.sql_keyword, false);
    syntax.keyword = keyword;
    syntax.preproc = keyword;
    syntax.operator = syntax_style(o.sql_operator.unwrap_or(c.sql_keyword), false);

    let string = syntax_style(c.sql_string, false);
    syntax.string = string;
    syntax.string_escape = string;
    syntax.string_regex = string;

    let comment = syntax_style(o.sql_comment.unwrap_or(c.muted), true);
    syntax.comment = comment;
    syntax.comment_doc = comment;

    let number = syntax_style(o.sql_number.unwrap_or(c.warning), false);
    syntax.number = number;
    syntax.boolean = number;
    syntax.constant = number;

    let function = syntax_style(o.sql_function.unwrap_or(c.accent), false);
    syntax.function = function;
    syntax.constructor = function;

    let ty = syntax_style(
        o.sql_type
            .unwrap_or_else(|| mix_rgb(c.sql_keyword, c.success, 0.5)),
        false,
    );
    syntax.type_ = ty;
    syntax.enum_ = ty;
    syntax.attribute = ty;

    let text = syntax_style(c.text, false);
    syntax.variable = text;
    syntax.property = text;
    syntax.primary = text;

    let punct = syntax_style(c.muted, false);
    syntax.punctuation = punct;
    syntax.punctuation_bracket = punct;
    syntax.punctuation_delimiter = punct;
}

/// Maps `CoreThemeColors` and `ThemeOverrides` into `gpui-component`'s [`HighlightTheme`]
/// and [`SyntaxColors`] per spec §6.1.
pub fn build_highlight_theme(def: &ThemeDefinition, p: &Palette) -> HighlightTheme {
    let mut theme = match def.kind {
        ThemeKind::Dark => (*HighlightTheme::default_dark()).clone(),
        ThemeKind::Light => (*HighlightTheme::default_light()).clone(),
    };
    theme.name = def.name.clone();
    theme.appearance = match def.kind {
        ThemeKind::Dark => ThemeMode::Dark,
        ThemeKind::Light => ThemeMode::Light,
    };

    theme.style.editor_background = Some(hsla_from_rgb(p.panel));
    theme.style.editor_foreground = Some(hsla_from_rgb(p.text));
    theme.style.editor_gutter_background = Some(hsla_from_rgb(p.panel));
    theme.style.editor_active_line = Some(hsla_from_rgb(p.hover));
    theme.style.editor_line_number = Some(hsla_from_rgb(p.muted));
    theme.style.editor_active_line_number = Some(hsla_from_rgb(p.text));
    apply_syntax_colors(def, &mut theme.style.syntax);

    theme
}

/// Active resolved theme state stored in GPUI globals.
pub struct ActiveTheme {
    pub pref: ThemePref,
    pub def: ThemeDefinition,
    pub palette: Palette,
    pub terminal_palette: TerminalPalette,
    pub ui_scale: UiScale,
    pub mono_font_size: f32,
}

impl Global for ActiveTheme {}

/// Startup facts and theme library state the runtime needs across switches.
struct ThemeSettings {
    prefs_path: Option<PathBuf>,
    themes_dir: Option<PathBuf>,
    /// Geist and JetBrains Mono were registered; otherwise keep the system fonts
    /// (GPUI panics on a family it cannot find).
    embedded_fonts: bool,
    /// The one writer of `ui.json` (theme switch and column toggles alike).
    writer: PrefsWriter,
    custom_themes: Vec<ThemeDefinition>,
    preview: Option<ThemeDefinition>,
}

impl Global for ThemeSettings {}

/// Active UI palette by value (dark until the theme is initialized).
pub fn palette(cx: &App) -> Palette {
    cx.try_global::<ActiveTheme>()
        .map_or(DARK, |active| active.palette)
}

/// Active terminal ANSI/fg/bg/cursor palette (dark until the theme is initialized).
pub fn terminal_palette(cx: &App) -> TerminalPalette {
    cx.try_global::<ActiveTheme>()
        .map_or(TERMINAL_DARK, |active| active.terminal_palette)
}

/// Active UI scale preset (`100%` until initialized).
pub fn ui_scale(cx: &App) -> UiScale {
    cx.try_global::<ActiveTheme>()
        .map_or(UiScale::default(), |active| active.ui_scale)
}

/// Active UI scale multiplier (`1.0` until initialized).
pub fn ui_scale_factor(cx: &App) -> f32 {
    ui_scale(cx).factor()
}

/// Active monospace font size in pixels (`13.0` until initialized).
pub fn mono_font_size(cx: &App) -> f32 {
    cx.try_global::<ActiveTheme>()
        .map_or(DEFAULT_MONO_FONT_SIZE, |active| active.mono_font_size)
}

/// Active theme definition (or `"manta-dark"` before initialization).
pub fn active_theme_def(cx: &App) -> ThemeDefinition {
    cx.try_global::<ActiveTheme>()
        .map(|active| active.def.clone())
        .unwrap_or_else(default_dark_theme)
}

/// All available themes: the 14 built-in presets followed by loaded custom themes.
pub fn all_themes(cx: &App) -> Vec<ThemeDefinition> {
    let mut themes = built_in_themes();
    if let Some(settings) = cx.try_global::<ThemeSettings>() {
        themes.extend(settings.custom_themes.iter().cloned());
    }
    themes
}

/// Directory holding custom/imported theme JSON files (`<config_dir>/manta/themes`).
pub fn themes_dir(cx: &App) -> Option<PathBuf> {
    cx.try_global::<ThemeSettings>()
        .and_then(|s| s.themes_dir.clone())
        .or_else(default_themes_dir)
}

/// The mono family: JetBrains Mono when the embedded fonts registered, else the theme's
/// fallback. GPUI panics on a family it cannot find, so views never name it directly.
pub fn mono_font(cx: &App) -> SharedString {
    Theme::global(cx).mono_font_family.clone()
}

/// The family of the embedded agent terminal: the mono family when the embedded fonts
/// registered (JetBrains Mono, set in `apply`), else DejaVu Sans Mono.
/// To revert the terminal to DejaVu Sans Mono, make this return `"DejaVu Sans Mono".into()`.
pub fn terminal_font(cx: &App) -> SharedString {
    if cx
        .try_global::<ThemeSettings>()
        .is_some_and(|s| s.embedded_fonts)
    {
        mono_font(cx)
    } else {
        "DejaVu Sans Mono".into()
    }
}

/// `0xRRGGBB` at `alpha` (0..=1).
pub fn with_alpha(color: u32, alpha: f32) -> Rgba {
    Rgba {
        a: alpha,
        ..rgb(color)
    }
}

/// Converts a `0xRRGGBB` integer to GPUI `Hsla`.
pub fn hsla_from_rgb(rgb_hex: u32) -> Hsla {
    rgb(rgb_hex & 0x00ff_ffff).into()
}

fn sort_custom_themes(themes: &mut [ThemeDefinition]) {
    themes.sort_by(|a, b| {
        a.name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then_with(|| a.id.cmp(&b.id))
    });
}

fn update_prefs_for_theme_selection(prefs: &mut UiPrefs, id: &str, kind: ThemeKind) {
    match kind {
        ThemeKind::Dark => {
            prefs.dark_theme_id = id.to_string();
            if prefs.light_theme_id == id {
                prefs.light_theme_id = DEFAULT_LIGHT_THEME_ID.to_string();
            }
            if prefs.theme == ThemePref::Light {
                prefs.theme = ThemePref::Dark;
            }
        }
        ThemeKind::Light => {
            prefs.light_theme_id = id.to_string();
            if prefs.dark_theme_id == id {
                prefs.dark_theme_id = DEFAULT_DARK_THEME_ID.to_string();
            }
            if prefs.theme == ThemePref::Dark {
                prefs.theme = ThemePref::Light;
            }
        }
    }
}

fn has_preview(cx: &App) -> bool {
    cx.try_global::<ThemeSettings>()
        .is_some_and(|s| s.preview.is_some())
}

fn try_theme_settings_mut(cx: &mut App) -> Option<&mut ThemeSettings> {
    cx.has_global::<ThemeSettings>()
        .then(|| cx.global_mut::<ThemeSettings>())
}

fn clear_preview_slot(cx: &mut App) -> bool {
    try_theme_settings_mut(cx)
        .and_then(|s| s.preview.take())
        .is_some()
}

/// Applies the saved preferences and custom themes to the window and follows OS appearance
/// changes while the preference is `System`. Call once, before the first view renders.
/// Returns the prefs it loaded, so the shell need not read the file again.
pub fn init_theme(
    prefs_path: Option<PathBuf>,
    embedded_fonts: bool,
    window: &mut Window,
    cx: &mut App,
) -> UiPrefs {
    let prefs = prefs_path.as_deref().map(UiPrefs::load).unwrap_or_default();
    apply_language(prefs.language);
    let themes_dir = prefs_path
        .as_deref()
        .and_then(Path::parent)
        .filter(|d| !d.as_os_str().is_empty())
        .map(|d| d.join("themes"))
        .or_else(default_themes_dir);
    let custom_themes = themes_dir
        .as_deref()
        .map(load_custom_themes)
        .unwrap_or_default();

    cx.set_global(ThemeSettings {
        prefs_path,
        themes_dir,
        embedded_fonts,
        writer: PrefsWriter::new(prefs.clone()),
        custom_themes,
        preview: None,
    });
    apply(window, cx);
    window
        .observe_window_appearance(|window, cx| {
            let pref = cx
                .try_global::<ActiveTheme>()
                .map(|active| active.pref)
                .unwrap_or_default();
            if pref == ThemePref::System {
                apply(window, cx);
            }
        })
        .detach();
    prefs
}

/// Sets the language of Manta's own text and of the texts built into gpui-component.
fn apply_language(choice: Option<Language>) {
    crate::i18n::set_language(choice);
    gpui_kit::component::set_locale(crate::i18n::language().tag());
}

/// The fonts for characters that Geist lacks, for the current language. Linux only: there the
/// automatic choice takes a serif font for semibold Chinese, Japanese and Korean text, because
/// Noto Sans CJK has no semibold weight. Fonts that are not installed are skipped.
pub fn cjk_font_fallbacks() -> Option<FontFallbacks> {
    let family = match crate::i18n::language() {
        _ if ChromeOs::current() != ChromeOs::Linux => return None,
        Language::ChineseSimplified => "Noto Sans CJK SC",
        Language::ChineseTraditional => "Noto Sans CJK TC",
        Language::Japanese => "Noto Sans CJK JP",
        Language::Korean => "Noto Sans CJK KR",
        _ => return None,
    };
    Some(FontFallbacks::from_fonts(vec![family.into()]))
}

/// Switches the app language (`None` follows the system), repaints every window and persists
/// the choice.
pub fn set_language_pref(choice: Option<Language>, cx: &mut App) {
    save_ui_prefs(cx, move |prefs| prefs.language = choice);
    apply_language(choice);
    cx.refresh_windows();
}

/// Switches the theme mode (`System` / `Light` / `Dark`), repaints every window and
/// persists the choice.
pub fn set_theme_pref(pref: ThemePref, window: &mut Window, cx: &mut App) {
    let previous = current_ui_prefs(cx).theme;
    if previous == pref
        && cx.try_global::<ActiveTheme>().is_some_and(|a| a.pref == pref)
        && !has_preview(cx)
    {
        return;
    }
    clear_preview_slot(cx);
    if previous != pref {
        save_ui_prefs(cx, |prefs| prefs.theme = pref);
    }
    apply(window, cx);
}

fn persist_theme_selection_prefs(id: &str, kind: ThemeKind, cx: &mut App) -> bool {
    let before = current_ui_prefs(cx);
    let mut after = before.clone();
    update_prefs_for_theme_selection(&mut after, id, kind);
    if after == before {
        return false;
    }
    let id_owned = id.to_string();
    save_ui_prefs(cx, move |prefs| {
        update_prefs_for_theme_selection(prefs, &id_owned, kind);
    });
    true
}

/// Selects a theme by `id` and `kind` per spec §6.5:
/// - Under `System`: updates `dark_theme_id` for Dark themes or `light_theme_id` for Light themes.
/// - Under explicit `Dark` / `Light`: activates the chosen theme immediately (switching mode if needed).
pub fn set_theme_selection(id: &str, kind: ThemeKind, window: &mut Window, cx: &mut App) {
    let changed = persist_theme_selection_prefs(id, kind, cx);
    let had_preview = clear_preview_slot(cx);
    if !changed && !had_preview {
        return;
    }
    apply(window, cx);
}

/// Sets and persists the global UI zoom scale (`90%..=130%`).
pub fn set_ui_scale(scale: UiScale, window: &mut Window, cx: &mut App) {
    if current_ui_prefs(cx).ui_scale == scale
        && cx
            .try_global::<ActiveTheme>()
            .is_some_and(|a| a.ui_scale == scale)
    {
        return;
    }
    save_ui_prefs(cx, |prefs| prefs.ui_scale = scale);
    apply(window, cx);
}

/// Sets and persists the monospace font size (clamped to `12.0..=18.0`, `0.5px` step).
pub fn set_mono_font_size(size: f32, window: &mut Window, cx: &mut App) {
    let clamped = clamp_mono_font_size(size);
    if (current_ui_prefs(cx).mono_font_size - clamped).abs() < f32::EPSILON
        && cx
            .try_global::<ActiveTheme>()
            .is_some_and(|a| (a.mono_font_size - clamped).abs() < f32::EPSILON)
    {
        return;
    }
    save_ui_prefs(cx, |prefs| prefs.mono_font_size = clamped);
    apply(window, cx);
}

/// Applies an unsaved live-editor theme preview to the window without persisting it.
pub fn apply_preview_theme(def: ThemeDefinition, window: &mut Window, cx: &mut App) {
    if let Some(settings) = try_theme_settings_mut(cx) {
        settings.preview = Some(def);
    }
    apply(window, cx);
}

/// Clears any active live-editor preview and restores the persisted theme.
pub fn clear_preview_theme(window: &mut Window, cx: &mut App) {
    if !clear_preview_slot(cx) {
        return;
    }
    apply(window, cx);
}

/// Saves `def` to `<themes_dir>/<id>.json`, updates the in-memory theme catalog, clears any
/// active preview, and activates the saved theme.
pub fn save_custom_theme_and_activate(
    mut def: ThemeDefinition,
    window: &mut Window,
    cx: &mut App,
) -> Result<ThemeDefinition, String> {
    let dir = themes_dir(cx).ok_or_else(|| tr("Custom themes directory is unavailable").to_string())?;
    def.built_in = false;
    let collides_built_in = built_in_themes()
        .iter()
        .any(|t| t.id.eq_ignore_ascii_case(&def.id));
    if def.id.trim().is_empty() || collides_built_in {
        let existing_ids: Vec<String> = cx
            .try_global::<ThemeSettings>()
            .map(|s| s.custom_themes.iter().map(|t| t.id.clone()).collect())
            .unwrap_or_default();
        def.id = slugify_theme_id(&def.name, &existing_ids);
    }

    save_custom_theme(&dir, &def)
        .map_err(|err| trf!("Failed to save theme '{name}': {err}", name = def.name, err = err))?;

    adopt_custom_theme(def.clone(), window, cx);
    Ok(def)
}

/// Makes an already-written custom theme the active one: updates the loaded list, selects it
/// for its slot and applies it. No disk I/O apart from the prefs write.
pub fn adopt_custom_theme(def: ThemeDefinition, window: &mut Window, cx: &mut App) {
    if let Some(settings) = try_theme_settings_mut(cx) {
        if let Some(slot) = settings.custom_themes.iter_mut().find(|t| t.id == def.id) {
            *slot = def.clone();
        } else {
            settings.custom_themes.push(def.clone());
        }
        sort_custom_themes(&mut settings.custom_themes);
        settings.preview = None;
    }

    persist_theme_selection_prefs(&def.id, def.kind, cx);

    apply(window, cx);
}

/// Deletes a custom theme by `id` from disk and memory, falling back to `"manta-dark"` or
/// `"manta-light"` if it was selected in `UiPrefs`.
pub fn delete_custom_theme_and_fallback(
    id: &str,
    window: &mut Window,
    cx: &mut App,
) -> Result<(), String> {
    if built_in_themes()
        .iter()
        .any(|t| t.id.eq_ignore_ascii_case(id))
    {
        return Err(trf!("Cannot delete built-in theme '{id}'", id = id));
    }
    let dir = themes_dir(cx).ok_or_else(|| tr("Custom themes directory is unavailable").to_string())?;
    delete_custom_theme(&dir, id)
        .map_err(|err| trf!("Failed to delete theme '{id}': {err}", id = id, err = err))?;
    forget_custom_theme(id, window, cx);
    Ok(())
}

/// The in-memory half of a delete: drops custom theme `id` from the loaded list and resets any
/// slot that selected it to `"manta-dark"` / `"manta-light"`. The caller deletes the file.
pub fn forget_custom_theme(id: &str, window: &mut Window, cx: &mut App) {
    if let Some(settings) = try_theme_settings_mut(cx) {
        settings.custom_themes.retain(|t| t.id != id);
        if settings.preview.as_ref().is_some_and(|p| p.id == id) {
            settings.preview = None;
        }
    }

    let prefs_now = current_ui_prefs(cx);
    let reset_dark = prefs_now.dark_theme_id == id;
    let reset_light = prefs_now.light_theme_id == id;
    if reset_dark || reset_light {
        save_ui_prefs(cx, |prefs| {
            if reset_dark {
                prefs.dark_theme_id = DEFAULT_DARK_THEME_ID.to_string();
            }
            if reset_light {
                prefs.light_theme_id = DEFAULT_LIGHT_THEME_ID.to_string();
            }
        });
    }

    apply(window, cx);
}

/// The persisted prefs including unwritten changes; the defaults before the theme is initialized.
pub fn current_ui_prefs(cx: &App) -> UiPrefs {
    cx.try_global::<ThemeSettings>()
        .map(|s| s.writer.current())
        .unwrap_or_default()
}

/// Applies `change` to the persisted prefs and writes them on a background thread. A failed
/// write is ignored; nothing is saved when there is no config directory.
pub fn save_ui_prefs(cx: &App, change: impl FnOnce(&mut UiPrefs)) {
    let Some(settings) = cx.try_global::<ThemeSettings>() else {
        return;
    };
    settings.writer.update(change);
    let Some(path) = settings.prefs_path.clone() else {
        return;
    };
    let writer = settings.writer.clone();
    cx.background_executor()
        .spawn(async move { writer.flush(&path) })
        .detach();
}

fn apply(window: &mut Window, cx: &mut App) {
    let prefs = current_ui_prefs(cx);
    let os_dark = is_dark(window.appearance());
    let (embedded_fonts, def) = cx
        .try_global::<ThemeSettings>()
        .map(|s| {
            let resolved = s
                .preview
                .clone()
                .unwrap_or_else(|| resolve_theme_for_prefs(&prefs, os_dark, &s.custom_themes));
            (s.embedded_fonts, resolved)
        })
        .unwrap_or_else(|| (false, resolve_theme_for_prefs(&prefs, os_dark, &[])));

    let pal = derive_palette(&def);
    let term_pal = derive_terminal_palette(&def, &pal);
    let hl = build_highlight_theme(&def, &pal);
    let ui_scale = prefs.ui_scale;
    let mono_size = clamp_mono_font_size(prefs.mono_font_size);

    let mode = match def.kind {
        ThemeKind::Dark => ThemeMode::Dark,
        ThemeKind::Light => ThemeMode::Light,
    };

    cx.set_global(ActiveTheme {
        pref: prefs.theme,
        def,
        palette: pal,
        terminal_palette: term_pal,
        ui_scale,
        mono_font_size: mono_size,
    });

    // Load the library's base theme for the mode (syntax status defaults, chart
    // colours), then lay our tokens, typography scale, and HighlightTheme over it
    // in a second edit, as `Theme::update` requires after a mode switch.
    Theme::change(mode, Some(window), cx);
    let overrides = component_colors(&pal);
    Theme::update(cx, |theme| {
        apply_component_colors(&overrides, &mut theme.colors);
        if embedded_fonts {
            theme.font_family = "Geist".into();
            theme.mono_font_family = "JetBrains Mono".into();
        }
        theme.font_size = px(BASE_REM_PX * ui_scale.factor());
        theme.mono_font_size = px(mono_size);
        theme.highlight_theme = Arc::new(hl);
        theme.radius = px(RADIUS_MD);
        theme.radius_lg = px(RADIUS_LG);
        // Rounds the client-side window frame (`window_border`); only Linux draws one.
        if ChromeOs::current() == ChromeOs::Linux {
            theme.window_radius = px(WINDOW_RADIUS);
        }
    });
    cx.refresh_windows();
}

/// The `gpui-component` colours derived from a palette, as `0xRRGGBB`.
/// Translucent fields (selection, overlay, drop target) are derived from these
/// in [`apply_component_colors`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ThemeColorOverrides {
    pub background: u32,
    pub foreground: u32,
    pub border: u32,
    /// Hover fill of menu and list items (the library's "accent").
    pub accent: u32,
    pub accent_foreground: u32,
    pub primary: u32,
    pub primary_hover: u32,
    pub primary_active: u32,
    pub primary_foreground: u32,
    pub secondary: u32,
    pub secondary_hover: u32,
    pub secondary_active: u32,
    pub secondary_foreground: u32,
    pub muted: u32,
    pub muted_foreground: u32,
    pub popover: u32,
    pub popover_foreground: u32,
    pub input: u32,
    pub ring: u32,
    pub caret: u32,
    pub link: u32,
    pub sidebar: u32,
    pub list: u32,
    pub list_hover: u32,
    pub list_active: u32,
    pub list_even: u32,
    pub list_head: u32,
    pub table: u32,
    pub table_head: u32,
    pub table_hover: u32,
    pub table_active: u32,
    pub table_even: u32,
    pub table_row_border: u32,
    pub tab_bar: u32,
    pub tab: u32,
    pub tab_active: u32,
    pub tab_foreground: u32,
    pub tab_active_foreground: u32,
    pub title_bar: u32,
    pub scrollbar_thumb: u32,
    pub scrollbar_thumb_hover: u32,
    pub switch: u32,
    pub switch_thumb: u32,
    pub danger: u32,
    pub danger_hover: u32,
    pub danger_active: u32,
    pub danger_foreground: u32,
    pub warning: u32,
    pub warning_hover: u32,
    pub warning_active: u32,
    pub warning_foreground: u32,
    pub success: u32,
    pub success_hover: u32,
    pub success_active: u32,
    pub success_foreground: u32,
}

/// Mixes `c` toward `target` by `amount` (0..=1).
fn mix(c: u32, target: u32, amount: f32) -> u32 {
    let ch = |shift: u32| {
        let (a, b) = (
            ((c >> shift) & 0xff) as f32,
            ((target >> shift) & 0xff) as f32,
        );
        ((a + (b - a) * amount).round() as u32) << shift
    };
    ch(16) | ch(8) | ch(0)
}

/// White or the light theme's text colour, whichever reads better on `bg`.
fn label_on(bg: u32) -> u32 {
    let (white, ink) = (0xffffff, LIGHT.text);
    if contrast(white, bg) >= contrast(ink, bg) {
        white
    } else {
        ink
    }
}

/// Hover and pressed fills for a filled button: one and two steps away from its
/// label colour (darker under white text, lighter under dark text), so the
/// label only gains contrast.
fn shades(fill: u32) -> (u32, u32) {
    let away = if label_on(fill) == 0xffffff {
        0x000000
    } else {
        0xffffff
    };
    (mix(fill, away, 0.08), mix(fill, away, 0.16))
}

pub fn component_colors(p: &Palette) -> ThemeColorOverrides {
    let (primary_hover, primary_active) = shades(p.accent_fill);
    let (danger_hover, danger_active) = shades(p.danger);
    let (warning_hover, warning_active) = shades(p.warning);
    let (success_hover, success_active) = shades(p.success);
    ThemeColorOverrides {
        background: p.bg,
        foreground: p.text,
        border: p.border,
        accent: p.hover,
        accent_foreground: p.text,
        primary: p.accent_fill,
        primary_hover,
        primary_active,
        primary_foreground: p.on_accent,
        secondary: p.hover,
        secondary_hover: p.selected,
        secondary_active: p.selected,
        secondary_foreground: p.text,
        muted: p.hover,
        muted_foreground: p.muted,
        popover: p.popover,
        popover_foreground: p.text,
        input: p.border,
        ring: p.accent,
        caret: p.accent,
        link: p.accent,
        sidebar: p.sidebar,
        list: p.panel,
        list_hover: p.hover,
        list_active: p.selected,
        list_even: p.zebra,
        list_head: p.thead,
        table: p.panel,
        table_head: p.thead,
        table_hover: p.hover,
        table_active: p.selected,
        table_even: p.zebra,
        table_row_border: p.grid_line,
        tab_bar: p.tabbar,
        tab: p.tabbar,
        tab_active: p.panel,
        tab_foreground: p.muted,
        tab_active_foreground: p.text,
        title_bar: p.bg,
        scrollbar_thumb: p.popover_border,
        scrollbar_thumb_hover: p.muted,
        switch: p.selected,
        switch_thumb: 0xffffff,
        danger: p.danger,
        danger_hover,
        danger_active,
        danger_foreground: label_on(p.danger),
        warning: p.warning,
        warning_hover,
        warning_active,
        warning_foreground: label_on(p.warning),
        success: p.success,
        success_hover,
        success_active,
        success_foreground: label_on(p.success),
    }
}

/// Writes the overrides (and the fields the library derives from them) into `c`.
pub fn apply_component_colors(o: &ThemeColorOverrides, c: &mut ThemeColor) {
    let h = |v: u32| -> Hsla { rgb(v).into() };
    let ha = |v: u32, a: f32| -> Hsla { with_alpha(v, a).into() };

    c.background = h(o.background);
    c.foreground = h(o.foreground);
    c.border = h(o.border);
    c.accent = h(o.accent);
    c.accent_foreground = h(o.accent_foreground);
    c.primary = h(o.primary);
    c.primary_hover = h(o.primary_hover);
    c.primary_active = h(o.primary_active);
    c.primary_foreground = h(o.primary_foreground);
    c.secondary = h(o.secondary);
    c.secondary_hover = h(o.secondary_hover);
    c.secondary_active = h(o.secondary_active);
    c.secondary_foreground = h(o.secondary_foreground);
    c.muted = h(o.muted);
    c.muted_foreground = h(o.muted_foreground);
    c.popover = h(o.popover);
    c.popover_foreground = h(o.popover_foreground);
    c.input = h(o.input);
    c.ring = h(o.ring);
    c.caret = h(o.caret);
    c.link = h(o.link);
    c.link_hover = h(o.link);
    c.link_active = h(o.link);
    c.selection = ha(o.ring, 0.30);

    // Default button = secondary look; each variant's button_* follows its base.
    c.button = h(o.secondary);
    c.button_hover = h(o.secondary_hover);
    c.button_active = h(o.secondary_active);
    c.button_foreground = h(o.secondary_foreground);
    c.button_primary = h(o.primary);
    c.button_primary_hover = h(o.primary_hover);
    c.button_primary_active = h(o.primary_active);
    c.button_primary_foreground = h(o.primary_foreground);
    c.button_secondary = h(o.secondary);
    c.button_secondary_hover = h(o.secondary_hover);
    c.button_secondary_active = h(o.secondary_active);
    c.button_secondary_foreground = h(o.secondary_foreground);
    c.button_danger = h(o.danger);
    c.button_danger_hover = h(o.danger_hover);
    c.button_danger_active = h(o.danger_active);
    c.button_danger_foreground = h(o.danger_foreground);
    c.button_warning = h(o.warning);
    c.button_warning_hover = h(o.warning_hover);
    c.button_warning_active = h(o.warning_active);
    c.button_warning_foreground = h(o.warning_foreground);
    c.button_success = h(o.success);
    c.button_success_hover = h(o.success_hover);
    c.button_success_active = h(o.success_active);
    c.button_success_foreground = h(o.success_foreground);

    c.danger = h(o.danger);
    c.danger_hover = h(o.danger_hover);
    c.danger_active = h(o.danger_active);
    c.danger_foreground = h(o.danger_foreground);
    c.warning = h(o.warning);
    c.warning_hover = h(o.warning_hover);
    c.warning_active = h(o.warning_active);
    c.warning_foreground = h(o.warning_foreground);
    c.success = h(o.success);
    c.success_hover = h(o.success_hover);
    c.success_active = h(o.success_active);
    c.success_foreground = h(o.success_foreground);

    c.sidebar = h(o.sidebar);
    c.sidebar_foreground = h(o.foreground);
    c.sidebar_border = h(o.border);
    c.sidebar_accent = h(o.list_hover);
    c.sidebar_accent_foreground = h(o.foreground);
    c.sidebar_primary = h(o.primary);
    c.sidebar_primary_foreground = h(o.primary_foreground);

    c.list = h(o.list);
    c.list_hover = h(o.list_hover);
    c.list_active = h(o.list_active);
    c.list_active_border = h(o.ring);
    c.list_even = h(o.list_even);
    c.list_head = h(o.list_head);
    c.list_highlight_foreground = h(o.link);

    c.table = h(o.table);
    c.table_head = h(o.table_head);
    c.table_head_foreground = h(o.muted_foreground);
    c.table_hover = h(o.table_hover);
    c.table_active = h(o.table_active);
    c.table_active_border = h(o.ring);
    c.table_even = h(o.table_even);
    c.table_foot = h(o.table_head);
    c.table_foot_foreground = h(o.muted_foreground);
    c.table_row_border = h(o.table_row_border);

    c.tab_bar = h(o.tab_bar);
    c.tab_bar_segmented = h(o.tab_bar);
    c.tab = h(o.tab);
    c.tab_active = h(o.tab_active);
    c.tab_foreground = h(o.tab_foreground);
    c.tab_active_foreground = h(o.tab_active_foreground);

    c.title_bar = h(o.title_bar);
    c.title_bar_border = h(o.border);
    c.status_bar = h(o.title_bar);
    c.status_bar_border = h(o.border);
    c.window_border = h(o.border);

    c.scrollbar = ha(o.background, 0.0);
    c.scrollbar_thumb = h(o.scrollbar_thumb);
    c.scrollbar_thumb_hover = h(o.scrollbar_thumb_hover);
    c.switch = h(o.switch);
    c.switch_thumb = h(o.switch_thumb);
    c.slider_bar = h(o.primary);
    c.slider_thumb = h(o.switch_thumb);
    c.progress_bar = h(o.primary);
    c.skeleton = h(o.muted);

    c.accordion = h(o.list);
    c.group_box = h(o.list);
    c.group_box_foreground = h(o.foreground);
    c.description_list_label = h(o.list_head);
    c.description_list_label_foreground = h(o.muted_foreground);
    c.drag_border = h(o.ring);
    c.drop_target = ha(o.ring, 0.15);
    c.overlay = ha(0x000000, 0.45);
    c.chart_grid = h(o.table_row_border);
}

#[cfg(test)]
mod tests {
    use gpui_kit::{FontStyle, HighlightStyle, Hsla, rgb};

    use super::*;
    use crate::ui::prefs::{ThemePref, UiPrefs};
    use crate::ui::theme_catalog::{
        CoreThemeColors, DEFAULT_DARK_THEME_ID, DEFAULT_LIGHT_THEME_ID, ThemeDefinition,
        ThemeKind, ThemeOverrides, derive_palette, find_built_in,
    };

    fn sample_custom_theme(id: &str, kind: ThemeKind) -> ThemeDefinition {
        let mut def = find_built_in(match kind {
            ThemeKind::Dark => DEFAULT_DARK_THEME_ID,
            ThemeKind::Light => DEFAULT_LIGHT_THEME_ID,
        })
        .expect("default theme exists");
        def.id = id.to_string();
        def.name = format!("Custom {id}");
        def.built_in = false;
        def
    }

    #[test]
    fn resolve_theme_respects_system_pair_and_falls_back_on_deleted_id() {
        let custom_dark = sample_custom_theme("custom-obsidian", ThemeKind::Dark);
        let custom_light = sample_custom_theme("custom-cream", ThemeKind::Light);
        let custom = [custom_dark.clone(), custom_light.clone()];

        let mut prefs = UiPrefs {
            theme: ThemePref::System,
            dark_theme_id: "dracula".to_string(),
            light_theme_id: "catppuccin-latte".to_string(),
            ..UiPrefs::default()
        };

        assert_eq!(resolve_theme_for_prefs(&prefs, true, &custom).id, "dracula");
        assert_eq!(
            resolve_theme_for_prefs(&prefs, false, &custom).id,
            "catppuccin-latte"
        );

        // Custom themes are resolved when referenced by id.
        prefs.dark_theme_id = "custom-obsidian".to_string();
        prefs.light_theme_id = "custom-cream".to_string();
        assert_eq!(
            resolve_theme_for_prefs(&prefs, true, &custom).id,
            "custom-obsidian"
        );
        assert_eq!(
            resolve_theme_for_prefs(&prefs, false, &custom).id,
            "custom-cream"
        );

        // Explicit modes ignore os_dark.
        prefs.theme = ThemePref::Dark;
        assert_eq!(
            resolve_theme_for_prefs(&prefs, false, &custom).id,
            "custom-obsidian"
        );
        prefs.theme = ThemePref::Light;
        assert_eq!(
            resolve_theme_for_prefs(&prefs, true, &custom).id,
            "custom-cream"
        );

        // Deleted or unknown IDs fall back silently to manta-dark / manta-light.
        prefs.theme = ThemePref::System;
        prefs.dark_theme_id = "deleted-dark".to_string();
        prefs.light_theme_id = "deleted-light".to_string();
        assert_eq!(
            resolve_theme_for_prefs(&prefs, true, &custom).id,
            DEFAULT_DARK_THEME_ID
        );
        assert_eq!(
            resolve_theme_for_prefs(&prefs, false, &custom).id,
            DEFAULT_LIGHT_THEME_ID
        );
    }

    #[test]
    fn build_highlight_theme_maps_editor_and_sql_syntax_colors() {
        let def = ThemeDefinition {
            id: "test-syntax".to_string(),
            name: "Test Syntax".to_string(),
            kind: ThemeKind::Dark,
            built_in: false,
            core: CoreThemeColors {
                bg: 0x101214,
                sidebar: 0x15171a,
                panel: 0x202124,
                border: 0x303236,
                text: 0xe1e2e3,
                muted: 0x778899,
                accent: 0x4488ff,
                success: 0x33aa55,
                warning: 0xddaa22,
                danger: 0xee4455,
                sql_keyword: 0xabcdef,
                sql_string: 0x123456,
            },
            overrides: ThemeOverrides {
                sql_comment: Some(0x112233),
                ..ThemeOverrides::default()
            },
        };
        let p = derive_palette(&def);
        let hl = build_highlight_theme(&def, &p);

        assert_eq!(
            hl.style.editor_background,
            Some(Hsla::from(rgb(p.panel))),
            "editor_background should match p.panel"
        );
        assert_eq!(
            hl.style.editor_foreground,
            Some(Hsla::from(rgb(p.text))),
            "editor_foreground should match p.text"
        );
        assert_eq!(
            hl.style.editor_gutter_background,
            Some(Hsla::from(rgb(p.panel)))
        );
        assert_eq!(hl.style.editor_active_line, Some(Hsla::from(rgb(p.hover))));
        assert_eq!(hl.style.editor_line_number, Some(Hsla::from(rgb(p.muted))));
        assert_eq!(
            hl.style.editor_active_line_number,
            Some(Hsla::from(rgb(p.text)))
        );

        let kw = HighlightStyle::from(hl.style.syntax.keyword.expect("keyword style set"));
        assert_eq!(kw.color, Some(Hsla::from(rgb(def.core.sql_keyword))));
        let op = HighlightStyle::from(hl.style.syntax.operator.expect("operator fallback set"));
        assert_eq!(op.color, Some(Hsla::from(rgb(def.core.sql_keyword))));

        let st = HighlightStyle::from(hl.style.syntax.string.expect("string style set"));
        assert_eq!(st.color, Some(Hsla::from(rgb(def.core.sql_string))));

        let num = HighlightStyle::from(hl.style.syntax.number.expect("number fallback set"));
        assert_eq!(num.color, Some(Hsla::from(rgb(def.core.warning))));

        let func = HighlightStyle::from(hl.style.syntax.function.expect("function fallback set"));
        assert_eq!(func.color, Some(Hsla::from(rgb(def.core.accent))));

        let ty = HighlightStyle::from(hl.style.syntax.type_.expect("type fallback set"));
        assert_eq!(
            ty.color,
            Some(Hsla::from(rgb(mix_rgb(
                def.core.sql_keyword,
                def.core.success,
                0.5
            ))))
        );

        let var = HighlightStyle::from(hl.style.syntax.variable.expect("variable style set"));
        assert_eq!(var.color, Some(Hsla::from(rgb(def.core.text))));

        let punct = HighlightStyle::from(hl.style.syntax.punctuation.expect("punctuation set"));
        assert_eq!(punct.color, Some(Hsla::from(rgb(def.core.muted))));

        let comment = HighlightStyle::from(hl.style.syntax.comment.expect("comment style set"));
        assert_eq!(comment.color, Some(Hsla::from(rgb(0x112233))));
        assert_eq!(comment.font_style, Some(FontStyle::Italic));

        // Overrides take precedence; without overrides.sql_comment, comment falls back to core.muted (italic).
        let mut fallback_def = def;
        fallback_def.overrides.sql_comment = None;
        fallback_def.overrides.sql_operator = Some(0x654321);
        fallback_def.overrides.sql_type = Some(0x224466);
        let fallback_hl = build_highlight_theme(&fallback_def, &p);
        let fallback_comment =
            HighlightStyle::from(fallback_hl.style.syntax.comment.expect("comment fallback set"));
        assert_eq!(
            fallback_comment.color,
            Some(Hsla::from(rgb(fallback_def.core.muted)))
        );
        assert_eq!(fallback_comment.font_style, Some(FontStyle::Italic));
        let override_op =
            HighlightStyle::from(fallback_hl.style.syntax.operator.expect("operator override"));
        assert_eq!(override_op.color, Some(Hsla::from(rgb(0x654321))));
        let override_ty =
            HighlightStyle::from(fallback_hl.style.syntax.type_.expect("type override"));
        assert_eq!(override_ty.color, Some(Hsla::from(rgb(0x224466))));
    }

    #[test]
    fn theme_selection_updates_system_pair_or_switches_explicit_mode() {
        let mut prefs = UiPrefs::default();
        assert_eq!(prefs.theme, ThemePref::System);

        update_prefs_for_theme_selection(&mut prefs, "dracula", ThemeKind::Dark);
        assert_eq!(prefs.theme, ThemePref::System);
        assert_eq!(prefs.dark_theme_id, "dracula");
        assert_eq!(prefs.light_theme_id, DEFAULT_LIGHT_THEME_ID);

        update_prefs_for_theme_selection(&mut prefs, "catppuccin-latte", ThemeKind::Light);
        assert_eq!(prefs.theme, ThemePref::System);
        assert_eq!(prefs.dark_theme_id, "dracula");
        assert_eq!(prefs.light_theme_id, "catppuccin-latte");

        prefs.theme = ThemePref::Dark;
        update_prefs_for_theme_selection(&mut prefs, "github-light", ThemeKind::Light);
        assert_eq!(prefs.theme, ThemePref::Light);
        assert_eq!(prefs.light_theme_id, "github-light");

        update_prefs_for_theme_selection(&mut prefs, "tokyo-night", ThemeKind::Dark);
        assert_eq!(prefs.theme, ThemePref::Dark);
        assert_eq!(prefs.dark_theme_id, "tokyo-night");
    }

    #[test]
    fn resolve_theme_falls_back_when_slot_references_opposite_kind() {
        let custom_dark = sample_custom_theme("custom-obsidian", ThemeKind::Dark);
        let custom_light = sample_custom_theme("custom-cream", ThemeKind::Light);
        let custom = [custom_dark, custom_light];

        // Light built-in/custom IDs in `dark_theme_id` and Dark IDs in `light_theme_id`
        // must be rejected by kind and fall back to manta-dark / manta-light.
        let prefs = UiPrefs {
            theme: ThemePref::System,
            dark_theme_id: "catppuccin-latte".to_string(),
            light_theme_id: "dracula".to_string(),
            ..UiPrefs::default()
        };
        assert_eq!(
            resolve_theme_for_prefs(&prefs, true, &custom).id,
            DEFAULT_DARK_THEME_ID
        );
        assert_eq!(
            resolve_theme_for_prefs(&prefs, false, &custom).id,
            DEFAULT_LIGHT_THEME_ID
        );

        let custom_cross_prefs = UiPrefs {
            theme: ThemePref::Dark,
            dark_theme_id: "custom-cream".to_string(),
            light_theme_id: "custom-obsidian".to_string(),
            ..UiPrefs::default()
        };
        assert_eq!(
            resolve_theme_for_prefs(&custom_cross_prefs, true, &custom).id,
            DEFAULT_DARK_THEME_ID
        );

        let light_mode_cross_prefs = UiPrefs {
            theme: ThemePref::Light,
            ..custom_cross_prefs
        };
        assert_eq!(
            resolve_theme_for_prefs(&light_mode_cross_prefs, false, &custom).id,
            DEFAULT_LIGHT_THEME_ID
        );
    }

    #[test]
    fn theme_selection_resets_opposite_slot_on_kind_flip() {
        // Flipping an existing custom theme from Dark to Light under System mode clears
        // the stale dark_theme_id back to manta-dark.
        let mut prefs = UiPrefs {
            theme: ThemePref::System,
            dark_theme_id: "my-theme".to_string(),
            light_theme_id: "catppuccin-latte".to_string(),
            ..UiPrefs::default()
        };
        update_prefs_for_theme_selection(&mut prefs, "my-theme", ThemeKind::Light);
        assert_eq!(prefs.theme, ThemePref::System);
        assert_eq!(prefs.light_theme_id, "my-theme");
        assert_eq!(prefs.dark_theme_id, DEFAULT_DARK_THEME_ID);

        // Mirror: flipping from Light to Dark resets light_theme_id to manta-light
        // and switches explicit Light mode to Dark.
        let mut prefs_light = UiPrefs {
            theme: ThemePref::Light,
            dark_theme_id: "dracula".to_string(),
            light_theme_id: "my-theme".to_string(),
            ..UiPrefs::default()
        };
        update_prefs_for_theme_selection(&mut prefs_light, "my-theme", ThemeKind::Dark);
        assert_eq!(prefs_light.theme, ThemePref::Dark);
        assert_eq!(prefs_light.dark_theme_id, "my-theme");
        assert_eq!(prefs_light.light_theme_id, DEFAULT_LIGHT_THEME_ID);
    }
}
