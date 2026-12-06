//! Title bar (36px), merged with the window's own title bar (client-side decorations):
//! Explorer toggle, app mark, collapsed connection/database breadcrumb, command palette
//! search field, MCP status, Right Dock toggle, approvals shield badge, and window controls.
//!
//! Empty bar area moves the window (double-click maximizes or restores, right-click opens the
//! window menu). The frame, its shadow and the resize edges come from gpui-component's
//! `window_border`, which its `Root` draws around the window.

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use manta_app::ui::assets::APP_LOGO_ASSET;
use manta_app::ui::components::{env_dot, icon_button, kbd};
use manta_app::ui::theme_runtime::palette;
use manta_app::ui::tokens::{TITLE_BAR_HEIGHT, contrast};
use manta_app::ui::window_chrome::{
    ChromeLayout, ChromeOs, chrome_layout, title_bar_breadcrumb,
};
use manta_core::connection::EnvTag;

use crate::panes::Shell;

const IS_MACOS: bool = cfg!(target_os = "macos");
const IS_WINDOWS: bool = cfg!(target_os = "windows");
/// Room for the macOS traffic lights at the bar's left.
const TRAFFIC_LIGHTS_WIDTH: f32 = 80.;

/// What the window chrome draws right now (decorations, maximized and tiled state).
pub fn chrome(window: &Window) -> ChromeLayout {
    let (server, tiling) = match window.window_decorations() {
        Decorations::Server => (true, Tiling::default()),
        Decorations::Client { tiling } => (false, tiling),
    };
    chrome_layout(ChromeOs::current(), server, window.is_maximized(), tiling)
}

/// Dynamic state rendered inside the title bar.
pub struct TitleBarProps<'a> {
    pub explorer_collapsed: bool,
    pub right_dock_open: bool,
    pub connection_name: Option<&'a str>,
    pub database: Option<&'a str>,
    pub env_tag: Option<EnvTag>,
    /// Approvals waiting for a decision across all worktrees (shown as a count badge).
    pub pending: usize,
    /// True when Built-in MCP Server is enabled and the local bridge is running.
    pub mcp_active: bool,
    pub chrome: ChromeLayout,
}

/// Whether a left press on the bar may still turn into a window move.
struct DragArmed(bool);

