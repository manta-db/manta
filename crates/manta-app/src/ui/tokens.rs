//! Design tokens (spec §5.1). Colours are `0xRRGGBB`.

use manta_core::connection::EnvTag;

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
    staged_text: 0xb4532f,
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

fn luminance(c: u32) -> f32 {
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
