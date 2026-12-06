//! Window chrome decisions for the merged title bar, kept free of a live window so they can
//! be unit-tested. The frame itself (shadow band, 1px border, resize hit areas) is drawn by
//! gpui-component's `window_border`, which its `Root` wraps around every window; its corners
//! use the theme's `window_radius`, set to [`WINDOW_RADIUS`].

use gpui_kit::Tiling;
use manta_core::connection::EnvTag;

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

/// What the title bar and the window surface draw. `server_decorations`: the window manager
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

/// Active connection/database breadcrumb shown in the TitleBar when Explorer is collapsed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TitleBarBreadcrumb {
    pub connection_name: String,
    pub database: Option<String>,
    pub env_tag: EnvTag,
}

impl TitleBarBreadcrumb {
    /// Formats `connection / database` (or just `connection` while no database is resolved).
    pub fn label(&self) -> String {
        match self.database.as_deref().filter(|db| !db.is_empty()) {
            Some(db) => format!("{} / {db}", self.connection_name),
            None => self.connection_name.clone(),
        }
    }
}

/// Computes the TitleBar breadcrumb iff Explorer is collapsed and a connection is selected.
pub fn title_bar_breadcrumb(
    explorer_collapsed: bool,
    connection_name: Option<&str>,
    database: Option<&str>,
    env_tag: Option<EnvTag>,
) -> Option<TitleBarBreadcrumb> {
    if !explorer_collapsed {
        return None;
    }
    let connection_name = connection_name?.trim();
    if connection_name.is_empty() {
        return None;
    }
    let env_tag = env_tag?;
    Some(TitleBarBreadcrumb {
        connection_name: connection_name.to_string(),
        database: database
            .map(str::trim)
            .filter(|db| !db.is_empty())
            .map(str::to_string),
        env_tag,
    })
}
