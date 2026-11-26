//! ANSI / 256-color / true-color palette resolution to RGB.
//!
//! Ported from `gpui-terminal` 0.1.0 (`src/colors.rs`, Leonard Seibold,
//! https://github.com/zortax/gpui-terminal, MIT OR Apache-2.0): same default palette, 6x6x6 cube
//! and grayscale ramp, and the same named-color fallbacks. Adapted to produce `[u8; 3]` so
//! snapshots stay independent of GPUI.

use alacritty_terminal::term::color::Colors;
use alacritty_terminal::vte::ansi::{Color, NamedColor, Rgb};

/// Default foreground (light gray).
pub const DEFAULT_FG: [u8; 3] = [0xd4, 0xd4, 0xd4];
/// Default background (dark gray).
pub const DEFAULT_BG: [u8; 3] = [0x1e, 0x1e, 0x1e];
/// Default cursor color.
pub const CURSOR: [u8; 3] = [0xff, 0xff, 0xff];

/// The 16 standard ANSI colors (normal, then bright).
const ANSI: [[u8; 3]; 16] = [
    [0x00, 0x00, 0x00], // Black
    [0xcc, 0x00, 0x00], // Red
    [0x4e, 0x9a, 0x06], // Green
    [0xc4, 0xa0, 0x00], // Yellow
    [0x34, 0x65, 0xa4], // Blue
    [0x75, 0x50, 0x7b], // Magenta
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
];

fn rgb(c: Rgb) -> [u8; 3] {
    [c.r, c.g, c.b]
}

/// Default for a 256-color index: ANSI 0-15, 6x6x6 cube 16-231, grayscale 232-255.
fn indexed(i: u8) -> [u8; 3] {
    match i {
        0..=15 => ANSI[i as usize],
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

/// Darkens a color (used for SGR 2 "dim" and the `Dim*` named colors).
pub fn dim(c: [u8; 3]) -> [u8; 3] {
    c.map(|v| (v as u16 * 2 / 3) as u8)
}

fn brighten(c: [u8; 3]) -> [u8; 3] {
    c.map(|v| (v as u16 * 6 / 5).min(255) as u8)
}

/// Resolves a cell color, honouring palette overrides set by the program (OSC 4/10/11).
pub fn resolve(color: Color, colors: &Colors) -> [u8; 3] {
    match color {
        Color::Spec(c) => rgb(c),
        Color::Indexed(i) => colors[i as usize].map(rgb).unwrap_or_else(|| indexed(i)),
        Color::Named(named) => colors[named]
            .map(rgb)
            .unwrap_or_else(|| named_default(named)),
    }
}

fn named_default(named: NamedColor) -> [u8; 3] {
    let idx = named as usize;
    if idx < 16 {
        return ANSI[idx];
    }
    match named {
        NamedColor::Foreground => DEFAULT_FG,
        NamedColor::Background => DEFAULT_BG,
        NamedColor::Cursor => CURSOR,
        NamedColor::DimForeground => dim(DEFAULT_FG),
        NamedColor::BrightForeground => brighten(DEFAULT_FG),
        NamedColor::DimBlack => dim(ANSI[0]),
        NamedColor::DimRed => dim(ANSI[1]),
        NamedColor::DimGreen => dim(ANSI[2]),
        NamedColor::DimYellow => dim(ANSI[3]),
        NamedColor::DimBlue => dim(ANSI[4]),
        NamedColor::DimMagenta => dim(ANSI[5]),
        NamedColor::DimCyan => dim(ANSI[6]),
        NamedColor::DimWhite => dim(ANSI[7]),
        _ => DEFAULT_FG,
    }
}

/// Default color for an OSC 4/10/11/12 query index (0-255 indexed, 256 fg, 257 bg, 258 cursor).
pub(crate) fn query_default(index: usize) -> Rgb {
    let [r, g, b] = match index {
        0..=255 => indexed(index as u8),
        256 => DEFAULT_FG,
        257 => DEFAULT_BG,
        258 => CURSOR,
        _ => DEFAULT_FG,
    };
    Rgb { r, g, b }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cube_and_grayscale_match_xterm() {
        assert_eq!(indexed(16), [0, 0, 0]);
        assert_eq!(indexed(196), [255, 0, 0]);
        assert_eq!(indexed(231), [255, 255, 255]);
        assert_eq!(indexed(232), [8, 8, 8]);
        assert_eq!(indexed(255), [238, 238, 238]);
    }
}
