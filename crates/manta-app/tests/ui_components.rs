use gpui_kit::assets::IconName;
use manta_app::ui::chrome::{access_mode_label, env_label};
use manta_app::ui::components::{
    COUNT_CHIP_ALPHA, access_pill_colors, badge_inner_px, badge_letters_px, composite,
    outline_button,
};
use manta_app::ui::tokens::{DARK, LIGHT, contrast};
use manta_core::connection::{AccessMode, EnvTag};

#[test]
fn env_label_texts() {
    assert_eq!(env_label(EnvTag::Local), "local");
    assert_eq!(env_label(EnvTag::Staging), "staging");
    assert_eq!(env_label(EnvTag::Prod), "prod");
}

#[test]
fn badge_metrics_fit_inside_chip() {
    for size in [14.0, 18.0, 24.0, 32.0] {
        let inner = badge_inner_px(size);
        assert!(inner < size && inner >= size * 0.7, "{size}: {inner}");
        assert!(badge_letters_px(size) <= size, "{size}");
    }
    assert_eq!(badge_inner_px(18.0), 14.0);
    assert_eq!(badge_letters_px(18.0), 9.0);
}

#[test]
fn count_chip_meets_aa_on_every_surface() {
    for (name, p) in [("dark", &DARK), ("light", &LIGHT)] {
        for (surface, base) in [
            ("panel", p.panel),
            ("sidebar", p.sidebar),
            ("sidebar2", p.sidebar2),
        ] {
            let chip = composite(p.muted, COUNT_CHIP_ALPHA, base);
            let r = contrast(p.text, chip);
            assert!(r >= 4.5, "{name}/{surface}: {r}");
        }
    }
}

const MODES: [AccessMode; 3] = [
    AccessMode::ReadOnly,
    AccessMode::ApprovalRequired,
    AccessMode::AutoApprove,
];

#[test]
fn access_mode_labels() {
    let labels: Vec<_> = MODES.iter().map(|m| access_mode_label(*m)).collect();
    assert_eq!(labels, ["read-only", "approval required", "auto-approve"]);
}

#[test]
fn access_pill_meets_aa() {
    for (name, p) in [("dark", &DARK), ("light", &LIGHT)] {
        for mode in MODES {
            let (fg, bg) = access_pill_colors(mode, p);
            let r = contrast(fg, bg);
            assert!(r >= 4.5, "{name}/{mode:?}: {r}");
        }
    }
}

#[test]
fn kind_pill_meets_aa() {
    use manta_app::ui::components::kind_pill_colors;
    use manta_core::classifier::StatementKind;
    for (name, p) in [("dark", &DARK), ("light", &LIGHT)] {
        for kind in [
            StatementKind::Read,
            StatementKind::Write,
            StatementKind::Ddl,
            StatementKind::SessionSwitch,
            StatementKind::Unknown,
        ] {
            let (fg, bg) = kind_pill_colors(kind, p);
            let r = contrast(fg, bg);
            assert!(r >= 4.5, "{name}/{kind:?}: {r}");
        }
        let (fg, _) = kind_pill_colors(StatementKind::Write, p);
        assert_eq!(fg, p.danger, "{name}: writes read as danger");
    }
}

#[test]
fn outline_button_constructs_with_and_without_icon() {
    let _ = outline_button("outline-plain", "Cancel", None);
    let _ = outline_button("outline-icon", "Export", Some(IconName::Download));
}
