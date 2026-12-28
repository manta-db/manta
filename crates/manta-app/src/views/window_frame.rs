//! Window frame pieces shared by the sidebar header, the tab row and the settings page: the
//! drag area that moves the window (double-click maximizes or restores, right-click opens the
//! window menu) and the minimize / maximize / close controls. The frame, its shadow and the
//! resize edges come from gpui-component's `window_border`, which its `Root` draws around the
//! window.

use manta_app::i18n::tr;
use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use manta_app::ui::theme_runtime::palette;
use manta_app::ui::components::tooltip_sized;
use manta_app::ui::chrome::ui_rem;
use manta_app::ui::tokens::{TAB_HEIGHT, TAB_ROW_HEIGHT, contrast};
use manta_app::ui::window_chrome::{ChromeLayout, ChromeOs, chrome_layout};

const IS_MACOS: bool = cfg!(target_os = "macos");
const IS_WINDOWS: bool = cfg!(target_os = "windows");
/// Room for the macOS traffic lights at the left of the top row.
pub const TRAFFIC_LIGHTS_WIDTH: f32 = 80.;

/// What the window chrome draws right now (decorations, maximized and tiled state).
pub fn chrome(window: &Window) -> ChromeLayout {
    let (server, tiling) = match window.window_decorations() {
        Decorations::Server => (true, Tiling::default()),
        Decorations::Client { tiling } => (false, tiling),
    };
    chrome_layout(ChromeOs::current(), server, window.is_maximized(), tiling)
}

/// Whether macOS native traffic lights currently occupy the top-left of `window`.
pub fn needs_traffic_light_inset(window: &Window) -> bool {
    manta_app::ui::window_chrome::needs_traffic_light_inset(
        ChromeOs::current(),
        window.is_fullscreen(),
    )
}

/// Whether a left press on a drag region may still turn into a window move.
struct DragArmed(bool);

/// An area that moves the window: a press that then moves starts a window move, a double-click
/// maximizes or restores, and a right-click opens the window menu (client decorations). Children
/// that prevent the default on press (buttons, tabs) keep their clicks.
pub fn drag_region(id: impl Into<ElementId>, window: &mut Window, cx: &mut App) -> Stateful<Div> {
    let id = id.into();
    let drag = window.use_keyed_state(id.clone(), cx, |_, _| DragArmed(false));
    div()
        .id(id)
        .when(IS_WINDOWS, |d| {
            d.window_control_area(WindowControlArea::Drag)
        })
        .on_mouse_down(MouseButton::Left, {
            let drag = drag.clone();
            move |event, window, cx| {
                // Buttons and the search field prevent the default: their press is a click.
                let on_bar = !window.default_prevented();
                // A press on the bar (a drag, a double-click) leaves keyboard focus where it is:
                // otherwise the shell root behind takes it and the next keys miss the terminal.
                window.prevent_default();
                // Only the second click zooms; a third would undo it.
                let double = on_bar && event.click_count == 2;
                drag.update(cx, |d, _| d.0 = on_bar && !double);
                if double {
                    if IS_MACOS {
                        window.titlebar_double_click();
                    } else {
                        window.zoom_window();
                    }
                }
            }
        })
        .on_mouse_down(MouseButton::Right, |event, window, _| {
            if !window.default_prevented()
                && matches!(window.window_decorations(), Decorations::Client { .. })
            {
                window.show_window_menu(event.position);
            }
        })
        .on_mouse_up(MouseButton::Left, {
            let drag = drag.clone();
            move |_, _, cx| drag.update(cx, |d, _| d.0 = false)
        })
        .on_mouse_move(move |event, window, cx| {
            if !drag.read(cx).0 {
                return;
            }
            drag.update(cx, |d, _| d.0 = false);
            // Moving only once the pointer moves keeps double-clicks working.
            if event.pressed_button == Some(MouseButton::Left) {
                window.start_window_move();
            }
        })
}

/// Minimize, maximize/restore and close, full height, at the top row's right edge.
pub fn window_controls(chrome: ChromeLayout, window: &Window, cx: &App) -> Div {
    let p = palette(cx);
    let supported = window.window_controls();
    let maximized = window.is_maximized();
    let control = |id: &'static str,
                   icon: IconName,
                   tip: &'static str,
                   area: WindowControlArea,
                   close: bool,
                   action: fn(&mut Window)| {
        let (hover_bg, hover_fg) = if close {
            // White on the dark theme's light red is ~2.8:1; use the dark surface there.
            let fg = if contrast(p.on_accent, p.danger) >= 4.5 {
                p.on_accent
            } else {
                p.bg
            };
            (p.danger, fg)
        } else {
            (p.hover, p.text)
        };
        div()
            .id(id)
            .flex_none()
            .w(px(40.))
            .h_full()
            // Hover fills the row; the icon centres on the tabs, which sit in its lower TAB_HEIGHT.
            .pt(ui_rem(TAB_ROW_HEIGHT - TAB_HEIGHT))
            .flex()
            .items_center()
            .justify_center()
            .text_color(rgb(p.muted))
            .when(close, |d| d.rounded_tr(px(chrome.corners.top_right)))
            .hover(move |s| s.bg(rgb(hover_bg)).text_color(rgb(hover_fg)))
            .tooltip(move |window, cx| tooltip_sized(Tooltip::new(tip)).build(window, cx))
            .when(IS_WINDOWS, |d| d.window_control_area(area))
            .on_mouse_down(MouseButton::Left, |_, window, cx| {
                window.prevent_default();
                cx.stop_propagation();
            })
            .on_click(move |_, window, cx| {
                cx.stop_propagation();
                action(window);
            })
            .child(Icon::new(icon).size(px(14.)))
    };
    let (max_icon, max_tip) = if maximized {
        (IconName::WindowRestore, tr("Restore"))
    } else {
        (IconName::WindowMaximize, tr("Maximize"))
    };
    div()
        .flex()
        .flex_none()
        .h_full()
        .when(supported.minimize, |d| {
            d.child(control(
                "window-minimize",
                IconName::WindowMinimize,
                tr("Minimize"),
                WindowControlArea::Min,
                false,
                |w| w.minimize_window(),
            ))
        })
        .when(supported.maximize, |d| {
            d.child(control(
                "window-maximize",
                max_icon,
                max_tip,
                WindowControlArea::Max,
                false,
                |w| w.zoom_window(),
            ))
        })
        .child(control(
            "window-close",
            IconName::WindowClose,
            tr("Close"),
            WindowControlArea::Close,
            true,
            |w| w.remove_window(),
        ))
}
