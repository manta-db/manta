use manta_app::ui::tokens::{
    DARK, EXPLORER_DEFAULT_WIDTH, EXPLORER_MAX_WIDTH, EXPLORER_MIN_WIDTH, GridDensity, LIGHT,
    MODAL_FOOTER_HEIGHT, MODAL_HEADER_HEIGHT, MODAL_LG_WIDTH, MODAL_MD_WIDTH, MODAL_SM_WIDTH,
    RIGHT_DOCK_DEFAULT_WIDTH, RIGHT_DOCK_MAX_WIDTH, RIGHT_DOCK_MIN_WIDTH, STATUS_FOOTER_HEIGHT,
    SUB_STRIP_HEIGHT, TAB_STRIP_HEIGHT, TITLE_BAR_HEIGHT, VIEW_TOOLBAR_HEIGHT, contrast, env_color,
};
use manta_core::connection::EnvTag;

#[test]
fn tokens_match_spec() {
    assert_eq!(DARK.bg, 0x161618);
    assert_eq!(DARK.accent, 0xd97757);
    assert_eq!(DARK.accent_fill, 0xb4532f);
    assert_eq!(LIGHT.panel, 0xffffff);
    assert_eq!(LIGHT.accent_fill, 0xa94f2c);
    assert_eq!(env_color(EnvTag::Local), 0x22c55e);
    assert_eq!(env_color(EnvTag::Staging), 0xf59e0b);
    assert_eq!(env_color(EnvTag::Prod), 0xef4444);
}

#[test]
fn text_pairs_meet_aa() {
    for (name, p) in [("dark", DARK), ("light", LIGHT)] {
        let surfaces = [
            p.bg, p.sidebar, p.sidebar2, p.panel, p.tabbar, p.selected, p.hover, p.zebra, p.thead,
            p.popover,
        ];
        for s in surfaces {
            let r = contrast(p.text, s);
            assert!(r >= 4.5, "{name} text on {s:06x}: {r}");
        }
        // Secondary and status text sits on every surface (rows, headers, popovers,
        // selected/hovered rows), so each must pass on all of them.
        for (fg_name, fg) in [
            ("muted", p.muted),
            ("success", p.success),
            ("warning", p.warning),
            ("danger", p.danger),
        ] {
            for s in surfaces {
                let r = contrast(fg, s);
                assert!(r >= 4.5, "{name} {fg_name} on {s:06x}: {r}");
            }
        }
        // Staged cells: normal text on the accent tint over every row fill (plain, zebra,
        // hovered, selected) and over the row-detail panel (`sidebar`).
        for s in [p.panel, p.zebra, p.hover, p.selected, p.sidebar] {
            let tint = blend(p.staged, s, p.staged_bg_alpha);
            let r = contrast(p.text, tint);
            assert!(r >= 4.5, "{name} text on staged tint {tint:06x}: {r}");
        }
        let r = contrast(p.on_accent, p.accent_fill);
        assert!(r >= 4.5, "{name} on_accent/accent_fill: {r}");
        let r = contrast(0x1d1d1f, 0xe48e00);
        assert!(r >= 4.5, "mysql badge: {r}");
        let r = contrast(p.danger, p.panel);
        assert!(r >= 4.5, "{name} danger: {r}");
        for (surf_name, surf) in [("panel", p.panel), ("tabbar", p.tabbar)] {
            let r = contrast(p.staged_text, surf);
            assert!(r >= 4.5, "{name} staged_text on {surf_name}: {r}");
        }
    }
}

#[test]
fn unified_chrome_surfaces_meet_wcag_aa() {
    for (name, p) in [("dark", DARK), ("light", LIGHT)] {
        let chrome_surfaces = [
            ("tabbar", p.tabbar),
            ("sidebar", p.sidebar),
            ("sidebar2", p.sidebar2),
            ("panel", p.panel),
            ("thead", p.thead),
            ("popover", p.popover),
        ];
        for (surf_name, surface) in chrome_surfaces {
            let text_ratio = contrast(p.text, surface);
            assert!(
                text_ratio >= 4.5,
                "{name} text on {surf_name} ({surface:06x}): {text_ratio:.2}"
            );
            let muted_ratio = contrast(p.muted, surface);
            assert!(
                muted_ratio >= 4.5,
                "{name} muted on {surf_name} ({surface:06x}): {muted_ratio:.2}"
            );
        }
        for (surf_name, surface) in [("panel", p.panel), ("tabbar", p.tabbar)] {
            let staged_ratio = contrast(p.staged_text, surface);
            assert!(
                staged_ratio >= 4.5,
                "{name} staged_text on {surf_name} ({surface:06x}): {staged_ratio:.2}"
            );
        }
        let accent_ratio = contrast(p.on_accent, p.accent_fill);
        assert!(
            accent_ratio >= 4.5,
            "{name} on_accent on accent_fill: {accent_ratio:.2}"
        );
    }
}

