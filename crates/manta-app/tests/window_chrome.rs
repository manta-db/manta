use gpui_kit::Tiling;
use manta_app::ui::window_chrome::{
    ChromeLayout, ChromeOs, CornerRadii, TitleBarBreadcrumb, WINDOW_RADIUS, chrome_layout,
    title_bar_breadcrumb,
};
use manta_core::connection::EnvTag;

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
fn breadcrumb_shows_only_when_explorer_collapsed_and_connected() {
    assert_eq!(
        title_bar_breadcrumb(false, Some("Prod DB"), Some("orders"), Some(EnvTag::Prod)),
        None
    );
    assert_eq!(title_bar_breadcrumb(true, None, None, None), None);
    assert_eq!(
        title_bar_breadcrumb(true, Some("   "), Some("orders"), Some(EnvTag::Prod)),
        None
    );
    assert_eq!(
        title_bar_breadcrumb(true, Some("Staging"), None, Some(EnvTag::Staging)),
        Some(TitleBarBreadcrumb {
            connection_name: "Staging".into(),
            database: None,
            env_tag: EnvTag::Staging,
        })
    );
    let connected_only =
        title_bar_breadcrumb(true, Some("Staging"), None, Some(EnvTag::Staging)).unwrap();
    assert_eq!(connected_only.label(), "Staging");
    assert_eq!(connected_only.env_tag, EnvTag::Staging);

    let with_db =
        title_bar_breadcrumb(true, Some("Prod DB"), Some("orders"), Some(EnvTag::Prod)).unwrap();
    assert_eq!(with_db.label(), "Prod DB / orders");
    assert_eq!(with_db.env_tag, EnvTag::Prod);
}
