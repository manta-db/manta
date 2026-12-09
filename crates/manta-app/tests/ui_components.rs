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
        assert!(inner < size && inner >= size * 0.5, "{size}: {inner}");
        assert!(badge_letters_px(size) <= size, "{size}");
    }
    assert_eq!(badge_inner_px(18.0), 13.0);
    assert_eq!(badge_inner_px(26.0), 15.0);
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

use manta_app::ui::button::{ButtonSize, button_activates};

#[test]
fn button_metrics_match_herdr() {
    let m = |s: ButtonSize| {
        let m = s.metrics();
        (m.height, m.px, m.gap, m.text_px, m.icon_px, m.radius)
    };
    assert_eq!(m(ButtonSize::Compact), (22.0, 8.0, 5.0, 12.0, 13.0, 4.0));
    assert_eq!(m(ButtonSize::Regular), (28.0, 10.0, 6.0, 12.5, 14.0, 7.0));
    assert_eq!(m(ButtonSize::Dialog), (32.0, 14.0, 6.0, 12.0, 14.0, 8.0));
    assert_eq!(m(ButtonSize::Icon), (26.0, 0.0, 0.0, 0.0, 15.0, 7.0));
    assert_eq!(m(ButtonSize::IconSm), (20.0, 0.0, 0.0, 0.0, 14.0, 4.0));
}

#[test]
fn button_activation_keys() {
    assert!(button_activates("enter"));
    assert!(button_activates("space"));
    assert!(!button_activates("tab"));
    assert!(!button_activates("a"));
}

#[test]
fn manta_button_builder_chains() {
    use manta_app::ui::button::MantaButton;
    let _ = MantaButton::new("b-label")
        .label("Run")
        .icon(IconName::Play)
        .primary()
        .size(ButtonSize::Dialog)
        .selected(true)
        .loading(false)
        .tooltip("Run query")
        .on_click(|_, _, _| {});
    let _ = MantaButton::new("b-icon")
        .icon(IconName::X)
        .ghost()
        .size(ButtonSize::IconSm)
        .accessibility_label("Close")
        .tab_index(1)
        .tab_stop(false);
    let _ = MantaButton::new("b-outline")
        .label("Drop")
        .danger()
        .outline()
        .disabled(true);
    let _ = MantaButton::new("b-ok")
        .label("Saved")
        .success()
        .size(ButtonSize::Compact);
}

#[test]
fn input_and_switch_metrics_match_herdr() {
    use manta_app::ui::components::InputSize;
    use manta_app::ui::switch::SWITCH_METRICS;
    assert_eq!(InputSize::Regular.metrics(), (32.0, 10.0, 12.8, 7.0));
    assert_eq!(InputSize::Large.metrics(), (36.0, 10.0, 12.8, 9.0));
    assert_eq!(SWITCH_METRICS, (36.0, 20.0, 10.0, 16.0));
}

#[test]
fn manta_button_accepts_icon_size_and_content_gap() {
    use manta_app::ui::button::MantaButton;
    let b = MantaButton::new("b-footer")
        .label("Settings")
        .icon(IconName::Settings)
        .size(ButtonSize::Regular)
        .icon_size(15.0)
        .content_gap(9.0);
    assert!(std::mem::size_of_val(&b) > 0);
}
