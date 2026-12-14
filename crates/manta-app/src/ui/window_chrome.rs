//! Window chrome decisions (OS controls, corner rounding), kept free of a live window so they can
//! be unit-tested. The frame itself (shadow band, 1px border, resize hit areas) is drawn by
//! gpui-component's `window_border`, which its `Root` wraps around every window; its corners
//! use the theme's `window_radius`, set to [`WINDOW_RADIUS`].

use gpui_kit::Tiling;

/// Corner radius of a floating client-decorated window, in px.
pub const WINDOW_RADIUS: f32 = 10.;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChromeOs {
    Linux,
    Windows,
    MacOs,
    Other,
}

impl ChromeOs {
    pub const fn current() -> Self {
        if cfg!(target_os = "linux") {
            Self::Linux
        } else if cfg!(target_os = "windows") {
            Self::Windows
        } else if cfg!(target_os = "macos") {
            Self::MacOs
        } else {
            Self::Other
        }
    }
}

/// Per-corner radius in px.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CornerRadii {
    pub top_left: f32,
    pub top_right: f32,
    pub bottom_left: f32,
    pub bottom_right: f32,
}

impl CornerRadii {
    pub const fn all(r: f32) -> Self {
        Self {
            top_left: r,
            top_right: r,
            bottom_left: r,
            bottom_right: r,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ChromeLayout {
    /// Draw our minimize / maximize / close buttons.
    pub show_controls: bool,
    /// Rounding of the surfaces that touch the window's corners; matches the frame.
    pub corners: CornerRadii,
}

/// What the window chrome and the window surface draw. `server_decorations`: the window manager
/// draws the frame (X11 without a compositor, or a compositor that refused client mode), so
/// ours would be a second set of controls. macOS keeps its native traffic lights.
pub fn chrome_layout(
    os: ChromeOs,
    server_decorations: bool,
    maximized: bool,
    tiling: Tiling,
) -> ChromeLayout {
    let show_controls = match os {
        ChromeOs::Linux => !server_decorations,
        ChromeOs::Windows => true,
        ChromeOs::MacOs | ChromeOs::Other => false,
    };
    let corners = if os == ChromeOs::Linux && !server_decorations && !maximized {
        let r = |free: bool| if free { WINDOW_RADIUS } else { 0. };
        CornerRadii {
            top_left: r(!tiling.top && !tiling.left),
            top_right: r(!tiling.top && !tiling.right),
            bottom_left: r(!tiling.bottom && !tiling.left),
            bottom_right: r(!tiling.bottom && !tiling.right),
        }
    } else {
        CornerRadii::all(0.)
    };
    ChromeLayout {
        show_controls,
        corners,
    }
}

/// Whether macOS native traffic lights occupy the top-left of the window and need a horizontal
/// inset in the top row. In macOS native fullscreen the system moves them into the auto-hiding
/// menu bar, so reserving space leaves an empty gap on the left.
pub const fn needs_traffic_light_inset(os: ChromeOs, fullscreen: bool) -> bool {
    matches!(os, ChromeOs::MacOs) && !fullscreen
}
