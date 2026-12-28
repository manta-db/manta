//! Built-in theme catalog (14 presets), deterministic palette/terminal derivation,
//! WCAG AA contrast guard, and selective core-edit override invalidation.
//!
//! Kept GPUI-free so all preset contrast checks and derivations are directly unit-tested.

use crate::i18n::tr;
use manta_terminal::colors::{TERMINAL_DARK, TERMINAL_LIGHT, TerminalPalette};
use serde::{Deserialize, Serialize};

use crate::ui::tokens::{DARK, LIGHT, Palette, blend_rgb, contrast, luminance};

pub const DEFAULT_DARK_THEME_ID: &str = "manta-dark";
pub const DEFAULT_LIGHT_THEME_ID: &str = "manta-light";

const BINARY_SEARCH_STEPS: usize = 24;
const AA_MIN_CONTRAST: f32 = 4.5;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemeKind {
    Dark,
    Light,
}

/// The 12 core tokens edited in the Live Theme Editor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CoreThemeColors {
    // Surfaces (4)
    pub bg: u32,
    pub sidebar: u32,
    pub panel: u32,
    pub border: u32,
    // Text & Accent (3)
    pub text: u32,
    pub muted: u32,
    pub accent: u32,
    // Semantics & SQL Syntax (5)
    pub success: u32,
    pub warning: u32,
    pub danger: u32,
    pub sql_keyword: u32,
    pub sql_string: u32,
}

/// Selector for each of the 12 editable [`CoreThemeColors`] slots.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CoreColorField {
    Bg,
    Sidebar,
    Panel,
    Border,
    Text,
    Muted,
    Accent,
    Success,
    Warning,
    Danger,
    SqlKeyword,
    SqlString,
}

impl CoreColorField {
    pub const ALL: [Self; 12] = [
        Self::Bg,
        Self::Sidebar,
        Self::Panel,
        Self::Border,
        Self::Text,
        Self::Muted,
        Self::Accent,
        Self::Success,
        Self::Warning,
        Self::Danger,
        Self::SqlKeyword,
        Self::SqlString,
    ];

    pub fn label(&self) -> &'static str {
        match self {
            Self::Bg => tr("Background"),
            Self::Sidebar => tr("Secondary Surface"),
            Self::Panel => tr("Panel"),
            Self::Border => tr("Border"),
            Self::Text => tr("Text"),
            Self::Muted => tr("Muted Text"),
            Self::Accent => tr("Accent"),
            Self::Success => tr("Success"),
            Self::Warning => tr("Warning"),
            Self::Danger => tr("Danger"),
            Self::SqlKeyword => tr("SQL Keyword"),
            Self::SqlString => tr("SQL String"),
        }
    }

    pub const fn get(&self, core: &CoreThemeColors) -> u32 {
        match self {
            Self::Bg => core.bg,
            Self::Sidebar => core.sidebar,
            Self::Panel => core.panel,
            Self::Border => core.border,
            Self::Text => core.text,
            Self::Muted => core.muted,
            Self::Accent => core.accent,
            Self::Success => core.success,
            Self::Warning => core.warning,
            Self::Danger => core.danger,
            Self::SqlKeyword => core.sql_keyword,
            Self::SqlString => core.sql_string,
        }
    }

    pub fn set(&self, core: &mut CoreThemeColors, rgb: u32) {
        let rgb = rgb & 0x00ff_ffff;
        match self {
            Self::Bg => core.bg = rgb,
            Self::Sidebar => core.sidebar = rgb,
            Self::Panel => core.panel = rgb,
            Self::Border => core.border = rgb,
            Self::Text => core.text = rgb,
            Self::Muted => core.muted = rgb,
            Self::Accent => core.accent = rgb,
            Self::Success => core.success = rgb,
            Self::Warning => core.warning = rgb,
            Self::Danger => core.danger = rgb,
            Self::SqlKeyword => core.sql_keyword = rgb,
            Self::SqlString => core.sql_string = rgb,
        }
    }
}

/// Optional finer overrides preserved for built-in presets and VS Code imports.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ThemeOverrides {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sidebar2: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tabbar: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub terminal_bg: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub grid_line: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub accent_fill: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub selected: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hover: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub zebra: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thead: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub popover: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub popover_border: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sql_comment: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sql_number: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sql_function: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sql_type: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sql_operator: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub terminal_ansi: Option<[[u8; 3]; 16]>,
}

impl ThemeOverrides {
    pub fn is_empty(&self) -> bool {
        self.sidebar2.is_none()
            && self.tabbar.is_none()
            && self.terminal_bg.is_none()
            && self.grid_line.is_none()
            && self.accent_fill.is_none()
            && self.selected.is_none()
            && self.hover.is_none()
            && self.zebra.is_none()
            && self.thead.is_none()
            && self.popover.is_none()
            && self.popover_border.is_none()
            && self.sql_comment.is_none()
            && self.sql_number.is_none()
            && self.sql_function.is_none()
            && self.sql_type.is_none()
            && self.sql_operator.is_none()
            && self.terminal_ansi.is_none()
    }
}

/// Complete theme definition (built-in preset, user-edited copy, or imported theme).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThemeDefinition {
    pub id: String,
    pub name: String,
    pub kind: ThemeKind,
    #[serde(default)]
    pub built_in: bool,
    pub core: CoreThemeColors,
    #[serde(default, skip_serializing_if = "ThemeOverrides::is_empty")]
    pub overrides: ThemeOverrides,
}

/// Mix `c` toward `target` by `amount` (`0.0..=1.0`).
pub fn mix_rgb(c: u32, target: u32, amount: f32) -> u32 {
    let amount = if amount.is_finite() {
        amount.clamp(0.0, 1.0)
    } else {
        0.0
    };
    blend_rgb(target & 0x00ff_ffff, c & 0x00ff_ffff, amount)
}

/// Nudge `fg` toward `0xffffff` (dark `bg`) or `0x000000` (light `bg`) until
/// `contrast(result, bg) >= min_ratio` using minimal RGB blend.
pub fn ensure_aa_contrast(fg: u32, bg: u32, min_ratio: f32) -> u32 {
    let fg = fg & 0x00ff_ffff;
    let bg = bg & 0x00ff_ffff;
    if !min_ratio.is_finite() || min_ratio <= 1.0 || contrast(fg, bg) >= min_ratio {
        return fg;
    }
    let target = if luminance(bg) < 0.5 {
        if contrast(0xffffff, bg) >= min_ratio || contrast(0xffffff, bg) >= contrast(0x000000, bg) {
            0xffffff
        } else {
            0x000000
        }
    } else {
        0x000000
    };
    if contrast(target, bg) < min_ratio {
        return if contrast(target, bg) > contrast(fg, bg) {
            target
        } else {
            fg
        };
    }

    let mut lo = 0.0_f32;
    let mut hi = 1.0_f32;
    let mut best = target;
    for _ in 0..BINARY_SEARCH_STEPS {
        let mid = (lo + hi) * 0.5;
        let candidate = mix_rgb(fg, target, mid);
        if contrast(candidate, bg) >= min_ratio {
            best = candidate;
            hi = mid;
        } else {
            lo = mid;
        }
    }
    best
}

