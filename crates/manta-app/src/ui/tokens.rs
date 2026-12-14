//! Design tokens (spec §5.1). Colours are `0xRRGGBB`.

use manta_core::connection::EnvTag;

use crate::grid_filter::HighlightColor;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Palette {
    pub bg: u32,
    pub sidebar: u32,
    pub sidebar2: u32,
    pub panel: u32,
    pub tabbar: u32,
    pub terminal_bg: u32,
    pub border: u32,
    pub grid_line: u32,
    pub text: u32,
    pub muted: u32,
    pub accent: u32,
    pub accent_fill: u32,
    pub on_accent: u32,
    pub selected: u32,
    pub hover: u32,
    pub zebra: u32,
    pub thead: u32,
    pub popover: u32,
    pub popover_border: u32,
    /// Base colour of staged cells (the accent).
    pub staged: u32,
    pub staged_bg_alpha: f32,
    pub staged_border_alpha: f32,
    pub staged_text: u32,
    pub success: u32,
    pub warning: u32,
    pub danger: u32,
}

impl Palette {
    /// Returns `true` when the primary background luminance is dark (`< 0.5`).
    pub fn is_dark(&self) -> bool {
        luminance(self.bg) < 0.5
    }
}

pub const DARK: Palette = Palette {
    bg: 0x161618,
    sidebar: 0x1d1d20,
    sidebar2: 0x19191c,
    panel: 0x202023,
    tabbar: 0x1b1b1e,
    terminal_bg: 0x18181a,
    border: 0x2e2e33,
    grid_line: 0x2a2a2e,
    text: 0xe6e6e8,
    // Spec #8b8b92; raised for AA (4.5:1) on `selected`.
    muted: 0x939399,
    accent: 0xd97757,
    accent_fill: 0xb4532f,
    on_accent: 0xffffff,
    selected: 0x2c2c31,
    hover: 0x26262a,
    zebra: 0x1e1e21,
    thead: 0x232327,
    popover: 0x232327,
    popover_border: 0x3a3a40,
    staged: 0xd97757,
    staged_bg_alpha: 0.16,
    staged_border_alpha: 0.55,
    staged_text: 0xe8916f,
    success: 0x22c55e,
    warning: 0xf2b44a,
    danger: 0xf87171,
};

pub const LIGHT: Palette = Palette {
    bg: 0xf6f6f7,
    sidebar: 0xefeff1,
    sidebar2: 0xf3f3f5,
    panel: 0xffffff,
    tabbar: 0xefeff1,
    terminal_bg: 0xfbfbfc,
    border: 0xe2e2e6,
    grid_line: 0xececef,
    text: 0x1d1d1f,
    // Spec #6e6e76; darkened for AA (4.5:1) on `selected`.
    muted: 0x66666e,
    accent: 0xc4623f,
    accent_fill: 0xa94f2c,
    on_accent: 0xffffff,
    selected: 0xe6e6ea,
    // Spec #efeff1 equals `sidebar` and `tabbar`, so rows and tabs there showed no hover;
    // darkened to a visible cue that keeps `muted` at AA (4.5:1).
    hover: 0xe9e9ec,
    zebra: 0xf8f8fa,
    thead: 0xf3f3f5,
    popover: 0xffffff,
    popover_border: 0xdcdce1,
    staged: 0xc4623f,
    staged_bg_alpha: 0.12,
    staged_border_alpha: 0.50,
    // Darkened from #b4532f so staged text keeps AA (4.5:1) on `tabbar`, `sidebar`, `thead`, and `selected`.
    staged_text: 0xa74d2b,
    // success/warning/danger: spec #16a34a/#9a6512/#dc2626, darkened for AA as text on every surface.
    success: 0x107736,
    warning: 0x8e5d11,
    danger: 0xc92020,
};

pub fn env_color(tag: EnvTag) -> u32 {
    match tag {
        EnvTag::Local => 0x22c55e,
        EnvTag::Staging => 0xf59e0b,
        EnvTag::Prod => 0xef4444,
    }
}

pub const BASE_REM_PX: f32 = 13.0;
pub const DEFAULT_MONO_FONT_SIZE: f32 = 14.0;
pub const MIN_MONO_FONT_SIZE: f32 = 12.0;
pub const MAX_MONO_FONT_SIZE: f32 = 18.0;

