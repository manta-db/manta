use manta_app::ui::chrome::env_label;
use manta_app::ui::components::{badge_inner_px, badge_letters_px};
use manta_core::connection::EnvTag;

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