fn best_on_accent(fill: u32) -> u32 {
    let white = 0xffffff;
    let ink = LIGHT.text;
    if contrast(white, fill) >= contrast(ink, fill) {
        white
    } else {
        ink
    }
}

fn derive_accent_fill(accent: u32) -> u32 {
    let accent = accent & 0x00ff_ffff;
    if contrast(best_on_accent(accent), accent) >= AA_MIN_CONTRAST {
        return accent;
    }
    let mut lo = 0.0_f32;
    let mut hi = 1.0_f32;
    let mut best = 0x000000;
    for _ in 0..BINARY_SEARCH_STEPS {
        let mid = (lo + hi) * 0.5;
        let candidate = mix_rgb(accent, 0x000000, mid);
        if contrast(best_on_accent(candidate), candidate) >= AA_MIN_CONTRAST {
            best = candidate;
            hi = mid;
        } else {
            lo = mid;
        }
    }
    best
}

fn derive_staged_text(def: &ThemeDefinition, panel: u32, selected: u32) -> u32 {
    // Preserve Manta's exact hand-tuned staged_text constants when unedited.
    if def.built_in {
        if def.id == DEFAULT_DARK_THEME_ID
            && def.core.accent == DARK.accent
            && def.core.text == DARK.text
            && panel == DARK.panel
            && selected == DARK.selected
        {
            return DARK.staged_text;
        }
        if def.id == DEFAULT_LIGHT_THEME_ID
            && def.core.accent == LIGHT.accent
            && def.core.text == LIGHT.text
            && panel == LIGHT.panel
            && selected == LIGHT.selected
        {
            return LIGHT.staged_text;
        }
    }

    let accent = def.core.accent & 0x00ff_ffff;
    let text = def.core.text & 0x00ff_ffff;
    if contrast(accent, selected) >= AA_MIN_CONTRAST && contrast(accent, panel) >= AA_MIN_CONTRAST {
        return accent;
    }
    if contrast(text, selected) >= AA_MIN_CONTRAST && contrast(text, panel) >= AA_MIN_CONTRAST {
        let mut lo = 0.0_f32;
        let mut hi = 1.0_f32;
        let mut best = text;
        for _ in 0..BINARY_SEARCH_STEPS {
            let mid = (lo + hi) * 0.5;
            let candidate = mix_rgb(accent, text, mid);
            if contrast(candidate, selected) >= AA_MIN_CONTRAST
                && contrast(candidate, panel) >= AA_MIN_CONTRAST
            {
                best = candidate;
                hi = mid;
            } else {
                lo = mid;
            }
        }
        return best;
    }

    let step1 = ensure_aa_contrast(accent, selected, AA_MIN_CONTRAST);
    ensure_aa_contrast(step1, panel, AA_MIN_CONTRAST)
}

/// Derive the full 26-field runtime [`Palette`] from `def`.
pub fn derive_palette(def: &ThemeDefinition) -> Palette {
    let c = &def.core;
    let o = &def.overrides;
    let dark = matches!(def.kind, ThemeKind::Dark);

    let bg = c.bg & 0x00ff_ffff;
    let sidebar = c.sidebar & 0x00ff_ffff;
    let panel = c.panel & 0x00ff_ffff;
    let border = c.border & 0x00ff_ffff;
    let text = c.text & 0x00ff_ffff;
    let muted = c.muted & 0x00ff_ffff;
    let accent = c.accent & 0x00ff_ffff;

    let sidebar2 = o.sidebar2.unwrap_or_else(|| mix_rgb(sidebar, bg, 0.45));
    let tabbar = o.tabbar.unwrap_or_else(|| mix_rgb(sidebar, bg, 0.30));
    let terminal_bg = o.terminal_bg.unwrap_or_else(|| mix_rgb(bg, panel, 0.25));
    let grid_line = o.grid_line.unwrap_or_else(|| mix_rgb(border, panel, 0.35));
    let hover = o
        .hover
        .unwrap_or_else(|| mix_rgb(panel, text, if dark { 0.06 } else { 0.05 }));
    let selected = o
        .selected
        .unwrap_or_else(|| mix_rgb(panel, text, if dark { 0.11 } else { 0.09 }));
    let zebra = o
        .zebra
        .unwrap_or_else(|| mix_rgb(panel, bg, if dark { 0.28 } else { 0.35 }));
    let thead = o.thead.unwrap_or_else(|| mix_rgb(panel, sidebar, 0.50));
    let popover = o.popover.unwrap_or_else(|| {
        if dark {
            mix_rgb(panel, text, 0.03)
        } else {
            panel
        }
    });
    let popover_border = o
        .popover_border
        .unwrap_or_else(|| mix_rgb(border, text, 0.12));
    let accent_fill = o.accent_fill.unwrap_or_else(|| derive_accent_fill(accent));
    let on_accent = best_on_accent(accent_fill);
    let staged_text = derive_staged_text(def, panel, selected);

    Palette {
        bg,
        sidebar,
        sidebar2,
        panel,
        tabbar,
        terminal_bg,
        border,
        grid_line,
        text,
        muted,
        accent,
        accent_fill,
        on_accent,
        selected,
        hover,
        zebra,
        thead,
        popover,
        popover_border,
        staged: accent,
        staged_bg_alpha: if dark { 0.16 } else { 0.12 },
        staged_border_alpha: if dark { 0.55 } else { 0.50 },
        staged_text,
        success: c.success & 0x00ff_ffff,
        warning: c.warning & 0x00ff_ffff,
        danger: c.danger & 0x00ff_ffff,
    }
}

fn rgb_bytes(c: u32) -> [u8; 3] {
    [
        ((c >> 16) & 0xff) as u8,
        ((c >> 8) & 0xff) as u8,
        (c & 0xff) as u8,
    ]
}

