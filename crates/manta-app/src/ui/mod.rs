//! UI foundation. `tokens` and `prefs` are GPUI-free; `theme_runtime`, `assets`,
//! `brand`, `chrome` and `components` wire them into GPUI; `window_chrome` decides
//! the merged title bar's controls and corners.

pub mod assets;
pub mod brand;
pub mod chrome;
pub mod components;
pub mod prefs;
pub mod theme_runtime;
pub mod tokens;
pub mod window_chrome;
