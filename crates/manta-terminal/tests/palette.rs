use alacritty_terminal::term::color::Colors;
use alacritty_terminal::vte::ansi::{Color, NamedColor};
use manta_terminal::colors::{TERMINAL_DARK, TERMINAL_LIGHT, TerminalPalette, dim, resolve};

fn luminance(c: [u8; 3]) -> f64 {
    let lin = |v: u8| {
        let v = v as f64 / 255.;
        if v <= 0.03928 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * lin(c[0]) + 0.7152 * lin(c[1]) + 0.0722 * lin(c[2])
}

fn contrast(a: [u8; 3], b: [u8; 3]) -> f64 {
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

fn assert_readable(p: &TerminalPalette) {
    assert!(contrast(p.fg, p.bg) >= 7., "fg {}", contrast(p.fg, p.bg));
    for i in (1..=6).chain(9..=14) {
        let ratio = contrast(p.ansi[i], p.bg);
        assert!(ratio >= 3., "ansi {i} is {ratio:.2}:1");
    }
}

#[test]
fn light_palette_readable() {
    assert_readable(&TERMINAL_LIGHT);
}

#[test]
fn dark_palette_readable() {
    assert_readable(&TERMINAL_DARK);
}

#[test]
fn dim_is_less_prominent_than_normal() {
    for p in [TERMINAL_DARK, TERMINAL_LIGHT] {
        assert!(contrast(dim(p.fg, p.bg), p.bg) < contrast(p.fg, p.bg));
    }
}

#[test]
fn resolve_uses_palette() {
    let colors = Colors::default();
    let custom = TerminalPalette {
        fg: [1, 2, 3],
        bg: [4, 5, 6],
        ..TERMINAL_LIGHT
    };
    assert_eq!(
        resolve(Color::Named(NamedColor::Foreground), &colors, &custom),
        [1, 2, 3]
    );
    assert_eq!(
        resolve(Color::Named(NamedColor::Background), &colors, &custom),
        [4, 5, 6]
    );
    assert_eq!(resolve(Color::Indexed(1), &colors, &custom), custom.ansi[1]);
    assert_eq!(
        resolve(Color::Named(NamedColor::Red), &colors, &custom),
        custom.ansi[1]
    );
}