/// Derive a [`TerminalPalette`] from `def` and its already-derived `palette`.
pub fn derive_terminal_palette(def: &ThemeDefinition, palette: &Palette) -> TerminalPalette {
    let ansi = if let Some(override_ansi) = def.overrides.terminal_ansi {
        override_ansi
    } else {
        let dark_term = luminance(palette.terminal_bg) < 0.5;
        let mut ansi = if dark_term {
            TERMINAL_DARK.ansi
        } else {
            TERMINAL_LIGHT.ansi
        };
        let slots = [
            (1, 9, def.core.danger),
            (2, 10, def.core.success),
            (3, 11, def.core.warning),
            (4, 12, def.core.sql_keyword),
            (5, 13, def.core.accent),
            (6, 14, def.core.sql_string),
        ];
        for (normal, bright, color) in slots {
            let color = color & 0x00ff_ffff;
            ansi[normal] = rgb_bytes(color);
            let shifted = if dark_term {
                mix_rgb(color, 0xffffff, 0.18)
            } else {
                mix_rgb(color, 0x000000, 0.15)
            };
            ansi[bright] = rgb_bytes(shifted);
        }
        ansi
    };

    TerminalPalette {
        fg: rgb_bytes(palette.text),
        bg: rgb_bytes(palette.terminal_bg),
        cursor: rgb_bytes(palette.accent),
        ansi,
    }
}

/// Update one core color field and clear only the UI chrome overrides derived from it,
/// keeping `sql_*` and `terminal_ansi` overrides intact.
pub fn apply_core_edit(def: &mut ThemeDefinition, field: CoreColorField, rgb: u32) {
    field.set(&mut def.core, rgb);
    match field {
        CoreColorField::Bg | CoreColorField::Sidebar => {
            def.overrides.sidebar2 = None;
            def.overrides.tabbar = None;
            def.overrides.terminal_bg = None;
            def.overrides.zebra = None;
            def.overrides.thead = None;
        }
        CoreColorField::Panel => {
            def.overrides.hover = None;
            def.overrides.selected = None;
            def.overrides.zebra = None;
            def.overrides.thead = None;
            def.overrides.popover = None;
            def.overrides.grid_line = None;
            def.overrides.terminal_bg = None;
        }
        CoreColorField::Border => {
            def.overrides.grid_line = None;
            def.overrides.popover_border = None;
        }
        CoreColorField::Accent => {
            def.overrides.accent_fill = None;
        }
        CoreColorField::Text
        | CoreColorField::Muted
        | CoreColorField::Success
        | CoreColorField::Warning
        | CoreColorField::Danger
        | CoreColorField::SqlKeyword
        | CoreColorField::SqlString => {}
    }
}

fn ansi_from_hex(slots: [u32; 16]) -> [[u8; 3]; 16] {
    slots.map(rgb_bytes)
}

/// Look up one of the 14 built-in theme presets by kebab-case ID.
pub fn find_built_in(id: &str) -> Option<ThemeDefinition> {
    built_in_themes().into_iter().find(|t| t.id == id)
}

