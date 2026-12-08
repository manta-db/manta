//! UI foundation. `tokens`, `prefs`, `palette_search`, `theme_catalog`, `theme_store` and
//! `theme_vscode` are GPUI-free; `theme_runtime`, `assets`, `brand`, `chrome` and `components`
//! wire them into GPUI; `shortcuts` holds the key bindings; `window_chrome` decides the merged
//! title bar's controls and corners.

pub mod assets;
pub mod brand;
pub mod chrome;
pub mod components;
pub mod palette_search;
pub mod prefs;
pub mod shortcuts;
pub mod theme_catalog;
pub mod theme_runtime;
pub mod theme_store;
pub mod theme_vscode;
pub mod tokens;
pub mod window_chrome;
