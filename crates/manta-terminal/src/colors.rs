//! ANSI / 256-color / true-color palette resolution to RGB.
//!
//! Ported from `gpui-terminal` 0.1.0 (`src/colors.rs`, Leonard Seibold,
//! https://github.com/zortax/gpui-terminal, MIT OR Apache-2.0): same default palette, 6x6x6 cube
//! and grayscale ramp, and the same named-color fallbacks. Adapted to produce `[u8; 3]` so
//! snapshots stay independent of GPUI.

use alacritty_terminal::term::color::Colors;
use alacritty_terminal::vte::ansi::{Color, NamedColor, Rgb};

/// Default colors and the 16 standard ANSI colors (normal, then bright) of one theme.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TerminalPalette {
    pub fg: [u8; 3],
    pub bg: [u8; 3],
    pub cursor: [u8; 3],
    pub ansi: [[u8; 3]; 16],
}

/// Dark theme; `bg` is the app's dark `terminal_bg`.
pub const TERMINAL_DARK: TerminalPalette = TerminalPalette {
    fg: [0xd4, 0xd4, 0xd4],
    bg: [0x18, 0x18, 0x1a],
    cursor: [0xff, 0xff, 0xff],
    ansi: [
        [0x00, 0x00, 0x00], // Black
        [0xcc, 0x00, 0x00], // Red
        [0x4e, 0x9a, 0x06], // Green
        [0xc4, 0xa0, 0x00], // Yellow
        [0x3b, 0x6f, 0xb6], // Blue
        [0x86, 0x60, 0x8c], // Magenta
        [0x06, 0x98, 0x9a], // Cyan
        [0xd3, 0xd7, 0xcf], // White
        [0x55, 0x57, 0x53], // Bright Black
        [0xef, 0x29, 0x29], // Bright Red
        [0x8a, 0xe2, 0x34], // Bright Green
        [0xfc, 0xe9, 0x4f], // Bright Yellow
        [0x72, 0x9f, 0xcf], // Bright Blue
        [0xad, 0x7f, 0xa8], // Bright Magenta
        [0x34, 0xe2, 0xe2], // Bright Cyan
        [0xee, 0xee, 0xec], // Bright White
    ],
};

/// Light theme; `bg` is the app's light `terminal_bg`. ANSI 1-6 and 9-14 are at least 3:1 on it.
pub const TERMINAL_LIGHT: TerminalPalette = TerminalPalette {
    fg: [0x1d, 0x1d, 0x1f],
    bg: [0xfb, 0xfb, 0xfc],
    cursor: [0x1d, 0x1d, 0x1f],
    ansi: [
        [0x1d, 0x1d, 0x1f], // Black
        [0xc4, 0x37, 0x2b], // Red
        [0x2d, 0x7a, 0x2d], // Green
        [0x8f, 0x6a, 0x00], // Yellow
        [0x2f, 0x5f, 0xd0], // Blue
        [0x9b, 0x3f, 0xb0], // Magenta
        [0x0b, 0x72, 0x85], // Cyan
        [0x7a, 0x7a, 0x82], // White
        [0x5c, 0x5c, 0x63], // Bright Black
        [0xd6, 0x36, 0x2a], // Bright Red
        [0x2e, 0x7d, 0x32], // Bright Green
        [0x94, 0x66, 0x00], // Bright Yellow
        [0x2b, 0x59, 0xc3], // Bright Blue
        [0x93, 0x33, 0xaa], // Bright Magenta
        [0x08, 0x7a, 0x8f], // Bright Cyan
        [0x6b, 0x6b, 0x73], // Bright White
    ],
};

fn rgb(c: Rgb) -> [u8; 3] {
    [c.r, c.g, c.b]
}

/// Default for a 256-color index: ANSI 0-15, 6x6x6 cube 16-231, grayscale 232-255.
fn indexed(i: u8, palette: &TerminalPalette) -> [u8; 3] {
    match i {
        0..=15 => palette.ansi[i as usize],
        16..=231 => {
            let i = i - 16;
            let level = |v: u8| if v == 0 { 0 } else { 55 + v * 40 };
            [level(i / 36), level((i / 6) % 6), level(i % 6)]
        }
        _ => {
            let gray = 8 + (i - 232) * 10;
            [gray, gray, gray]
        }
    }
}

/// Fades a color toward the background (SGR 2 "dim" and the `Dim*` named colors), so dim text
/// is less prominent than normal text on light and dark backgrounds alike.
pub fn dim(c: [u8; 3], bg: [u8; 3]) -> [u8; 3] {
    [0, 1, 2].map(|i| ((c[i] as u16 * 2 + bg[i] as u16) / 3) as u8)
}

fn brighten(c: [u8; 3]) -> [u8; 3] {
    c.map(|v| (v as u16 * 6 / 5).min(255) as u8)
}

/// Resolves a cell color, honouring palette overrides set by the program (OSC 4/10/11).
pub fn resolve(color: Color, colors: &Colors, palette: &TerminalPalette) -> [u8; 3] {
    match color {
        Color::Spec(c) => rgb(c),
        Color::Indexed(i) => colors[i as usize]
            .map(rgb)
            .unwrap_or_else(|| indexed(i, palette)),
        Color::Named(named) => colors[named]
            .map(rgb)
            .unwrap_or_else(|| named_default(named, palette)),
    }
}

fn named_default(named: NamedColor, palette: &TerminalPalette) -> [u8; 3] {
    let idx = named as usize;
    if idx < 16 {
        return palette.ansi[idx];
    }
    match named {
        NamedColor::Foreground => palette.fg,
        NamedColor::Background => palette.bg,
        NamedColor::Cursor => palette.cursor,
        NamedColor::DimForeground => dim(palette.fg, palette.bg),
        NamedColor::BrightForeground => brighten(palette.fg),
        NamedColor::DimBlack => dim(palette.ansi[0], palette.bg),
        NamedColor::DimRed => dim(palette.ansi[1], palette.bg),
        NamedColor::DimGreen => dim(palette.ansi[2], palette.bg),
        NamedColor::DimYellow => dim(palette.ansi[3], palette.bg),
        NamedColor::DimBlue => dim(palette.ansi[4], palette.bg),
        NamedColor::DimMagenta => dim(palette.ansi[5], palette.bg),
        NamedColor::DimCyan => dim(palette.ansi[6], palette.bg),
        NamedColor::DimWhite => dim(palette.ansi[7], palette.bg),
        _ => palette.fg,
    }
}

/// Default color for an OSC 4/10/11/12 query index (0-255 indexed, 256 fg, 257 bg, 258 cursor).
pub(crate) fn query_default(index: usize, palette: &TerminalPalette) -> Rgb {
    let [r, g, b] = match index {
        0..=255 => indexed(index as u8, palette),
        256 => palette.fg,
        257 => palette.bg,
        258 => palette.cursor,
        _ => palette.fg,
    };
    Rgb { r, g, b }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cube_and_grayscale_match_xterm() {
        assert_eq!(indexed(16, &TERMINAL_DARK), [0, 0, 0]);
        assert_eq!(indexed(196, &TERMINAL_DARK), [255, 0, 0]);
        assert_eq!(indexed(231, &TERMINAL_DARK), [255, 255, 255]);
        assert_eq!(indexed(232, &TERMINAL_DARK), [8, 8, 8]);
        assert_eq!(indexed(255, &TERMINAL_DARK), [238, 238, 238]);
    }
}