/// Return all 14 curated built-in theme presets (9 Dark + 5 Light).
pub fn built_in_themes() -> Vec<ThemeDefinition> {
    vec![
        // 1. Manta Dark (exact existing DARK palette)
        ThemeDefinition {
            id: DEFAULT_DARK_THEME_ID.to_string(),
            name: "Manta Dark".to_string(),
            kind: ThemeKind::Dark,
            built_in: true,
            core: CoreThemeColors {
                bg: DARK.bg,
                sidebar: DARK.sidebar,
                panel: DARK.panel,
                border: DARK.border,
                text: DARK.text,
                muted: DARK.muted,
                accent: DARK.accent,
                success: DARK.success,
                warning: DARK.warning,
                danger: DARK.danger,
                sql_keyword: 0x60a5fa,
                sql_string: 0x4ade80,
            },
            overrides: ThemeOverrides {
                sidebar2: Some(DARK.sidebar2),
                tabbar: Some(DARK.tabbar),
                terminal_bg: Some(DARK.terminal_bg),
                grid_line: Some(DARK.grid_line),
                accent_fill: Some(DARK.accent_fill),
                selected: Some(DARK.selected),
                hover: Some(DARK.hover),
                zebra: Some(DARK.zebra),
                thead: Some(DARK.thead),
                popover: Some(DARK.popover),
                popover_border: Some(DARK.popover_border),
                sql_comment: Some(0x71717a),
                sql_number: Some(DARK.warning),
                sql_function: Some(DARK.accent),
                sql_type: Some(0x38bdf8),
                sql_operator: Some(0xa1a1aa),
                terminal_ansi: Some(TERMINAL_DARK.ansi),
            },
        },
        // 2. Catppuccin Mocha
        ThemeDefinition {
            id: "catppuccin-mocha".to_string(),
            name: "Catppuccin Mocha".to_string(),
            kind: ThemeKind::Dark,
            built_in: true,
            core: CoreThemeColors {
                bg: 0x11111b,
                sidebar: 0x181825,
                panel: 0x1e1e2e,
                border: 0x313244,
                text: 0xcdd6f4,
                muted: 0xa6adc8,
                accent: 0x89b4fa,
                success: 0xa6e3a1,
                warning: 0xf9e2af,
                danger: 0xf38ba8,
                sql_keyword: 0xcba6f7,
                sql_string: 0xa6e3a1,
            },
            overrides: ThemeOverrides {
                selected: Some(0x313244),
                hover: Some(0x272838),
                sql_comment: Some(0x6c7086),
                sql_number: Some(0xfab387),
                sql_function: Some(0x89b4fa),
                sql_type: Some(0xf9e2af),
                sql_operator: Some(0x89dceb),
                terminal_ansi: Some(ansi_from_hex([
                    0x45475a, 0xf38ba8, 0xa6e3a1, 0xf9e2af, 0x89b4fa, 0xf5c2e7, 0x94e2d5, 0xbac2de,
                    0x585b70, 0xf38ba8, 0xa6e3a1, 0xf9e2af, 0x89b4fa, 0xf5c2e7, 0x94e2d5, 0xa6adc8,
                ])),
                ..ThemeOverrides::default()
            },
        },
        // 3. Tokyo Night
        ThemeDefinition {
            id: "tokyo-night".to_string(),
            name: "Tokyo Night".to_string(),
            kind: ThemeKind::Dark,
            built_in: true,
            core: CoreThemeColors {
                bg: 0x16161e,
                sidebar: 0x16161e,
                panel: 0x1a1b26,
                border: 0x292e42,
                text: 0xc0caf5,
                muted: 0x9aa5ce,
                accent: 0x7aa2f7,
                success: 0x9ece6a,
                warning: 0xe0af68,
                danger: 0xf7768e,
                sql_keyword: 0xbb9af7,
                sql_string: 0x9ece6a,
            },
            overrides: ThemeOverrides {
                selected: Some(0x283457),
                hover: Some(0x222536),
                sql_comment: Some(0x565f89),
                sql_number: Some(0xff9e64),
                sql_function: Some(0x7aa2f7),
                sql_type: Some(0x2ac3de),
                sql_operator: Some(0x89ddff),
                terminal_ansi: Some(ansi_from_hex([
                    0x15161e, 0xf7768e, 0x9ece6a, 0xe0af68, 0x7aa2f7, 0xbb9af7, 0x7dcfff, 0xa9b1d6,
                    0x414868, 0xf7768e, 0x9ece6a, 0xe0af68, 0x7aa2f7, 0xbb9af7, 0x7dcfff, 0xc0caf5,
                ])),
                ..ThemeOverrides::default()
            },
        },
        // 4. Dracula
        ThemeDefinition {
            id: "dracula".to_string(),
            name: "Dracula".to_string(),
            kind: ThemeKind::Dark,
            built_in: true,
            core: CoreThemeColors {
                bg: 0x21222c,
                sidebar: 0x21222c,
                panel: 0x282a36,
                border: 0x44475a,
                text: 0xf8f8f2,
                muted: 0xb6c0e0,
                accent: 0xbd93f9,
                success: 0x50fa7b,
                warning: 0xf1fa8c,
                danger: 0xff6e6e,
                sql_keyword: 0xff79c6,
                sql_string: 0xf1fa8c,
            },
            overrides: ThemeOverrides {
                selected: Some(0x44475a),
                hover: Some(0x343746),
                sql_comment: Some(0x6272a4),
                sql_number: Some(0xbd93f9),
                sql_function: Some(0x50fa7b),
                sql_type: Some(0x8be9fd),
                sql_operator: Some(0xff79c6),
                terminal_ansi: Some(ansi_from_hex([
                    0x21222c, 0xff5555, 0x50fa7b, 0xf1fa8c, 0xbd93f9, 0xff79c6, 0x8be9fd, 0xf8f8f2,
                    0x6272a4, 0xff6e6e, 0x69ff94, 0xffffa5, 0xd6acff, 0xff92df, 0xa4ffff, 0xffffff,
                ])),
                ..ThemeOverrides::default()
            },
        },
        // 5. One Dark Pro
        ThemeDefinition {
            id: "one-dark-pro".to_string(),
            name: "One Dark Pro".to_string(),
            kind: ThemeKind::Dark,
            built_in: true,
            core: CoreThemeColors {
                bg: 0x21252b,
                sidebar: 0x21252b,
                panel: 0x282c34,
                border: 0x3e4451,
                text: 0xc8ccd4,
                muted: 0x9da5b4,
                accent: 0x61afef,
                success: 0x98c379,
                warning: 0xe5c07b,
                danger: 0xe87b84,
                sql_keyword: 0xc678dd,
                sql_string: 0x98c379,
            },
            overrides: ThemeOverrides {
                selected: Some(0x323842),
                hover: Some(0x2c313c),
                sql_comment: Some(0x7f848e),
                sql_number: Some(0xd19a66),
                sql_function: Some(0x61afef),
                sql_type: Some(0xe5c07b),
                sql_operator: Some(0x56b6c2),
                terminal_ansi: Some(ansi_from_hex([
                    0x282c34, 0xe06c75, 0x98c379, 0xe5c07b, 0x61afef, 0xc678dd, 0x56b6c2, 0xabb2bf,
                    0x5c6370, 0xe06c75, 0x98c379, 0xe5c07b, 0x61afef, 0xc678dd, 0x56b6c2, 0xffffff,
                ])),
                ..ThemeOverrides::default()
            },
        },
        // 6. Nord
        ThemeDefinition {
            id: "nord".to_string(),
            name: "Nord".to_string(),
            kind: ThemeKind::Dark,
            built_in: true,
            core: CoreThemeColors {
                bg: 0x242933,
                sidebar: 0x272c36,
                panel: 0x2e3440,
                border: 0x3b4252,
                text: 0xeceff4,
                muted: 0xbac4d6,
                accent: 0x88c0d0,
                success: 0xa3be8c,
                warning: 0xebcb8b,
                danger: 0xe68992,
                sql_keyword: 0x81a1c1,
                sql_string: 0xa3be8c,
            },
            overrides: ThemeOverrides {
                selected: Some(0x434c5e),
                hover: Some(0x3b4252),
                sql_comment: Some(0x616e88),
                sql_number: Some(0xb48ead),
                sql_function: Some(0x88c0d0),
                sql_type: Some(0x8fbcbb),
                sql_operator: Some(0x81a1c1),
                terminal_ansi: Some(ansi_from_hex([
                    0x3b4252, 0xbf616a, 0xa3be8c, 0xebcb8b, 0x81a1c1, 0xb48ead, 0x88c0d0, 0xe5e9f0,
                    0x4c566a, 0xbf616a, 0xa3be8c, 0xebcb8b, 0x81a1c1, 0xb48ead, 0x8fbcbb, 0xeceff4,
                ])),
                ..ThemeOverrides::default()
            },
        },
        // 7. Gruvbox Dark
        ThemeDefinition {
            id: "gruvbox-dark".to_string(),
            name: "Gruvbox Dark".to_string(),
            kind: ThemeKind::Dark,
            built_in: true,
            core: CoreThemeColors {
                bg: 0x1d2021,
                sidebar: 0x242424,
                panel: 0x282828,
                border: 0x3c3836,
                text: 0xebdbb2,
                muted: 0xbdae93,
                accent: 0xfe8019,
                success: 0xb8bb26,
                warning: 0xfabd2f,
                danger: 0xfc5f4c,
                sql_keyword: 0xfb4934,
                sql_string: 0xb8bb26,
            },
            overrides: ThemeOverrides {
                selected: Some(0x3c3836),
                hover: Some(0x32302f),
                sql_comment: Some(0x928374),
                sql_number: Some(0xd3869b),
                sql_function: Some(0x8ec07c),
                sql_type: Some(0xfabd2f),
                sql_operator: Some(0xfe8019),
                terminal_ansi: Some(ansi_from_hex([
                    0x282828, 0xcc241d, 0x98971a, 0xd79921, 0x458588, 0xb16286, 0x689d6a, 0xa89984,
                    0x928374, 0xfb4934, 0xb8bb26, 0xfabd2f, 0x83a598, 0xd3869b, 0x8ec07c, 0xebdbb2,
                ])),
                ..ThemeOverrides::default()
            },
        },
        // 8. Rosé Pine
        ThemeDefinition {
            id: "rose-pine".to_string(),
            name: "Rosé Pine".to_string(),
            kind: ThemeKind::Dark,
            built_in: true,
            core: CoreThemeColors {
                bg: 0x191724,
                sidebar: 0x1f1d2e,
                panel: 0x211f30,
                border: 0x403d52,
                text: 0xe0def4,
                muted: 0xa49fc2,
                accent: 0xebbcba,
                success: 0x9ccfd8,
                warning: 0xf6c177,
                danger: 0xeb6f92,
                sql_keyword: 0x9ccfd8,
                sql_string: 0xf6c177,
            },
            overrides: ThemeOverrides {
                selected: Some(0x312e45),
                hover: Some(0x26233a),
                sql_comment: Some(0x6e6a86),
                sql_number: Some(0xebbcba),
                sql_function: Some(0xc4a7e7),
                sql_type: Some(0x9ccfd8),
                sql_operator: Some(0x908caa),
                terminal_ansi: Some(ansi_from_hex([
                    0x26233a, 0xeb6f92, 0x31748f, 0xf6c177, 0x9ccfd8, 0xc4a7e7, 0xebbcba, 0xe0def4,
                    0x6e6a86, 0xeb6f92, 0x31748f, 0xf6c177, 0x9ccfd8, 0xc4a7e7, 0xebbcba, 0xe0def4,
                ])),
                ..ThemeOverrides::default()
            },
        },
        // 9. GitHub Dark
        ThemeDefinition {
            id: "github-dark".to_string(),
            name: "GitHub Dark".to_string(),
            kind: ThemeKind::Dark,
            built_in: true,
            core: CoreThemeColors {
                bg: 0x090c10,
                sidebar: 0x0d1117,
                panel: 0x161b22,
                border: 0x30363d,
                text: 0xe6edf3,
                muted: 0x9198a1,
                accent: 0x58a6ff,
                success: 0x3fb950,
                warning: 0xd29922,
                danger: 0xf85149,
                sql_keyword: 0xff7b72,
                sql_string: 0xa5d6ff,
            },
            overrides: ThemeOverrides {
                selected: Some(0x212832),
                hover: Some(0x1b2028),
                sql_comment: Some(0x8b949e),
                sql_number: Some(0x79c0ff),
                sql_function: Some(0xd2a8ff),
                sql_type: Some(0xffa657),
                sql_operator: Some(0x79c0ff),
                terminal_ansi: Some(ansi_from_hex([
                    0x484f58, 0xff7b72, 0x3fb950, 0xd29922, 0x58a6ff, 0xbc8cff, 0x39c5cf, 0xb1bac4,
                    0x6e7681, 0xffa198, 0x56d364, 0xe3b341, 0x79c0ff, 0xd2a8ff, 0x56d4dd, 0xf0f6fc,
                ])),
                ..ThemeOverrides::default()
            },
        },
        // 10. Manta Light (exact existing LIGHT palette)
        ThemeDefinition {
            id: DEFAULT_LIGHT_THEME_ID.to_string(),
            name: "Manta Light".to_string(),
            kind: ThemeKind::Light,
            built_in: true,
            core: CoreThemeColors {
                bg: LIGHT.bg,
                sidebar: LIGHT.sidebar,
                panel: LIGHT.panel,
                border: LIGHT.border,
                text: LIGHT.text,
                muted: LIGHT.muted,
                accent: LIGHT.accent,
                success: LIGHT.success,
                warning: LIGHT.warning,
                danger: LIGHT.danger,
                sql_keyword: 0x2f5fd0,
                sql_string: LIGHT.success,
            },
            overrides: ThemeOverrides {
                sidebar2: Some(LIGHT.sidebar2),
                tabbar: Some(LIGHT.tabbar),
                terminal_bg: Some(LIGHT.terminal_bg),
                grid_line: Some(LIGHT.grid_line),
                accent_fill: Some(LIGHT.accent_fill),
                selected: Some(LIGHT.selected),
                hover: Some(LIGHT.hover),
                zebra: Some(LIGHT.zebra),
                thead: Some(LIGHT.thead),
                popover: Some(LIGHT.popover),
                popover_border: Some(LIGHT.popover_border),
                sql_comment: Some(0x6e6e76),
                sql_number: Some(LIGHT.warning),
                sql_function: Some(LIGHT.accent_fill),
                sql_type: Some(0x0b7285),
                sql_operator: Some(0x52525b),
                terminal_ansi: Some(TERMINAL_LIGHT.ansi),
            },
        },
        // 11. Catppuccin Latte
        ThemeDefinition {
            id: "catppuccin-latte".to_string(),
            name: "Catppuccin Latte".to_string(),
            kind: ThemeKind::Light,
            built_in: true,
            core: CoreThemeColors {
                bg: 0xdce0e8,
                sidebar: 0xe6e9ef,
                panel: 0xeff1f5,
                border: 0xbcc0cc,
                text: 0x4c4f69,
                muted: 0x54576d,
                accent: 0x1e66f5,
                success: 0x267521,
                warning: 0x8d570b,
                danger: 0xc80d33,
                sql_keyword: 0x8839ef,
                sql_string: 0x267521,
            },
            overrides: ThemeOverrides {
                selected: Some(0xd3d7e2),
                hover: Some(0xe1e4ec),
                sql_comment: Some(0x7c7f93),
                sql_number: Some(0xfe640b),
                sql_function: Some(0x1e66f5),
                sql_type: Some(0xdf8e1d),
                sql_operator: Some(0x04a5e5),
                terminal_ansi: Some(ansi_from_hex([
                    0x5c5f77, 0xd20f39, 0x40a02b, 0xdf8e1d, 0x1e66f5, 0xea76cb, 0x179299, 0xacb0be,
                    0x6c6f85, 0xd20f39, 0x40a02b, 0xdf8e1d, 0x1e66f5, 0xea76cb, 0x179299, 0xbcc0cc,
                ])),
                ..ThemeOverrides::default()
            },
        },
        // 12. GitHub Light
        ThemeDefinition {
            id: "github-light".to_string(),
            name: "GitHub Light".to_string(),
            kind: ThemeKind::Light,
            built_in: true,
            core: CoreThemeColors {
                bg: 0xf6f8fa,
                sidebar: 0xf6f8fa,
                panel: 0xffffff,
                border: 0xd0d7de,
                text: 0x1f2328,
                muted: 0x59636e,
                accent: 0x0969da,
                success: 0x11732d,
                warning: 0x8f5d00,
                danger: 0xcf222e,
                sql_keyword: 0xcf222e,
                sql_string: 0x0a3069,
            },
            overrides: ThemeOverrides {
                selected: Some(0xe6ebf1),
                hover: Some(0xeff2f6),
                sql_comment: Some(0x6e7781),
                sql_number: Some(0x0550ae),
                sql_function: Some(0x8250df),
                sql_type: Some(0x953800),
                sql_operator: Some(0x0550ae),
                terminal_ansi: Some(ansi_from_hex([
                    0x24292f, 0xcf222e, 0x116329, 0x4d2d00, 0x0969da, 0x8250df, 0x1b7c83, 0x6e7781,
                    0x57606a, 0xa40e26, 0x1a7f37, 0x633c01, 0x218bff, 0xa475f9, 0x3192aa, 0x8c959f,
                ])),
                ..ThemeOverrides::default()
            },
        },
        // 13. Solarized Light
        ThemeDefinition {
            id: "solarized-light".to_string(),
            name: "Solarized Light".to_string(),
            kind: ThemeKind::Light,
            built_in: true,
            core: CoreThemeColors {
                bg: 0xf5eedb,
                sidebar: 0xeee8d5,
                panel: 0xfdf6e3,
                border: 0xddd6c1,
                text: 0x374c54,
                muted: 0x485c64,
                accent: 0x1b6ea8,
                success: 0x586d00,
                warning: 0x856100,
                danger: 0xbd2421,
                sql_keyword: 0x6a7a00,
                sql_string: 0x1b7c75,
            },
            overrides: ThemeOverrides {
                selected: Some(0xded7c4),
                hover: Some(0xe7e0cd),
                zebra: Some(0xf8f1de),
                sql_comment: Some(0x93a1a1),
                sql_number: Some(0xd33682),
                sql_function: Some(0x268bd2),
                sql_type: Some(0xb58900),
                sql_operator: Some(0x586e75),
                terminal_ansi: Some(ansi_from_hex([
                    0x073642, 0xdc322f, 0x859900, 0xb58900, 0x268bd2, 0xd33682, 0x2aa198, 0xeee8d5,
                    0x002b36, 0xcb4b16, 0x586e75, 0x657b83, 0x839496, 0x6c71c4, 0x93a1a1, 0xfdf6e3,
                ])),
                ..ThemeOverrides::default()
            },
        },
        // 14. Gruvbox Light
        ThemeDefinition {
            id: "gruvbox-light".to_string(),
            name: "Gruvbox Light".to_string(),
            kind: ThemeKind::Light,
            built_in: true,
            core: CoreThemeColors {
                bg: 0xf5ebd0,
                sidebar: 0xf2e5bc,
                panel: 0xfbf1c7,
                border: 0xd5c4a1,
                text: 0x3c3836,
                muted: 0x595049,
                accent: 0xaf3a03,
                success: 0x5b5d09,
                warning: 0x8a580b,
                danger: 0x9d0006,
                sql_keyword: 0x9d0006,
                sql_string: 0x64600a,
            },
            overrides: ThemeOverrides {
                selected: Some(0xe6d6ad),
                hover: Some(0xeadbb0),
                sql_comment: Some(0x928374),
                sql_number: Some(0x8f3f71),
                sql_function: Some(0x427b58),
                sql_type: Some(0xb57614),
                sql_operator: Some(0xaf3a03),
                terminal_ansi: Some(ansi_from_hex([
                    0xebdbb2, 0xcc241d, 0x98971a, 0xd79921, 0x458588, 0xb16286, 0x689d6a, 0x7c6f64,
                    0x928374, 0x9d0006, 0x79740e, 0xb57614, 0x076678, 0x8f3f71, 0x427b58, 0x3c3836,
                ])),
                ..ThemeOverrides::default()
            },
        },
    ]
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use crate::grid_filter::HighlightColor;
    use crate::ui::tokens::highlight_tint;

    use super::*;

    const ALL_HIGHLIGHT_COLORS: [HighlightColor; 7] = [
        HighlightColor::Red,
        HighlightColor::Amber,
        HighlightColor::Green,
        HighlightColor::Blue,
        HighlightColor::Purple,
        HighlightColor::Cyan,
        HighlightColor::Pink,
    ];

    fn sample_core_dark() -> CoreThemeColors {
        CoreThemeColors {
            bg: 0x161618,
            sidebar: 0x1d1d20,
            panel: 0x202023,
            border: 0x2e2e33,
            text: 0xe6e6e8,
            muted: 0x939399,
            accent: 0xd97757,
            success: 0x22c55e,
            warning: 0xf2b44a,
            danger: 0xf87171,
            sql_keyword: 0x7aa2f7,
            sql_string: 0x9ece6a,
        }
    }

    #[test]
    fn built_in_catalog_has_14_presets_and_preserves_manta_defaults() {
        let themes = built_in_themes();
        assert_eq!(themes.len(), 14);
        assert_eq!(
            themes.iter().filter(|t| t.kind == ThemeKind::Dark).count(),
            9
        );
        assert_eq!(
            themes.iter().filter(|t| t.kind == ThemeKind::Light).count(),
            5
        );

        let expected_ids = [
            "manta-dark",
            "catppuccin-mocha",
            "tokyo-night",
            "dracula",
            "one-dark-pro",
            "nord",
            "gruvbox-dark",
            "rose-pine",
            "github-dark",
            "manta-light",
            "catppuccin-latte",
            "github-light",
            "solarized-light",
            "gruvbox-light",
        ];
        let actual_ids: Vec<&str> = themes.iter().map(|t| t.id.as_str()).collect();
        for id in expected_ids {
            assert!(
                actual_ids.contains(&id),
                "missing expected built-in preset {id}"
            );
            let found = find_built_in(id).expect("find_built_in should locate preset");
            assert_eq!(found.id, id);
            assert!(found.built_in);
            assert!(!found.name.trim().is_empty());
        }
        assert!(find_built_in("missing-preset").is_none());

        let manta_dark = find_built_in(DEFAULT_DARK_THEME_ID).unwrap();
        assert_eq!(derive_palette(&manta_dark), DARK);

        let manta_light = find_built_in(DEFAULT_LIGHT_THEME_ID).unwrap();
        assert_eq!(derive_palette(&manta_light), LIGHT);
    }

    #[test]
    fn all_14_built_in_presets_pass_wcag_aa() {
        let themes = built_in_themes();
        assert_eq!(themes.len(), 14);

        let mut failures = Vec::new();
        for def in themes {
            let p = derive_palette(&def);
            let id = &def.id;
            assert_eq!(
                p.is_dark(),
                def.kind == ThemeKind::Dark,
                "{id}: Palette::is_dark mismatch"
            );
            assert_ne!(
                p.hover, p.sidebar,
                "{id}: hover ({:06x}) equals sidebar",
                p.hover
            );
            assert_ne!(
                p.hover, p.tabbar,
                "{id}: hover ({:06x}) equals tabbar",
                p.hover
            );

            for (surf_name, surf) in [
                ("bg", p.bg),
                ("panel", p.panel),
                ("sidebar", p.sidebar),
                ("selected", p.selected),
            ] {
                let r = contrast(p.text, surf);
                if r < 4.5 {
                    failures.push(format!("{id}: text on {surf_name} ({surf:06x}) = {r:.2}"));
                }
            }

            for (surf_name, surf) in [("panel", p.panel), ("selected", p.selected)] {
                let r_muted = contrast(p.muted, surf);
                if r_muted < 4.5 {
                    failures.push(format!(
                        "{id}: muted on {surf_name} ({surf:06x}) = {r_muted:.2}"
                    ));
                }
                let r_staged = contrast(p.staged_text, surf);
                if r_staged < 4.5 {
                    failures.push(format!(
                        "{id}: staged_text on {surf_name} ({surf:06x}) = {r_staged:.2}"
                    ));
                }
            }

            let r_accent = contrast(p.on_accent, p.accent_fill);
            if r_accent < 4.5 {
                failures.push(format!("{id}: on_accent on accent_fill = {r_accent:.2}"));
            }

            for (sem_name, fg) in [
                ("success", p.success),
                ("warning", p.warning),
                ("danger", p.danger),
            ] {
                let r = contrast(fg, p.panel);
                if r < 4.5 {
                    failures.push(format!("{id}: {sem_name} on panel = {r:.2}"));
                }
            }

            for color in ALL_HIGHLIGHT_COLORS {
                let (rgb, alpha) = highlight_tint(&p, color);
                for (surf_name, surf) in [("bg", p.bg), ("zebra", p.zebra)] {
                    let blended = blend_rgb(rgb, surf, alpha);
                    let r = contrast(p.text, blended);
                    if r < 4.5 {
                        failures.push(format!(
                            "{id}: highlight {color:?} on {surf_name} ({blended:06x}) = {r:.2}"
                        ));
                    }
                }
            }
        }
        assert!(
            failures.is_empty(),
            "WCAG AA failures:\n{}",
            failures.join("\n")
        );
    }

    #[test]
    fn apply_core_edit_clears_dependent_ui_overrides_but_preserves_sql_and_ansi() {
        let full_overrides = ThemeOverrides {
            sidebar2: Some(0x111111),
            tabbar: Some(0x222222),
            terminal_bg: Some(0x333333),
            grid_line: Some(0x444444),
            accent_fill: Some(0x555555),
            selected: Some(0x666666),
            hover: Some(0x777777),
            zebra: Some(0x888888),
            thead: Some(0x999999),
            popover: Some(0xaaaaaa),
            popover_border: Some(0xbbbbbb),
            sql_comment: Some(0x6272a4),
            sql_number: Some(0xbd93f9),
            sql_function: Some(0x50fa7b),
            sql_type: Some(0x8be9fd),
            sql_operator: Some(0xff79c6),
            terminal_ansi: Some(TERMINAL_DARK.ansi),
        };
        let mut def = ThemeDefinition {
            id: "custom-test".to_string(),
            name: "Custom Test".to_string(),
            kind: ThemeKind::Dark,
            built_in: false,
            core: sample_core_dark(),
            overrides: full_overrides.clone(),
        };

        apply_core_edit(&mut def, CoreColorField::Panel, 0x252529);
        assert_eq!(def.core.panel, 0x252529);
        assert_eq!(def.overrides.hover, None);
        assert_eq!(def.overrides.selected, None);
        assert_eq!(def.overrides.zebra, None);
        assert_eq!(def.overrides.thead, None);
        assert_eq!(def.overrides.popover, None);
        assert_eq!(def.overrides.grid_line, None);
        assert_eq!(def.overrides.terminal_bg, None);
        assert_eq!(def.overrides.accent_fill, Some(0x555555));
        assert_eq!(def.overrides.sidebar2, Some(0x111111));
        assert_eq!(def.overrides.tabbar, Some(0x222222));
        assert_eq!(def.overrides.popover_border, Some(0xbbbbbb));
        assert_eq!(def.overrides.sql_comment, Some(0x6272a4));
        assert_eq!(def.overrides.terminal_ansi, Some(TERMINAL_DARK.ansi));

        apply_core_edit(&mut def, CoreColorField::Accent, 0x3b82f6);
        assert_eq!(def.core.accent, 0x3b82f6);
        assert_eq!(def.overrides.accent_fill, None);
        assert_eq!(def.overrides.sql_comment, Some(0x6272a4));
        assert_eq!(def.overrides.terminal_ansi, Some(TERMINAL_DARK.ansi));

        def.overrides = full_overrides.clone();
        apply_core_edit(&mut def, CoreColorField::Border, 0x3a3a42);
        assert_eq!(def.overrides.grid_line, None);
        assert_eq!(def.overrides.popover_border, None);
        assert_eq!(def.overrides.hover, Some(0x777777));
        assert_eq!(def.overrides.sidebar2, Some(0x111111));
        assert_eq!(def.overrides.sql_comment, Some(0x6272a4));
        assert_eq!(def.overrides.terminal_ansi, Some(TERMINAL_DARK.ansi));

        def.overrides = full_overrides;
        apply_core_edit(&mut def, CoreColorField::Bg, 0x101014);
        assert_eq!(def.overrides.sidebar2, None);
        assert_eq!(def.overrides.tabbar, None);
        assert_eq!(def.overrides.terminal_bg, None);
        assert_eq!(def.overrides.zebra, None);
        assert_eq!(def.overrides.thead, None);
        assert_eq!(def.overrides.hover, Some(0x777777));
        assert_eq!(def.overrides.selected, Some(0x666666));
        assert_eq!(def.overrides.accent_fill, Some(0x555555));
        assert_eq!(def.overrides.sql_comment, Some(0x6272a4));
        assert_eq!(def.overrides.terminal_ansi, Some(TERMINAL_DARK.ansi));
    }

    #[test]
    fn derive_terminal_palette_uses_ansi_override_or_synthesizes_from_core() {
        let mut custom_ansi = TERMINAL_DARK.ansi;
        custom_ansi[1] = [0xaa, 0x11, 0x22];
        custom_ansi[12] = [0x33, 0x99, 0xff];

        let mut def = ThemeDefinition {
            id: "term-test".to_string(),
            name: "Term Test".to_string(),
            kind: ThemeKind::Dark,
            built_in: false,
            core: sample_core_dark(),
            overrides: ThemeOverrides {
                terminal_ansi: Some(custom_ansi),
                ..ThemeOverrides::default()
            },
        };
        let p = derive_palette(&def);
        let tp_override = derive_terminal_palette(&def, &p);
        assert_eq!(tp_override.ansi, custom_ansi);
        assert_eq!(tp_override.bg, [0x19, 0x19, 0x1b]);
        assert_eq!(tp_override.fg, [0xe6, 0xe6, 0xe8]);
        assert_eq!(tp_override.cursor, [0xd9, 0x77, 0x57]);

        def.overrides.terminal_ansi = None;
        let tp_synth = derive_terminal_palette(&def, &p);
        assert_eq!(tp_synth.ansi[1], [0xf8, 0x71, 0x71]); // danger
        assert_eq!(tp_synth.ansi[2], [0x22, 0xc5, 0x5e]); // success
        assert_eq!(tp_synth.ansi[3], [0xf2, 0xb4, 0x4a]); // warning
        assert_eq!(tp_synth.ansi[4], [0x7a, 0xa2, 0xf7]); // sql_keyword
        assert_eq!(tp_synth.ansi[5], [0xd9, 0x77, 0x57]); // accent
        assert_eq!(tp_synth.ansi[6], [0x9e, 0xce, 0x6a]); // sql_string
        for slot in 9..=14 {
            assert_ne!(
                tp_synth.ansi[slot],
                tp_synth.ansi[slot - 8],
                "bright slot {slot} should differ from normal slot on dark terminal_bg"
            );
        }

        let mut light_def = find_built_in(DEFAULT_LIGHT_THEME_ID).unwrap();
        light_def.overrides.terminal_ansi = None;
        let light_p = derive_palette(&light_def);
        let light_tp = derive_terminal_palette(&light_def, &light_p);
        assert_eq!(light_tp.ansi[1], [0xc9, 0x20, 0x20]); // danger
        assert_eq!(light_tp.ansi[4], [0x2f, 0x5f, 0xd0]); // sql_keyword
        assert!(
            luminance(
                ((light_tp.ansi[12][0] as u32) << 16)
                    | ((light_tp.ansi[12][1] as u32) << 8)
                    | (light_tp.ansi[12][2] as u32)
            ) < luminance(light_def.core.sql_keyword)
        );
    }

    #[test]
    fn ensure_aa_contrast_nudges_failing_fg_and_preserves_passing_fg() {
        assert_eq!(ensure_aa_contrast(0xe6e6e8, 0x202023, 4.5), 0xe6e6e8);
        let nudged_dark = ensure_aa_contrast(0x505058, 0x202023, 4.5);
        assert!(contrast(nudged_dark, 0x202023) >= 4.5);
        assert!(contrast(nudged_dark, 0x202023) < 5.0);

        let crossed_dark = ensure_aa_contrast(0x101010, 0x202023, 4.5);
        assert!(contrast(crossed_dark, 0x202023) >= 4.5);

        assert_eq!(ensure_aa_contrast(0x1d1d1f, 0xffffff, 4.5), 0x1d1d1f);
        let nudged_light = ensure_aa_contrast(0xaaaaaa, 0xffffff, 4.5);
        assert!(contrast(nudged_light, 0xffffff) >= 4.5);
        assert!(contrast(nudged_light, 0xffffff) < 5.0);

        // Mid-tone bg (L ~ 0.216 < 0.5) where white only gets ~3.95:1 but black gets ~5.3:1.
        let nudged_mid = ensure_aa_contrast(0x707070, 0x808080, 4.5);
        assert!(contrast(nudged_mid, 0x808080) >= 4.5);
        assert_eq!(ensure_aa_contrast(0x123456, 0x202023, f32::NAN), 0x123456);
    }

    #[test]
    fn mix_rgb_and_derive_palette_formulas_work_without_overrides() {
        assert_eq!(mix_rgb(0x000000, 0xffffff, 0.5), 0x808080);
        assert_eq!(mix_rgb(0x102030, 0x405060, 0.0), 0x102030);
        assert_eq!(mix_rgb(0x102030, 0x405060, 1.0), 0x405060);

        let def = ThemeDefinition {
            id: "bare-light".to_string(),
            name: "Bare Light".to_string(),
            kind: ThemeKind::Light,
            built_in: false,
            core: CoreThemeColors {
                bg: 0xf6f6f7,
                sidebar: 0xefeff1,
                panel: 0xffffff,
                border: 0xe2e2e6,
                text: 0x1d1d1f,
                muted: 0x66666e,
                accent: 0xc4623f,
                success: 0x107736,
                warning: 0x8e5d11,
                danger: 0xc92020,
                sql_keyword: 0x2f5fd0,
                sql_string: 0x107736,
            },
            overrides: ThemeOverrides::default(),
        };
        assert!(def.overrides.is_empty());

        let p = derive_palette(&def);
        assert_eq!(p.sidebar2, mix_rgb(def.core.sidebar, def.core.bg, 0.45));
        assert_eq!(p.tabbar, mix_rgb(def.core.sidebar, def.core.bg, 0.30));
        assert_eq!(p.terminal_bg, mix_rgb(def.core.bg, def.core.panel, 0.25));
        assert_eq!(p.grid_line, mix_rgb(def.core.border, def.core.panel, 0.35));
        assert_eq!(p.hover, mix_rgb(def.core.panel, def.core.text, 0.05));
        assert_eq!(p.selected, mix_rgb(def.core.panel, def.core.text, 0.09));
        assert_eq!(p.zebra, mix_rgb(def.core.panel, def.core.bg, 0.35));
        assert_eq!(p.thead, mix_rgb(def.core.panel, def.core.sidebar, 0.50));
        assert_eq!(p.popover, def.core.panel);
        assert_eq!(
            p.popover_border,
            mix_rgb(def.core.border, def.core.text, 0.12)
        );
        assert!(contrast(p.on_accent, p.accent_fill) >= 4.5);
        assert!(contrast(p.staged_text, p.selected) >= 4.5);
        assert!(contrast(p.staged_text, p.panel) >= 4.5);

        let json = serde_json::to_string(&def).unwrap();
        assert!(!json.contains("overrides"));
        let decoded: ThemeDefinition = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded, def);
        assert!(
            !find_built_in(DEFAULT_DARK_THEME_ID)
                .unwrap()
                .overrides
                .is_empty()
        );
    }

    #[test]
    fn core_color_field_accessors_cover_all_12_fields() {
        assert_eq!(CoreColorField::ALL.len(), 12);
        let labels: HashSet<&str> = CoreColorField::ALL.iter().map(|f| f.label()).collect();
        assert_eq!(labels.len(), 12);

        let mut core = sample_core_dark();
        for (idx, field) in CoreColorField::ALL.iter().enumerate() {
            let val = 0x101010 + (idx as u32) * 0x050505;
            field.set(&mut core, val);
            assert_eq!(field.get(&core), val);
        }
    }
}
