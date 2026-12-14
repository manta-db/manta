use gpui_kit::Tiling;
use manta_app::ui::window_chrome::{
    ChromeLayout, ChromeOs, CornerRadii, WINDOW_RADIUS, chrome_layout, needs_traffic_light_inset,
};

const ROUND: CornerRadii = CornerRadii::all(WINDOW_RADIUS);
const SQUARE: CornerRadii = CornerRadii::all(0.);

#[test]
fn linux_client_floating_window_draws_controls_and_round_corners() {
    let got = chrome_layout(ChromeOs::Linux, false, false, Tiling::default());
    assert_eq!(
        got,
        ChromeLayout {
            show_controls: true,
            corners: ROUND
        }
    );
    assert_eq!(WINDOW_RADIUS, 10.);
}

#[test]
fn maximized_or_fully_tiled_window_is_square() {
    for (maximized, tiling) in [(true, Tiling::default()), (false, Tiling::tiled())] {
        let got = chrome_layout(ChromeOs::Linux, false, maximized, tiling);
        assert!(got.show_controls);
        assert_eq!(got.corners, SQUARE);
    }
}

#[test]
fn half_tiled_window_rounds_only_free_corners() {
    let left_half = Tiling {
        top: true,
        bottom: true,
        left: true,
        right: false,
    };
    let got = chrome_layout(ChromeOs::Linux, false, false, left_half);
    assert_eq!(got.corners, SQUARE);
    let snapped_top = Tiling {
        top: true,
        ..Tiling::default()
    };
    let got = chrome_layout(ChromeOs::Linux, false, false, snapped_top);
    assert_eq!(
        got.corners,
        CornerRadii {
            top_left: 0.,
            top_right: 0.,
            bottom_left: WINDOW_RADIUS,
            bottom_right: WINDOW_RADIUS,
        }
    );
}

#[test]
fn server_decorations_hide_our_controls() {
    let got = chrome_layout(ChromeOs::Linux, true, false, Tiling::default());
    assert_eq!(
        got,
        ChromeLayout {
            show_controls: false,
            corners: SQUARE
        }
    );
}

#[test]
fn macos_keeps_native_traffic_lights_and_windows_draws_controls() {
    let mac = chrome_layout(ChromeOs::MacOs, false, false, Tiling::default());
    assert!(!mac.show_controls);
    assert_eq!(mac.corners, SQUARE);
    let win = chrome_layout(ChromeOs::Windows, true, false, Tiling::default());
    assert!(win.show_controls);
    assert_eq!(win.corners, SQUARE);
}

#[test]
fn macos_traffic_light_inset_only_applies_outside_fullscreen() {
    assert!(needs_traffic_light_inset(ChromeOs::MacOs, false));
    assert!(!needs_traffic_light_inset(ChromeOs::MacOs, true));
    assert!(!needs_traffic_light_inset(ChromeOs::Linux, false));
    assert!(!needs_traffic_light_inset(ChromeOs::Windows, false));
}
