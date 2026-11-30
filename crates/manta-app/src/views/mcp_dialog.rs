//! Built-in MCP Server modal dialog: enable/disable server, copy client config snippets,
//! regenerate the persistent token, and choose which saved connections are exposed to external
//! MCP clients.

use std::path::PathBuf;

use gpui_kit::assets::IconName;
use gpui_kit::base::FocusTrapElement as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::Escape;
use gpui_kit::component::{Disableable as _, Icon, Selectable as _, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use manta_app::mcp::{McpClientPreset, client_snippet};
use manta_app::ui::components::{
    access_pill, danger_button, engine_badge, env_dot, ghost_button, pill, primary_button,
};
use manta_app::ui::shortcuts::{CloseOverlay, swallow_app_shortcuts};
use manta_app::ui::theme_runtime::{mono_font, palette, with_alpha};
use manta_core::connection::ConnectionConfig;

const WIDTH: f32 = 640.;

pub enum McpDialogEvent {
    ToggleEnabled(bool),
    ToggleConnection(String),
    RegenerateToken,
    Closed,
}

impl EventEmitter<McpDialogEvent> for McpDialog {}

pub struct McpDialogProps {
    pub enabled: bool,
    pub bridge_error: Option<String>,
    pub socket_path: Option<String>,
    pub cli_present: bool,
    pub cli_path: PathBuf,
    pub token: Option<String>,
    pub token_error: Option<String>,
    pub connections: Vec<ConnectionConfig>,
    pub disabled_connections: Vec<String>,
}

pub struct McpDialog {
    enabled: bool,
    bridge_error: Option<String>,
    socket_path: Option<String>,
    cli_present: bool,
    cli_path: PathBuf,
    token: Option<String>,
    token_error: Option<String>,
    connections: Vec<ConnectionConfig>,
    disabled_connections: Vec<String>,
    preset: McpClientPreset,
    copied: bool,
    confirm_regen: bool,
    focus: FocusHandle,
}

impl McpDialog {
    pub fn new(props: McpDialogProps, cx: &mut Context<Self>) -> Self {
        Self {
            enabled: props.enabled,
            bridge_error: props.bridge_error,
            socket_path: props.socket_path,
            cli_present: props.cli_present,
            cli_path: props.cli_path,
            token: props.token,
            token_error: props.token_error,
            connections: props.connections,
            disabled_connections: props.disabled_connections,
            preset: McpClientPreset::ClaudeDesktop,
            copied: false,
            confirm_regen: false,
            focus: cx.focus_handle(),
        }
    }

    pub fn focus_initial(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus.focus(window, cx);
    }

    pub fn sync_state(
        &mut self,
        enabled: bool,
        token: Option<String>,
        token_error: Option<String>,
        connections: Vec<ConnectionConfig>,
        disabled_connections: Vec<String>,
        cx: &mut Context<Self>,
    ) {
        self.enabled = enabled;
        self.token = token;
        self.token_error = token_error;
        self.connections = connections;
        self.disabled_connections = disabled_connections;
        self.confirm_regen = false;
        cx.notify();
    }

    fn close(&mut self, cx: &mut Context<Self>) {
        cx.emit(McpDialogEvent::Closed);
    }

    fn is_conn_enabled(&self, id: &str) -> bool {
        !self.disabled_connections.iter().any(|d| d == id)
    }

    fn current_snippet(&self) -> Option<String> {
        let token = self.token.as_deref()?;
        Some(client_snippet(self.preset, &self.cli_path, token))
    }

    fn copy_snippet(&mut self, cx: &mut Context<Self>) {
        let Some(text) = self.current_snippet() else {
            return;
        };
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.copied = true;
        cx.notify();
    }
}

impl Render for McpDialog {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette(cx);
        let mono = mono_font(cx);
        let active = self.enabled && self.bridge_error.is_none() && self.token.is_some();

        let status_pill = if active {
            pill(
                "Active",
                None,
                p.success,
                with_alpha(p.success, 0.14),
            )
        } else if self.bridge_error.is_some() {
            pill(
                "Bridge unavailable",
                None,
                p.danger,
                with_alpha(p.danger, 0.14),
            )
        } else {
            pill("Off", None, p.muted, with_alpha(p.muted, 0.14))
        };

        let toggle_btn = if self.enabled {
            ghost_button("mcp-toggle", "Disable", None)
                .on_click(cx.listener(|_, _: &ClickEvent, _, cx| {
                    cx.emit(McpDialogEvent::ToggleEnabled(false));
                }))
        } else {
            primary_button("mcp-toggle", "Enable MCP Server", Some(IconName::Plug))
                .disabled(self.bridge_error.is_some())
                .on_click(cx.listener(|_, _: &ClickEvent, _, cx| {
                    cx.emit(McpDialogEvent::ToggleEnabled(true));
                }))
        };

        let snippet = self.current_snippet();
        let scrim = with_alpha(p.bg, 0.65);

        swallow_app_shortcuts(
            div()
                .id("mcp-dialog-scrim")
                .occlude()
                .absolute()
                .inset_0()
                .flex()
                .items_start()
                .justify_center()
                .pt(px(36.))
                .pb(px(24.))
                .bg(scrim)
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.close(cx))),
        )
        .on_action(cx.listener(|this, _: &CloseOverlay, _, cx| this.close(cx)))
        .on_action(cx.listener(|this, _: &Escape, _, cx| this.close(cx)))
        .child(
            div()
                .id("mcp-dialog")
                .track_focus(&self.focus)
                .focus_trap("mcp-dialog", &self.focus)
                .w(px(WIDTH))
                .max_w(relative(0.94))
                .max_h(relative(0.86))
                .flex()
                .flex_col()
                .rounded(px(10.))
                .border_1()
                .border_color(rgb(p.popover_border))
                .bg(rgb(p.popover))
                .shadow_xl()
                .text_size(px(12.))
                .text_color(rgb(p.text))
                .on_click(|_, _, cx| cx.stop_propagation())
                // Header
                .child(
                    div()
                        .flex_none()
                        .px_4()
                        .py_3()
                        .border_b_1()
                        .border_color(rgb(p.border))
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_3()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(Icon::new(IconName::Plug).size_4().text_color(rgb(p.accent)))
                                .child(
                                    div()
                                        .text_size(px(13.))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .child("Built-in MCP Server"),
                                )
                                .child(status_pill),
                        )
                        .child(toggle_btn),
                )
                // Body
                .child(
                    div()
                        .id("mcp-dialog-body")
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .px_4()
                        .py_3()
                        .flex()
                        .flex_col()
                        .gap_4()
                        // Intro + socket status
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_1()
                                .child(
                                    div()
                                        .text_color(rgb(p.muted))
                                        .child(
                                            "Connect external coding agents (Claude Desktop, Cursor, Claude Code, Codex) to Manta over stdio without sharing database passwords. Writes always follow each connection's Access Mode and appear in Approvals.",
                                        ),
                                )
                                .when_some(self.socket_path.clone(), |d, sock| {
                                    d.child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap_1p5()
                                            .text_size(px(11.))
                                            .text_color(rgb(p.muted))
                                            .child("Bridge socket:")
                                            .child(
                                                div()
                                                    .font_family(mono.clone())
                                                    .truncate()
                                                    .child(sock),
                                            ),
                                    )
                                }),
                        )
                        // Warnings (bridge unavailable, CLI missing, token error)
                        .when_some(self.bridge_error.clone(), |d, err| {
                            d.child(warning_banner(
                                p.danger,
                                format!("Agent bridge unavailable: {err}"),
                            ))
                        })
                        .when(!self.cli_present, |d| {
                            d.child(warning_banner(
                                p.warning,
                                format!(
                                    "`manta` CLI binary was not found at {}. Build or install `manta-cli` beside the app binary.",
                                    self.cli_path.display()
                                ),
                            ))
                        })
                        .when_some(self.token_error.clone(), |d, err| {
                            d.child(warning_banner(
                                p.danger,
                                format!("Cannot read/write MCP token: {err}"),
                            ))
                        })
                        // Client configuration snippet section
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_2()
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .justify_between()
                                        .child(
                                            div()
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .child("Client Configuration"),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(11.))
                                                .text_color(rgb(p.muted))
                                                .child(self.preset.hint()),
                                        ),
                                )
                                // Preset tabs
                                .child(
                                    div().flex().items_center().gap_1().children(
                                        McpClientPreset::ALL.into_iter().map(|preset| {
                                            let selected = self.preset == preset;
                                            Button::new(("mcp-preset", preset as usize))
                                                .label(preset.label())
                                                .ghost()
                                                .xsmall()
                                                .selected(selected)
                                                .on_click(cx.listener(
                                                    move |this, _: &ClickEvent, _, cx| {
                                                        this.preset = preset;
                                                        this.copied = false;
                                                        cx.notify();
                                                    },
                                                ))
                                        }),
                                    ),
                                )
                                // Snippet box
                                .child(
                                    div()
                                        .p_2p5()
                                        .rounded(px(6.))
                                        .border_1()
                                        .border_color(rgb(p.border))
                                        .bg(rgb(p.panel))
                                        .font_family(mono.clone())
                                        .text_size(px(11.))
                                        .text_color(rgb(if snippet.is_some() {
                                            p.text
                                        } else {
                                            p.muted
                                        }))
                                        .child(
                                            snippet.clone().unwrap_or_else(|| {
                                                "Enable MCP Server to generate a token and client config."
                                                    .to_string()
                                            }),
                                        ),
                                )
                                // Copy + Regenerate row
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .justify_between()
                                        .gap_2()
                                        .child(
                                            primary_button(
                                                "mcp-copy-config",
                                                if self.copied {
                                                    "Copied"
                                                } else {
                                                    "Copy config"
                                                },
                                                Some(if self.copied {
                                                    IconName::Check
                                                } else {
                                                    IconName::Copy
                                                }),
                                            )
                                            .disabled(snippet.is_none())
                                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                                this.copy_snippet(cx);
                                            })),
                                        )
                                        .child(if self.confirm_regen {
                                            div()
                                                .flex()
                                                .items_center()
                                                .gap_1p5()
                                                .child(
                                                    div()
                                                        .text_size(px(11.))
                                                        .text_color(rgb(p.warning))
                                                        .child("Revoke old token?"),
                                                )
                                                .child(
                                                    danger_button(
                                                        "mcp-regen-confirm",
                                                        "Regenerate",
                                                        None,
                                                    )
                                                    .on_click(cx.listener(
                                                        |this, _: &ClickEvent, window, cx| {
                                                            this.copied = false;
                                                            this.confirm_regen = false;
                                                            this.focus.focus(window, cx);
                                                            cx.emit(McpDialogEvent::RegenerateToken);
                                                        },
                                                    )),
                                                )
                                                .child(
                                                    ghost_button("mcp-regen-cancel", "Cancel", None)
                                                        .on_click(cx.listener(
                                                            |this, _: &ClickEvent, window, cx| {
                                                                this.confirm_regen = false;
                                                                this.focus.focus(window, cx);
                                                                cx.notify();
                                                            },
                                                        )),
                                                )
                                                .into_any_element()
                                        } else {
                                            ghost_button(
                                                "mcp-regen",
                                                "Regenerate token",
                                                None,
                                            )
                                            .disabled(self.token.is_none())
                                            .on_click(cx.listener(
                                                |this, _: &ClickEvent, window, cx| {
                                                    this.confirm_regen = true;
                                                    this.focus.focus(window, cx);
                                                    cx.notify();
                                                },
                                            ))
                                            .into_any_element()
                                        }),
                                ),
                        )
                        // Exposed connections checklist
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_2()
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .justify_between()
                                        .child(
                                            div()
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .child("Allowed Connections"),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(11.))
                                                .text_color(rgb(p.muted))
                                                .child(format!(
                                                    "{} / {} enabled",
                                                    self.connections
                                                        .iter()
                                                        .filter(|c| self.is_conn_enabled(&c.id))
                                                        .count(),
                                                    self.connections.len()
                                                )),
                                        ),
                                )
                                .child(if self.connections.is_empty() {
                                    div()
                                        .p_3()
                                        .rounded(px(6.))
                                        .border_1()
                                        .border_color(rgb(p.border))
                                        .text_color(rgb(p.muted))
                                        .child("No saved connections yet.")
                                        .into_any_element()
                                } else {
                                    div()
                                        .rounded(px(6.))
                                        .border_1()
                                        .border_color(rgb(p.border))
                                        .bg(rgb(p.panel))
                                        .flex()
                                        .flex_col()
                                        .children(self.connections.iter().enumerate().map(
                                            |(idx, conn)| {
                                                let checked = self.is_conn_enabled(&conn.id);
                                                let cid = conn.id.clone();
                                                div()
                                                    .id(("mcp-conn-row", idx))
                                                    .px_3()
                                                    .py_2()
                                                    .when(idx > 0, |d| {
                                                        d.border_t_1().border_color(rgb(p.border))
                                                    })
                                                    .flex()
                                                    .items_center()
                                                    .gap_2()
                                                    .cursor_pointer()
                                                    .hover(|s| s.bg(rgb(p.hover)))
                                                    .on_click(cx.listener(
                                                        move |_, _: &ClickEvent, _, cx| {
                                                            cx.emit(
                                                                McpDialogEvent::ToggleConnection(
                                                                    cid.clone(),
                                                                ),
                                                            );
                                                        },
                                                    ))
                                                    .child(checkbox_box(checked, p))
                                                    .child(engine_badge(conn.engine, px(16.), cx))
                                                    .child(env_dot(conn.env_tag, cx))
                                                    .child(
                                                        div()
                                                            .flex_1()
                                                            .min_w_0()
                                                            .truncate()
                                                            .text_color(rgb(if checked {
                                                                p.text
                                                            } else {
                                                                p.muted
                                                            }))
                                                            .child(conn.name.clone()),
                                                    )
                                                    .child(access_pill(conn.access_mode, cx))
                                            },
                                        ))
                                        .into_any_element()
                                }),
                        ),
                )
                // Footer
                .child(
                    div()
                        .flex_none()
                        .px_4()
                        .py_2p5()
                        .border_t_1()
                        .border_color(rgb(p.border))
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_size(px(11.))
                                .text_color(rgb(p.muted))
                                .child("Token is stored locally (0600) and never sent to databases"),
                        )
                        .child(
                            ghost_button("mcp-close", "Done", None)
                                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.close(cx))),
                        ),
                ),
        )
    }
}

fn checkbox_box(checked: bool, p: &manta_app::ui::tokens::Palette) -> Div {
    div()
        .flex_none()
        .size(px(14.))
        .rounded(px(3.))
        .border_1()
        .border_color(rgb(if checked { p.accent_fill } else { p.border }))
        .bg(rgb(if checked { p.accent_fill } else { p.bg }))
        .flex()
        .items_center()
        .justify_center()
        .when(checked, |d| {
            d.child(Icon::new(IconName::Check).size(px(10.)).text_color(rgb(p.on_accent)))
        })
}

fn warning_banner(color: u32, text: String) -> Div {
    div()
        .px_3()
        .py_2()
        .rounded(px(6.))
        .border_1()
        .border_color(with_alpha(color, 0.35))
        .bg(with_alpha(color, 0.10))
        .flex()
        .items_center()
        .gap_2()
        .text_size(px(11.))
        .text_color(rgb(color))
        .child(Icon::new(IconName::TriangleAlert).size_3p5().flex_none())
        .child(div().flex_1().min_w_0().child(text))
}