/// Clamp a mono font size to `12.0..=18.0` rounded to the nearest `0.5px`
/// (falling back to [`DEFAULT_MONO_FONT_SIZE`] for non-finite inputs).
pub fn clamp_mono_font_size(size: f32) -> f32 {
    if !size.is_finite() {
        return DEFAULT_MONO_FONT_SIZE;
    }
    let clamped = size.clamp(MIN_MONO_FONT_SIZE, MAX_MONO_FONT_SIZE);
    (clamped * 2.0).round() * 0.5
}

/// Convert a pixel size at 100% UI scale to a `rem` multiplier against [`BASE_REM_PX`].
pub const fn ui_rem_factor(px_at_100: f32) -> f32 {
    px_at_100 / BASE_REM_PX
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TypeRole {
    PageTitle,
    ModalTitle,
    SectionTitle,
    Body,
    Menu,
    Control,
    ColHeader,
    Secondary,
    GroupLabel,
    Micro,
}

impl TypeRole {
    pub const ALL: [Self; 10] = [
        Self::PageTitle,
        Self::ModalTitle,
        Self::SectionTitle,
        Self::Body,
        Self::Menu,
        Self::Control,
        Self::ColHeader,
        Self::Secondary,
        Self::GroupLabel,
        Self::Micro,
    ];

    pub const fn px_at_100(self) -> f32 {
        match self {
            Self::PageTitle => 20.0,
            Self::ModalTitle => 15.0,
            Self::SectionTitle => 13.5,
            Self::Body => 13.0,
            Self::Menu => 12.8,
            Self::Control => 12.5,
            Self::ColHeader => 12.5,
            Self::Secondary => 12.0,
            Self::GroupLabel => 11.5,
            Self::Micro => 11.0,
        }
    }

    /// Font weight (CSS 100..900) herdr uses for the role.
    pub const fn weight(self) -> u16 {
        match self {
            Self::Body | Self::Secondary | Self::Menu | Self::Control => 400,
            Self::GroupLabel | Self::Micro => 500,
            Self::PageTitle | Self::ModalTitle | Self::SectionTitle | Self::ColHeader => 600,
        }
    }

    pub const fn rem_factor(self) -> f32 {
        ui_rem_factor(self.px_at_100())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum UiScale {
    S90,
    #[default]
    S100,
    S110,
    S120,
    S130,
}

impl UiScale {
    pub const ALL: [Self; 5] = [Self::S90, Self::S100, Self::S110, Self::S120, Self::S130];

    pub const fn percent(self) -> u16 {
        match self {
            Self::S90 => 90,
            Self::S100 => 100,
            Self::S110 => 110,
            Self::S120 => 120,
            Self::S130 => 130,
        }
    }

    pub const fn factor(self) -> f32 {
        self.percent() as f32 / 100.0
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::S90 => "90%",
            Self::S100 => "100%",
            Self::S110 => "110%",
            Self::S120 => "120%",
            Self::S130 => "130%",
        }
    }

    pub const fn step_up(self) -> Self {
        match self {
            Self::S90 => Self::S100,
            Self::S100 => Self::S110,
            Self::S110 => Self::S120,
            Self::S120 | Self::S130 => Self::S130,
        }
    }

    pub const fn step_down(self) -> Self {
        match self {
            Self::S90 | Self::S100 => Self::S90,
            Self::S110 => Self::S100,
            Self::S120 => Self::S110,
            Self::S130 => Self::S120,
        }
    }

    pub const fn from_percent(pct: u16) -> Option<Self> {
        match pct {
            90 => Some(Self::S90),
            100 => Some(Self::S100),
            110 => Some(Self::S110),
            120 => Some(Self::S120),
            130 => Some(Self::S130),
            _ => None,
        }
    }
}

impl<'de> serde::Deserialize<'de> for UiScale {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        struct UiScaleVisitor;

        impl<'de> serde::de::Visitor<'de> for UiScaleVisitor {
            type Value = UiScale;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(
                    "a UI scale string (\"s90\"..\"s130\") or integer percentage (90..=130)",
                )
            }

            fn visit_u64<E: serde::de::Error>(self, v: u64) -> Result<Self::Value, E> {
                u16::try_from(v)
                    .ok()
                    .and_then(UiScale::from_percent)
                    .ok_or_else(|| E::invalid_value(serde::de::Unexpected::Unsigned(v), &self))
            }

            fn visit_i64<E: serde::de::Error>(self, v: i64) -> Result<Self::Value, E> {
                u16::try_from(v)
                    .ok()
                    .and_then(UiScale::from_percent)
                    .ok_or_else(|| E::invalid_value(serde::de::Unexpected::Signed(v), &self))
            }

            fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<Self::Value, E> {
                match v.trim().to_ascii_lowercase().as_str() {
                    "s90" | "90" | "90%" => Ok(UiScale::S90),
                    "s100" | "100" | "100%" => Ok(UiScale::S100),
                    "s110" | "110" | "110%" => Ok(UiScale::S110),
                    "s120" | "120" | "120%" => Ok(UiScale::S120),
                    "s130" | "130" | "130%" => Ok(UiScale::S130),
                    _ => Err(E::invalid_value(serde::de::Unexpected::Str(v), &self)),
                }
            }
        }

        deserializer.deserialize_any(UiScaleVisitor)
    }
}

