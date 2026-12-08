//! UI foundation. `tokens`, `prefs` and `palette_search` are GPUI-free; `theme_runtime`,
//! `assets`, `brand`, `chrome` and `components` wire them into GPUI; `shortcuts` holds the
//! key bindings; `window_chrome` decides the merged title bar's controls and corners.

pub mod assets;
pub mod brand;
pub mod chrome;
pub mod components;
pub mod palette_search;
pub mod prefs;
pub mod shortcuts;
pub mod theme_catalog;
pub mod theme_runtime;
pub mod tokens;
pub mod window_chrome;
