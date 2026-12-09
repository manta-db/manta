//! Manta's menu: popup, context and dropdown menus. Ported from gpui-component 0.11.0
//! (`src/menu/{popup_menu.rs, menu_item.rs, context_menu.rs, dropdown_menu.rs}`), licensed
//! under Apache-2.0. Behaviour is the library's; sizes are herdr's, and highlight stepping
//! and placement come from the GPUI-free [`nav`].

mod context;
mod dropdown;
mod item;
pub mod nav;
mod popup;

use gpui_kit::{App, KeyBinding};

pub use context::{ContextMenu, ContextMenuExt};
pub use dropdown::{DropdownMenuExt, DropdownMenuPopover};
pub use item::MenuItem;
pub use popup::Menu;

/// The key context every open menu sets.
pub const CONTEXT: &str = "MantaMenu";

gpui_kit::actions!(
    manta_menu,
    [
        /// Activates the highlighted item (Enter).
        Confirm,
        /// Closes the menu and its parents (Escape).
        Cancel,
        /// Highlights the previous item (Up).
        SelectUp,
        /// Highlights the next item (Down).
        SelectDown,
        /// Highlights the first item (Home).
        SelectFirst,
        /// Highlights the last item (End).
        SelectLast,
        /// Closes a submenu opened to the right, or opens one to the left (Left).
        SelectLeft,
        /// Opens the highlighted submenu (Right).
        SelectRight,
    ]
);

/// Binds the menu keys under [`CONTEXT`]; call once at startup, before
/// `ui::shortcuts::bind_keys` records the baseline bindings.
pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("enter", Confirm, Some(CONTEXT)),
        KeyBinding::new("escape", Cancel, Some(CONTEXT)),
        KeyBinding::new("up", SelectUp, Some(CONTEXT)),
        KeyBinding::new("down", SelectDown, Some(CONTEXT)),
        KeyBinding::new("home", SelectFirst, Some(CONTEXT)),
        KeyBinding::new("end", SelectLast, Some(CONTEXT)),
        KeyBinding::new("left", SelectLeft, Some(CONTEXT)),
        KeyBinding::new("right", SelectRight, Some(CONTEXT)),
    ]);
}