pub const RADIUS_SM: f32 = 4.0;
pub const RADIUS_MD: f32 = 7.0;
pub const RADIUS_POPOVER: f32 = 8.0;
pub const RADIUS_TAB: f32 = 9.0;
pub const RADIUS_LG: f32 = 11.0;
pub const SUB_STRIP_HEIGHT: f32 = 34.0;
pub const MODAL_HEADER_HEIGHT: f32 = 44.0;
pub const MODAL_FOOTER_HEIGHT: f32 = 46.0;
pub const MODAL_SM_WIDTH: f32 = 420.0;
pub const MODAL_MD_WIDTH: f32 = 560.0;
pub const MODAL_LG_WIDTH: f32 = 760.0;
pub const EXPLORER_DEFAULT_WIDTH: f32 = 268.0;
pub const EXPLORER_MIN_WIDTH: f32 = 180.0;
pub const EXPLORER_MAX_WIDTH: f32 = 480.0;
pub const TAB_ROW_HEIGHT: f32 = 46.0;
pub const TAB_HEIGHT: f32 = 35.0;
/// Side of the concave foot beside the active tab, which is also its slot's side padding.
pub const TAB_FOOT: f32 = 9.0;
pub const TAB_PAD_X: f32 = 11.0;
/// Tabs shrink (titles ellipsized) down to this width before the tab row starts to scroll.
/// Must leave readable room after icon, close button, status dot, padding, and active tab feet (~90px).
pub const TAB_MIN_WIDTH: f32 = 160.0;
/// Uniform target width for every non-renaming tab while the row has room.
pub const TAB_MAX_WIDTH: f32 = 200.0;
/// Space between tabs in the tab row.
pub const TAB_GAP: f32 = 4.0;
pub const TAB_RADIUS: f32 = RADIUS_TAB;
pub const PANE_HEADER_HEIGHT: f32 = 32.0;
pub const PANE_FOOTER_HEIGHT: f32 = 26.0;
pub const STATUS_BAR_HEIGHT: f32 = 28.0;
pub const SIDEBAR_HEADER_HEIGHT: f32 = 46.0;
pub const SIDEBAR_FOOTER_HEIGHT: f32 = 32.0;
pub const ROW_HEIGHT: f32 = 30.0;
pub const SUB_ROW_HEIGHT: f32 = 26.0;
pub const MENU_ITEM_HEIGHT: f32 = 31.0;
pub const LIST_ROW_HEIGHT: f32 = 32.0;
pub const INPUT_HEIGHT: f32 = 32.0;
pub const INPUT_LARGE_HEIGHT: f32 = 36.0;
pub const COMPACT_HEIGHT: f32 = 22.0;
pub const CONTROL_HEIGHT: f32 = 28.0;
pub const DIALOG_BUTTON_HEIGHT: f32 = 32.0;
pub const ICON_BUTTON: f32 = 26.0;
pub const ICON_BUTTON_SM: f32 = 20.0;
pub const CARD_GAP: f32 = 8.0;
pub const RIGHT_DOCK_DEFAULT_WIDTH: f32 = 320.0;
pub const RIGHT_DOCK_MIN_WIDTH: f32 = 280.0;
pub const RIGHT_DOCK_MAX_WIDTH: f32 = 560.0;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GridMetrics {
    pub mono_px: f32,
    pub row_num_px: f32,
    pub row_height: f32,
    pub header_height: f32,
    pub cell_px: f32,
    pub char_px: f32,
    pub type_char_px: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GridDensity {
    #[default]
    Standard,
    Compact,
}

impl GridDensity {
    pub fn metrics(self, base_mono_px: f32, ui_scale: f32) -> GridMetrics {
        let base_mono_px = clamp_mono_font_size(base_mono_px);
        let ui_scale = if ui_scale.is_finite() && ui_scale > 0.0 {
            ui_scale
        } else {
            1.0
        };
        let mono_px = match self {
            Self::Standard => base_mono_px,
            Self::Compact => (base_mono_px - 1.0).max(11.0),
        };
        let row_num_px = (mono_px - 1.5).max(10.5);
        let row_height = match self {
            Self::Standard => (mono_px * 2.15).round().max(32.0),
            Self::Compact => (mono_px * 2.0).round().max(26.0),
        };
        let header_height = (12.5 * ui_scale * 2.3).round().max(30.0);
        let cell_px = self.cell_px();
        let char_px = mono_px * 0.61;
        let type_char_px = 11.0 * ui_scale * 0.56;
        GridMetrics {
            mono_px,
            row_num_px,
            row_height,
            header_height,
            cell_px,
            char_px,
            type_char_px,
        }
    }

    pub fn row_height(self) -> f32 {
        self.metrics(DEFAULT_MONO_FONT_SIZE, 1.0).row_height
    }

    pub fn mono_size(self) -> f32 {
        self.metrics(DEFAULT_MONO_FONT_SIZE, 1.0).mono_px
    }

    pub const fn cell_px(self) -> f32 {
        match self {
            Self::Standard => 10.0,
            Self::Compact => 8.0,
        }
    }

    pub const fn toggled(self) -> Self {
        match self {
            Self::Standard => Self::Compact,
            Self::Compact => Self::Standard,
        }
    }
}

/// Solid `0xRRGGBB` swatch colour for a conditional highlight [`HighlightColor`].
pub fn highlight_swatch_rgb(color: HighlightColor) -> u32 {
    match color {
        HighlightColor::Red => 0xef4444,
        HighlightColor::Amber => 0xf59e0b,
        HighlightColor::Green => 0x22c55e,
        HighlightColor::Blue => 0x3b82f6,
        HighlightColor::Purple => 0xa855f7,
        HighlightColor::Cyan => 0x06b6d4,
        HighlightColor::Pink => 0xec4899,
    }
}

/// Six semantic swatches assigned to connected ER Diagram clusters (reserving Red/Coral for selection).
pub const ER_CLUSTER_SWATCHES: [HighlightColor; 6] = [
    HighlightColor::Blue,
    HighlightColor::Green,
    HighlightColor::Purple,
    HighlightColor::Cyan,
    HighlightColor::Amber,
    HighlightColor::Pink,
];

/// Returns `(rgb, alpha)` calibrated so compositing the highlight tint over row surfaces
/// keeps WCAG AA (`>= 4.5`) text contrast in both dark and light themes.
pub fn highlight_tint(palette: &Palette, color: HighlightColor) -> (u32, f32) {
    let rgb = highlight_swatch_rgb(color);
    let mut pct = if palette.is_dark() { 15u32 } else { 11u32 };
    while pct > 6 {
        let alpha = pct as f32 / 100.0;
        let bg_ok = contrast(palette.text, blend_rgb(rgb, palette.bg, alpha)) >= 4.5;
        let zebra_ok = contrast(palette.text, blend_rgb(rgb, palette.zebra, alpha)) >= 4.5;
        if bg_ok && zebra_ok {
            return (rgb, alpha);
        }
        pct -= 1;
    }
    (rgb, 0.06)
}

/// Backdrop behind the floating cards: `bg` darkened toward black (30% dark, 5% light).
pub fn canvas_color(p: &Palette) -> u32 {
    blend_rgb(0x000000, p.bg, if p.is_dark() { 0.30 } else { 0.05 })
}

/// Fill of sidebar inputs and the header search field, a box that stands out from the sidebar
/// without a border (muted text keeps AA). Dark: text at 7% over the canvas. Light: the card
/// surface at 60% over the canvas.
pub fn field_fill(p: &Palette) -> u32 {
    if p.is_dark() {
        blend_rgb(p.text, canvas_color(p), 0.07)
    } else {
        blend_rgb(p.bg, canvas_color(p), 0.6)
    }
}

/// Hover fill of the header search field. Dark: text at 10% over the canvas. Light: the card
/// surface at 90% over the canvas.
pub fn field_hover_fill(p: &Palette) -> u32 {
    if p.is_dark() {
        blend_rgb(p.text, canvas_color(p), 0.10)
    } else {
        blend_rgb(p.bg, canvas_color(p), 0.9)
    }
}

/// Settings dialog and nav fill: a step lighter than `bg` in dark themes, `bg` in light ones.
pub fn dialog_fill(p: &Palette) -> u32 {
    if p.is_dark() {
        blend_rgb(0xffffff, p.bg, 0.06)
    } else {
        p.bg
    }
}

/// Fill of buttons, steppers, selects, the active nav item and the active segment in Settings.
pub fn control_fill(p: &Palette) -> u32 {
    if p.is_dark() {
        blend_rgb(0xffffff, p.bg, 0.09)
    } else {
        blend_rgb(0x000000, p.bg, 0.035)
    }
}

/// Hover fill on the Settings dialog, eased off until muted text keeps AA (4.5:1) on it.
pub fn dialog_hover(p: &Palette) -> u32 {
    let (mut dark, mut light) = (0.055_f32, 0.047_f32);
    let mut fill = dialog_tint(p, dark, light);
    while contrast(p.muted, fill) < 4.5 && dark > 0.02 {
        dark -= 0.005;
        light -= 0.005;
        fill = dialog_tint(p, dark, light);
    }
    fill
}

/// Card, divider and dialog borders in Settings.
pub fn dialog_border(p: &Palette) -> u32 {
    dialog_tint(p, 0.094, 0.09)
}

/// White at `dark` (dark themes) or black at `light` (light themes) over `dialog_fill`.
fn dialog_tint(p: &Palette, dark: f32, light: f32) -> u32 {
    if p.is_dark() {
        blend_rgb(0xffffff, dialog_fill(p), dark)
    } else {
        blend_rgb(0x000000, dialog_fill(p), light)
    }
}

/// Composite `fg` at `alpha` (`0.0..=1.0`) over opaque `bg` (`0xRRGGBB`).
pub fn blend_rgb(fg: u32, bg: u32, alpha: f32) -> u32 {
    let alpha = alpha.clamp(0.0, 1.0);
    let ch = |shift: u32| {
        let f = ((fg >> shift) & 0xff) as f32;
        let b = ((bg >> shift) & 0xff) as f32;
        ((f * alpha + b * (1.0 - alpha)).round().clamp(0.0, 255.0) as u32) << shift
    };
    ch(16) | ch(8) | ch(0)
}

/// WCAG relative luminance for an `0xRRGGBB` colour (`0.0..=1.0`).
pub fn luminance(c: u32) -> f32 {
    let lin = |shift: u32| {
        let v = ((c >> shift) & 0xff) as f32 / 255.0;
        if v <= 0.03928 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * lin(16) + 0.7152 * lin(8) + 0.0722 * lin(0)
}

/// WCAG contrast ratio between two `0xRRGGBB` colours (order-independent).
pub fn contrast(fg: u32, bg: u32) -> f32 {
    let (a, b) = (luminance(fg), luminance(bg));
    let (hi, lo) = if a > b { (a, b) } else { (b, a) };
    (hi + 0.05) / (lo + 0.05)
}

#[cfg(test)]
mod tests {
    use crate::grid_filter::HighlightColor;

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

    #[test]
    fn highlight_tints_keep_aa_text_contrast_in_dark_and_light() {
        for (name, p) in [("dark", DARK), ("light", LIGHT)] {
            for color in ALL_HIGHLIGHT_COLORS {
                let (rgb, alpha) = highlight_tint(&p, color);
                for (surface_name, surface) in [("bg", p.bg), ("zebra", p.zebra)] {
                    let blended = blend_rgb(rgb, surface, alpha);
                    let r = contrast(p.text, blended);
                    assert!(
                        r >= 4.5,
                        "{name} {color:?} over {surface_name} ({blended:06x}): contrast {r:.2} < 4.5"
                    );
                }
            }
        }
    }

    #[test]
    fn highlight_tint_steps_alpha_down_for_warm_light_surfaces() {
        let warm_light = Palette {
            bg: 0xfdf6e3,
            zebra: 0xf5eedc,
            text: 0x53686f,
            ..LIGHT
        };
        let (rgb, alpha) = highlight_tint(&warm_light, HighlightColor::Red);
        assert!(alpha < 0.11, "expected stepped-down alpha, got {alpha}");
        assert!(alpha >= 0.06);
        assert!(contrast(warm_light.text, blend_rgb(rgb, warm_light.bg, alpha)) >= 4.5);
        assert!(contrast(warm_light.text, blend_rgb(rgb, warm_light.zebra, alpha)) >= 4.5);
    }
}