#[test]
fn export_choice_marks_meet_non_text_contrast() {
    // The Export dialog's check boxes and radios sit on `popover`: their edge (`muted`
    // off, `accent` / `accent_fill` on) needs 3:1 there (the kit's `border` edge has 1.2:1).
    for (name, p) in [("dark", DARK), ("light", LIGHT)] {
        for (mark, c) in [
            ("muted", p.muted),
            ("accent", p.accent),
            ("accent_fill", p.accent_fill),
        ] {
            let r = contrast(c, p.popover);
            assert!(r >= 3.0, "{name} {mark} mark on popover: {r}");
        }
        let r = contrast(p.on_accent, p.accent_fill);
        assert!(r >= 3.0, "{name} check on accent_fill: {r}");
    }
}

#[test]
fn hover_differs_from_the_surfaces_it_lights() {
    // Connection rows sit on `sidebar` and inactive tabs on `tabbar`: hover must show there.
    for (name, p) in [("dark", DARK), ("light", LIGHT)] {
        assert_ne!(p.hover, p.sidebar, "{name}");
        assert_ne!(p.hover, p.tabbar, "{name}");
    }
}

#[test]
fn layout_dimension_tokens_match_spec() {
    assert_eq!(TITLE_BAR_HEIGHT, 36.0);
    assert_eq!(TAB_STRIP_HEIGHT, 34.0);
    assert_eq!(VIEW_TOOLBAR_HEIGHT, 36.0);
    assert_eq!(SUB_STRIP_HEIGHT, 32.0);
    assert_eq!(STATUS_FOOTER_HEIGHT, 28.0);
    assert_eq!(MODAL_HEADER_HEIGHT, 40.0);
    assert_eq!(MODAL_FOOTER_HEIGHT, 44.0);
    assert_eq!(MODAL_SM_WIDTH, 420.0);
    assert_eq!(MODAL_MD_WIDTH, 560.0);
    assert_eq!(MODAL_LG_WIDTH, 760.0);
    assert_eq!(EXPLORER_DEFAULT_WIDTH, 250.0);
    assert_eq!(EXPLORER_MIN_WIDTH, 180.0);
    assert_eq!(EXPLORER_MAX_WIDTH, 400.0);
    assert_eq!(RIGHT_DOCK_DEFAULT_WIDTH, 360.0);
    assert_eq!(RIGHT_DOCK_MIN_WIDTH, 280.0);
    assert_eq!(RIGHT_DOCK_MAX_WIDTH, 560.0);
}

#[test]
fn grid_density_metrics_and_toggle() {
    assert_eq!(GridDensity::default(), GridDensity::Standard);
    assert_eq!(
        (
            GridDensity::Standard.row_height(),
            GridDensity::Standard.mono_size(),
            GridDensity::Standard.cell_px(),
        ),
        (28.0, 11.5, 10.0)
    );
    assert_eq!(
        (
            GridDensity::Compact.row_height(),
            GridDensity::Compact.mono_size(),
            GridDensity::Compact.cell_px(),
        ),
        (24.0, 11.0, 8.0)
    );
    assert_eq!(GridDensity::Standard.toggled(), GridDensity::Compact);
    assert_eq!(GridDensity::Compact.toggled(), GridDensity::Standard);
}

/// `fg` composited at `alpha` over the opaque `bg`.
fn blend(fg: u32, bg: u32, alpha: f32) -> u32 {
    let ch = |shift: u32| {
        let f = ((fg >> shift) & 0xff) as f32;
        let b = ((bg >> shift) & 0xff) as f32;
        ((f * alpha + b * (1.0 - alpha)).round() as u32) << shift
    };
    ch(16) | ch(8) | ch(0)
}
