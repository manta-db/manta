//! Active theme: resolves the palette from the Light/Dark/System preference,
//! derives the `gpui-component` theme from it and follows OS appearance changes.

use std::path::PathBuf;

use gpui_kit::component::{Theme, ThemeColor, ThemeMode};
use gpui_kit::{App, Global, Hsla, Rgba, SharedString, Window, WindowAppearance, px, rgb};

use super::prefs::{PrefsWriter, ThemePref, UiPrefs};
use super::tokens::{DARK, LIGHT, Palette, contrast};
use super::window_chrome::{ChromeOs, WINDOW_RADIUS};

/// Palette for `pref`; `System` follows the OS appearance.
pub fn resolve_palette(pref: ThemePref, os_dark: bool) -> &'static Palette {
    match pref {
        ThemePref::Dark => &DARK,
        ThemePref::Light => &LIGHT,
        ThemePref::System if os_dark => &DARK,
        ThemePref::System => &LIGHT,
    }
}

fn is_dark(appearance: WindowAppearance) -> bool {
    matches!(
        appearance,
        WindowAppearance::Dark | WindowAppearance::VibrantDark
    )
}

/// The theme preference and the palette it currently resolves to.
pub struct ActiveTheme {
    pub pref: ThemePref,
    pub palette: &'static Palette,
}

impl Global for ActiveTheme {}

/// Startup facts the runtime needs again on every switch.
struct ThemeSettings {
    prefs_path: Option<PathBuf>,
    /// Inter and JetBrains Mono were registered; otherwise keep the system fonts
    /// (GPUI panics on a family it cannot find).
    embedded_fonts: bool,
    /// The one writer of `ui.json` (theme switch and column toggles alike).
    writer: PrefsWriter,
}

impl Global for ThemeSettings {}

/// Colours of the active palette (dark until the theme is initialized).
pub fn palette(cx: &App) -> &'static Palette {
    cx.try_global::<ActiveTheme>()
        .map_or(&DARK, |active| active.palette)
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

/// Applies the saved preference to the window and follows OS appearance changes
/// while the preference is `System`. Call once, before the first view renders.
/// Returns the prefs it loaded, so the shell need not read the file again.
pub fn init_theme(
    prefs_path: Option<PathBuf>,
    embedded_fonts: bool,
    window: &mut Window,
    cx: &mut App,
) -> UiPrefs {
    let prefs = prefs_path.as_deref().map(UiPrefs::load).unwrap_or_default();
    let pref = prefs.theme;
    cx.set_global(ThemeSettings {
        prefs_path,
        embedded_fonts,
        writer: PrefsWriter::new(prefs.clone()),
    });
    set_theme_pref(pref, window, cx);
    window
        .observe_window_appearance(|window, cx| {
            let pref = cx.global::<ActiveTheme>().pref;
            if pref == ThemePref::System {
                apply(pref, window, cx);
            }
        })
        .detach();
    prefs
}

/// Switches the theme, repaints every window and remembers the choice. The first
/// call (at startup, from the saved preference) does not write the file.
pub fn set_theme_pref(pref: ThemePref, window: &mut Window, cx: &mut App) {
    let previous = cx.try_global::<ActiveTheme>().map(|active| active.pref);
    apply(pref, window, cx);
    if previous.is_none_or(|p| p == pref) {
        return;
    }
    save_ui_prefs(cx, |prefs| prefs.theme = pref);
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

fn apply(pref: ThemePref, window: &mut Window, cx: &mut App) {
    let dark = match pref {
        ThemePref::Dark => true,
        ThemePref::Light => false,
        ThemePref::System => is_dark(window.appearance()),
    };
    let palette = resolve_palette(pref, dark);
    cx.set_global(ActiveTheme { pref, palette });
    let embedded_fonts = cx
        .try_global::<ThemeSettings>()
        .is_some_and(|s| s.embedded_fonts);

    // Load the library's base theme for the mode (syntax highlighting, chart
    // colours), then lay our tokens over it in a second edit, as `Theme::update`
    // requires after a mode switch.
    let mode = if dark {
        ThemeMode::Dark
    } else {
        ThemeMode::Light
    };
    Theme::change(mode, Some(window), cx);
    let overrides = component_colors(palette);
    Theme::update(cx, |theme| {
        apply_component_colors(&overrides, &mut theme.colors);
        if embedded_fonts {
            theme.font_family = "Inter".into();
            theme.mono_font_family = "JetBrains Mono".into();
        }
        theme.radius = px(7.);
        theme.radius_lg = px(10.);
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