pub fn render(
    props: TitleBarProps<'_>,
    window: &mut Window,
    cx: &mut Context<Shell>,
) -> Stateful<Div> {
    let p = palette(cx);
    let (explorer_icon, explorer_tip) = if props.explorer_collapsed {
        (IconName::PanelLeftOpen, "Show Explorer (Ctrl+B)")
    } else {
        (IconName::PanelLeftClose, "Hide Explorer (Ctrl+B)")
    };
    let (dock_icon, dock_tip) = if props.right_dock_open {
        (IconName::PanelRightClose, "Hide Right Dock (Ctrl+Shift+B)")
    } else {
        (IconName::PanelRightOpen, "Show Right Dock (Ctrl+Shift+B)")
    };
    let breadcrumb = title_bar_breadcrumb(
        props.explorer_collapsed,
        props.connection_name,
        props.database,
        props.env_tag,
    );

    let left = div()
        .flex_1()
        .min_w_0()
        .flex()
        .items_center()
        .gap_1()
        .child(
            icon_button("toggle-explorer", explorer_icon, explorer_tip)
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.toggle_explorer(cx))),
        )
        .child(
            div()
                .ml_2()
                .flex()
                .flex_none()
                .items_center()
                .gap_1p5()
                .font_weight(FontWeight::SEMIBOLD)
                .child(img(APP_LOGO_ASSET).size(px(20.)).flex_none())
                .child("Manta"),
        )
        .when_some(breadcrumb, |d, crumb| {
            d.child(
                div()
                    .id("title-breadcrumb")
                    .ml_2()
                    .min_w_0()
                    .max_w(px(260.))
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .px_2()
                    .py(px(3.))
                    .rounded(px(6.))
                    .bg(rgb(p.panel))
                    .border_1()
                    .border_color(rgb(p.border))
                    .cursor_pointer()
                    .hover(|s| s.bg(rgb(p.hover)))
                    .tooltip(|window, cx| Tooltip::new("Show Explorer (Ctrl+B)").build(window, cx))
                    .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.toggle_explorer(cx)))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .text_color(rgb(p.text))
                            .child(crumb.label()),
                    )
                    .child(env_dot(crumb.env_tag, cx).flex_none()),
            )
        });

    let search = div()
        .id("title-search")
        .flex_initial()
        .w(px(320.))
        .min_w(px(200.))
        .max_w(px(360.))
        .flex()
        .items_center()
        .gap_1p5()
        .px(px(10.))
        .py(px(4.))
        .rounded(px(7.))
        .border_1()
        .border_color(rgb(p.border))
        .bg(rgb(p.popover))
        .text_color(rgb(p.muted))
        .cursor_pointer()
        .hover(|s| s.bg(rgb(p.hover)))
        // A press here is a click on the field, never the start of a window move.
        .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
        .on_click(
            cx.listener(|this, _: &ClickEvent, window, cx| this.open_palette(None, window, cx)),
        )
        .child(Icon::new(IconName::Search).size(px(12.)))
        .child(
            div()
                .flex_1()
                .truncate()
                .child("Search tables, queries, agents…"),
        )
        .child(kbd("Ctrl+K", cx));

    #[cfg(unix)]
    let mcp_button = div()
        .relative()
        .child(
            icon_button(
                "title-mcp",
                IconName::Plug,
                if props.mcp_active {
                    "MCP Server (Active)"
                } else {
                    "MCP Server"
                },
            )
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                this.open_mcp_dialog(window, cx)
            })),
        )
        .when(props.mcp_active, |d| {
            d.child(
                div()
                    .absolute()
                    .top(px(1.))
                    .right(px(1.))
                    .size(px(7.))
                    .rounded_full()
                    .bg(rgb(p.success))
                    .border_1()
                    .border_color(rgb(p.bg))
                    .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default()),
            )
        });
    #[cfg(not(unix))]
    let _ = props.mcp_active;

    let right_dock_btn = icon_button("toggle-right-dock", dock_icon, dock_tip)
        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.toggle_right_dock(cx)));

    let approvals = div()
        .relative()
        .child(
            icon_button(
                "title-approvals",
                IconName::Shield,
                "Approvals (Ctrl+Shift+A)",
            )
            .when(props.pending > 0, |b| b.text_color(rgb(p.accent)))
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.toggle_approvals(cx))),
        )
        .when(props.pending > 0, |d| {
            d.child(
                div()
                    .absolute()
                    .top(px(-3.))
                    .right(px(-3.))
                    .min_w(px(14.))
                    .h(px(14.))
                    .px(px(3.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_full()
                    .bg(rgb(p.accent_fill))
                    .text_color(rgb(p.on_accent))
                    .text_size(px(9.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                    .child(props.pending.to_string()),
            )
        });

    let drag = window.use_keyed_state("title-bar-drag", cx, |_, _| DragArmed(false));
    let corners = props.chrome.corners;
    div()
        .id("title-bar")
        .flex_none()
        .h(px(TITLE_BAR_HEIGHT))
        .pl(px(if IS_MACOS { TRAFFIC_LIGHTS_WIDTH } else { 12. }))
        .when(!props.chrome.show_controls, |d| d.pr_3())
        .flex()
        .items_center()
        .gap_2()
        .rounded_tl(px(corners.top_left))
        .rounded_tr(px(corners.top_right))
        .bg(rgb(p.bg))
        .border_b_1()
        .border_color(rgb(p.border))
        .text_size(px(12.))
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
        .child(left)
        .child(search)
        .child(
            div()
                .flex_1()
                .min_w_0()
                .h_full()
                .flex()
                .items_center()
                .justify_end()
                .gap_2()
                .when(cfg!(unix), |d| {
                    #[cfg(unix)]
                    {
                        d.child(mcp_button)
                    }
                    #[cfg(not(unix))]
                    {
                        d
                    }
                })
                .child(right_dock_btn)
                .child(approvals)
                .when(props.chrome.show_controls, |d| {
                    d.child(window_controls(props.chrome, window, cx))
                }),
        )
}

/// Minimize, maximize/restore and close, 36px tall, at the bar's right edge.
fn window_controls(chrome: ChromeLayout, window: &Window, cx: &App) -> Div {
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
            .flex()
            .items_center()
            .justify_center()
            .text_color(rgb(p.muted))
            .when(close, |d| d.rounded_tr(px(chrome.corners.top_right)))
            .hover(move |s| s.bg(rgb(hover_bg)).text_color(rgb(hover_fg)))
            .tooltip(move |window, cx| Tooltip::new(tip).build(window, cx))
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
        (IconName::WindowRestore, "Restore")
    } else {
        (IconName::WindowMaximize, "Maximize")
    };
    div()
        .flex()
        .flex_none()
        .h_full()
        .when(supported.minimize, |d| {
            d.child(control(
                "window-minimize",
                IconName::WindowMinimize,
                "Minimize",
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
            "Close",
            WindowControlArea::Close,
            true,
            |w| w.remove_window(),
        ))
}
