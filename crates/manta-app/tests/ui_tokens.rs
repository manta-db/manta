use manta_app::ui::tokens::{DARK, LIGHT, contrast, env_color};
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
        for s in [p.panel, p.sidebar, p.sidebar2, p.bg] {
            let r = contrast(p.muted, s);
            assert!(r >= 4.5, "{name} muted on {s:06x}: {r}");
        }
        let r = contrast(0xffffff, p.accent_fill);
        assert!(r >= 4.5, "{name} on_accent/accent_fill: {r}");
        let r = contrast(0x1d1d1f, 0xe48e00);
        assert!(r >= 4.5, "mysql badge: {r}");
        let r = contrast(p.danger, p.panel);
        assert!(r >= 4.5, "{name} danger: {r}");
        let r = contrast(p.staged_text, p.panel);
        assert!(r >= 4.5, "{name} staged_text: {r}");
    }
}
