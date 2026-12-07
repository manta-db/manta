//! Orca-style Bottom Usage Status Bar (`30px`) and anchored Floating Usage Popover (`384px`):
//! - Live progress bars with semantic utilization colors (healthy / warning / critical / activity).
//! - Floating popover with `Used ↑↓` / `Left ↑↓` toggle, `[ Detailed | Compact ]` density switch,
//!   2-column structured progress bar grid per provider, inline 2-click Quick Account Switcher with
//!   per-account comparison meters, and footer links into Full-Page Settings.

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::popover::Popover;
use gpui_kit::component::{Icon, Selectable as _, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use manta_app::settings_state::{SettingsRoute, SettingsSection};
use manta_app::ui::brand::{agent_accent_color, agent_icon};
use manta_app::ui::chrome::segmented_switch;
use manta_app::ui::components::pill;
use manta_app::ui::prefs::{UsageDisplayMode, UsagePopoverDensity};
use manta_app::ui::theme_runtime::{palette, with_alpha};
use manta_app::ui::tokens::Palette;
use manta_app::usage_state::{
    UsageMeterTone, format_snapshot_compact, format_window_value, meter_tone,
    snapshot_reset_caption, visual_fill_fraction,
};
use manta_core::agent::{AgentId, BuiltInAgent};
use manta_core::agent_account::{current_user_home, resolve_provider_accounts};
use manta_core::agent_usage::{UsageStatus, UsageWindow};

use crate::panes::Shell;

pub const USAGE_BAR_HEIGHT: f32 = 30.;
const POPOVER_WIDTH: f32 = 384.;

pub fn meter_color(tone: UsageMeterTone, p: &Palette) -> u32 {
    match tone {
        UsageMeterTone::Healthy => p.success,
        UsageMeterTone::Warning => p.warning,
        UsageMeterTone::Critical => p.danger,
        UsageMeterTone::Activity => p.accent,
    }
}

/// Reusable smooth rounded progress bar track.
pub fn progress_track(fill: f32, color: u32, height: f32, p: &Palette) -> Div {
    let clamped = fill.clamp(0.0, 1.0);
    div()
        .w_full()
        .h(px(height))
        .rounded_full()
        .bg(with_alpha(p.muted, 0.22))
        .overflow_hidden()
        .when(clamped > 0.0, |d| {
            d.child(
                div()
                    .h_full()
                    .w(relative(clamped))
                    .rounded_full()
                    .bg(rgb(color)),
            )
        })
}

/// Reusable tinted brand icon tile for any built-in agent.
pub fn agent_icon_tile(agent: BuiltInAgent, box_size: f32, icon_size: f32) -> Div {
    let tint = agent_accent_color(agent);
    div()
        .w(px(box_size))
        .h(px(box_size))
        .rounded(px((box_size * 0.25).clamp(5.0, 8.0)))
        .bg(with_alpha(tint, 0.14))
        .border_1()
        .border_color(with_alpha(tint, 0.28))
        .flex()
        .items_center()
        .justify_center()
        .flex_none()
        .child(
            Icon::new(agent_icon(&AgentId::BuiltIn(agent)))
                .size(px(icon_size))
                .text_color(rgb(tint)),
        )
}

pub fn render(
    shell: &Shell,
    bottom_left_radius: f32,
    bottom_right_radius: f32,
    cx: &mut Context<Shell>,
) -> Div {
    let p = palette(cx);
    let usage_prefs = shell.ui_prefs.ai_usage;
    let providers = shell.usage_tracked_providers();

    let bar_segments = build_bar_segments(shell, &providers, p);
    let trigger = Button::new("usage-bar-trigger")
        .ghost()
        .xsmall()
        .selected(shell.usage_popover_open)
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .px_1p5()
                        .py(px(1.))
                        .rounded(px(4.))
                        .bg(with_alpha(p.muted, 0.14))
                        .text_size(px(10.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(p.muted))
                        .child(usage_prefs.display_mode.short_label()),
                )
                .children(bar_segments),
        );

    let weak = cx.entity().downgrade();
    let popover = Popover::new("ai-usage-popover")
        .anchor(Anchor::BottomLeft)
        .open(shell.usage_popover_open)
        .on_open_change(move |open, _, cx| {
            weak.update(cx, |this, cx| this.set_usage_popover_open(*open, cx))
                .ok();
        })
        .trigger(trigger)
        .p_0()
        .when(shell.usage_popover_open, |pop| {
            pop.child(render_popover_body(shell, &providers, p, cx))
        });

    let refresh_btn = div()
        .id("usage-bar-refresh")
        .w(px(22.))
        .h(px(22.))
        .rounded(px(5.))
        .flex()
        .items_center()
        .justify_center()
        .text_color(rgb(p.muted))
        .cursor_pointer()
        .hover(|s| s.bg(rgb(p.hover)).text_color(rgb(p.text)))
        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
            this.refresh_ai_usage(window, cx);
        }))
        .child(Icon::new(IconName::RefreshCw).size_3());

    let mcp_active = shell.ui_prefs.mcp.enabled && shell.services.bridge.is_ok();
    let right_status = div()
        .flex()
        .items_center()
        .gap_2()
        .text_size(px(11.))
        .text_color(rgb(p.muted))
        .when(shell.usage_store.refreshing, |d| {
            d.child(
                div()
                    .px_1p5()
                    .py(px(1.))
                    .rounded(px(4.))
                    .bg(with_alpha(p.accent, 0.12))
                    .text_size(px(10.5))
                    .text_color(rgb(p.accent))
                    .child("Syncing…"),
            )
        })
        .child(
            div()
                .id("usage-bar-mcp-link")
                .flex()
                .items_center()
                .gap_1p5()
                .px_2()
                .py(px(2.))
                .rounded(px(5.))
                .cursor_pointer()
                .hover(|s| s.bg(rgb(p.hover)).text_color(rgb(p.text)))
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                    this.open_settings_route(
                        SettingsRoute::section(SettingsSection::McpServer),
                        window,
                        cx,
                    );
                }))
                .child(
                    div()
                        .w(px(6.))
                        .h(px(6.))
                        .rounded_full()
                        .bg(rgb(if mcp_active { p.success } else { p.muted })),
                )
                .child(if mcp_active {
                    "MCP Ready"
                } else {
                    "MCP Off"
                }),
        );

    div()
        .h(px(USAGE_BAR_HEIGHT))
        .flex_none()
        .px_2p5()
        .bg(rgb(p.sidebar2))
        .border_t_1()
        .border_color(rgb(p.border))
        .rounded_bl(px(bottom_left_radius))
        .rounded_br(px(bottom_right_radius))
        .flex()
        .items_center()
        .justify_between()
        .gap_3()
        .child(
            div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .flex()
                .items_center()
                .gap_1()
                .child(popover)
                .child(refresh_btn),
        )
        .child(div().flex_none().child(right_status))
}

fn build_bar_segments(
    shell: &Shell,
    providers: &[BuiltInAgent],
    p: &Palette,
) -> Vec<AnyElement> {
    let mode = shell.ui_prefs.ai_usage.display_mode;
    let mut out: Vec<AnyElement> = Vec::new();
    let mut shown = 0usize;

    for &agent in providers {
        let acct_id = shell.ui_prefs.ai_agents.active_account_id(agent);
        let Some(snap) = shell.usage_store.get(agent, acct_id) else {
            continue;
        };
        if !matches!(snap.status, UsageStatus::Ready | UsageStatus::LocalActivityOnly)
            || snap.windows.is_empty()
        {
            continue;
        }
        if shown > 0 {
            out.push(
                div()
                    .w(px(1.))
                    .h(px(12.))
                    .bg(rgb(p.border))
                    .into_any_element(),
            );
        }
        shown += 1;

        let tint = agent_accent_color(agent);
        let headline_window = snap
            .windows
            .iter()
            .max_by_key(|w| w.used_percent.unwrap_or(0))
            .unwrap_or(&snap.windows[0]);
        let fill = visual_fill_fraction(headline_window, mode);
        let fill_color = meter_color(meter_tone(headline_window), p);

        let summary_text = snap
            .windows
            .iter()
            .take(3)
            .map(|w| format!("{} {}", w.label, format_window_value(w, mode)))
            .collect::<Vec<_>>()
            .join(" · ");

        out.push(
            div()
                .flex()
                .items_center()
                .gap_1p5()
                .text_size(px(11.))
                .child(
                    Icon::new(agent_icon(&AgentId::BuiltIn(agent)))
                        .size_3()
                        .text_color(rgb(tint)),
                )
                .child(
                    div()
                        .w(px(34.))
                        .child(progress_track(fill, fill_color, 5., p)),
                )
                .child(
                    div()
                        .text_color(rgb(p.text))
                        .font_weight(FontWeight::MEDIUM)
                        .child(summary_text),
                )
                .into_any_element(),
        );
    }

    if out.is_empty() {
        out.push(
            div()
                .text_size(px(11.))
                .text_color(rgb(p.muted))
                .child(if shell.usage_store.refreshing {
                    "Checking agent usage…"
                } else {
                    "AI Usage & Accounts"
                })
                .into_any_element(),
        );
    }
    out
}

fn render_popover_body(
    shell: &Shell,
    providers: &[BuiltInAgent],
    p: &Palette,
    cx: &mut Context<Shell>,
) -> Div {
    let body = if let Some(provider) = shell.usage_popover_provider {
        render_popover_account_switcher(shell, provider, p, cx)
    } else {
        render_popover_overview(shell, providers, p, cx)
    };

    div()
        .w(px(POPOVER_WIDTH))
        .rounded(px(12.))
        .bg(rgb(p.popover))
        .border_1()
        .border_color(rgb(p.popover_border))
        .shadow_lg()
        .overflow_hidden()
        .flex()
        .flex_col()
        .child(body)
}

fn render_popover_overview(
    shell: &Shell,
    providers: &[BuiltInAgent],
    p: &Palette,
    cx: &mut Context<Shell>,
) -> Div {
    let usage_prefs = shell.ui_prefs.ai_usage;
    let mode = usage_prefs.display_mode;
    let detailed = usage_prefs.popover_density == UsagePopoverDensity::Detailed;

    let header = div()
        .flex()
        .items_center()
        .justify_between()
        .mb_2p5()
        .child(
            div()
                .flex()
                .items_center()
                .gap_1p5()
                .child(
                    div()
                        .text_size(px(13.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(p.text))
                        .child("Usage"),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(p.muted))
                        .child("· all agents"),
                )
                .child(
                    div()
                        .id("pop-usage-refresh")
                        .w(px(22.))
                        .h(px(22.))
                        .rounded(px(5.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_color(rgb(p.muted))
                        .cursor_pointer()
                        .hover(|s| s.bg(rgb(p.hover)).text_color(rgb(p.text)))
                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                            this.refresh_ai_usage(window, cx);
                        }))
                        .child(Icon::new(IconName::RefreshCw).size_3()),
                ),
        )
        .child(
            Button::new("pop-usage-mode-toggle")
                .label(format!("{} ↑↓", mode.short_label()))
                .xsmall()
                .ghost()
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    this.toggle_usage_display_mode(cx);
                })),
        );

    let density_bar = segmented_switch(
        p,
        [
            (UsagePopoverDensity::Detailed, "pop-dens-detailed", "Detailed"),
            (UsagePopoverDensity::Compact, "pop-dens-compact", "Compact"),
        ]
        .into_iter()
        .map(|(d, id, label)| {
            Button::new(id)
                .label(label)
                .xsmall()
                .ghost()
                .flex_1()
                .selected(usage_prefs.popover_density == d)
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.set_usage_popover_density(d, cx);
                }))
        }),
    )
    .w_full()
    .mb_3();

    let rows = providers.iter().map(|&agent| {
        let acct_id = shell.ui_prefs.ai_agents.active_account_id(agent);
        let acct_label = shell.ui_prefs.ai_agents.active_account_label(agent);
        let snap = shell.usage_store.get(agent, acct_id);
        let reset = snap.and_then(snapshot_reset_caption);

        let metrics_el = match snap {
            Some(s) if !s.windows.is_empty() => {
                if detailed {
                    render_windows_two_col(&s.windows, mode, 5., p).into_any_element()
                } else {
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_x_3()
                        .gap_y_1()
                        .children(
                            s.windows
                                .iter()
                                .take(2)
                                .map(|w| render_window_compact_chip(w, mode, p)),
                        )
                        .into_any_element()
                }
            }
            Some(s) => div()
                .text_size(px(11.))
                .text_color(rgb(p.muted))
                .child(format_snapshot_compact(s, mode))
                .into_any_element(),
            None => div()
                .text_size(px(11.))
                .text_color(rgb(p.muted))
                .child("Waiting for usage…")
                .into_any_element(),
        };

        div()
            .id(("pop-usage-agent", agent as usize))
            .p_2p5()
            .rounded(px(9.))
            .bg(rgb(p.panel))
            .border_1()
            .border_color(rgb(p.border))
            .flex()
            .flex_col()
            .gap_2()
            .cursor_pointer()
            .hover(|s| s.bg(rgb(p.hover)))
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                this.usage_popover_provider = Some(agent);
                cx.notify();
            }))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .min_w_0()
                            .child(agent_icon_tile(agent, 22., 12.))
                            .child(
                                div()
                                    .text_size(px(12.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(p.text))
                                    .child(agent.display_name()),
                            )
                            .child(pill(
                                acct_label,
                                None,
                                p.muted,
                                with_alpha(p.muted, 0.14),
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .flex_none()
                            .when_some(reset, |d, r| {
                                d.child(
                                    div()
                                        .text_size(px(10.5))
                                        .text_color(rgb(p.muted))
                                        .child(r),
                                )
                            })
                            .child(
                                Icon::new(IconName::ChevronRight)
                                    .size_3p5()
                                    .text_color(rgb(p.muted)),
                            ),
                    ),
            )
            .child(metrics_el)
    });

    div()
        .flex()
        .flex_col()
        .child(
            div()
                .p_3p5()
                .flex()
                .flex_col()
                .child(header)
                .child(density_bar)
                .child(div().flex().flex_col().gap_2().children(rows)),
        )
        .child(div().h(px(1.)).bg(rgb(p.border)))
        .child(
            div()
                .p_1p5()
                .flex()
                .flex_col()
                .gap_0p5()
                .child(popover_footer_link(
                    "pop-link-usage-details",
                    IconName::Sparkles,
                    "Usage details & history",
                    p,
                    cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.set_usage_popover_open(false, cx);
                        this.open_settings_route(
                            SettingsRoute::section(SettingsSection::Usage),
                            window,
                            cx,
                        );
                    }),
                ))
                .child(popover_footer_link(
                    "pop-link-manage-accounts",
                    IconName::Shield,
                    "Manage Accounts…",
                    p,
                    cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.set_usage_popover_open(false, cx);
                        this.open_settings_route(
                            SettingsRoute::section(SettingsSection::Accounts),
                            window,
                            cx,
                        );
                    }),
                )),
        )
}

fn render_popover_account_switcher(
    shell: &Shell,
    provider: BuiltInAgent,
    p: &Palette,
    cx: &mut Context<Shell>,
) -> Div {
    let mode = shell.ui_prefs.ai_usage.display_mode;
    let user_home = current_user_home();
    let accounts = resolve_provider_accounts(
        provider,
        &shell.ui_prefs.ai_agents.managed_accounts,
        &shell.services.data_dir,
        user_home.as_deref(),
    );
    let active_id = shell.ui_prefs.ai_agents.active_account_id(provider);

    let header = div()
        .flex()
        .items_center()
        .justify_between()
        .mb_2p5()
        .child(
            div()
                .id("pop-switcher-back")
                .px_1p5()
                .py_1()
                .rounded(px(6.))
                .flex()
                .items_center()
                .gap_1p5()
                .cursor_pointer()
                .hover(|s| s.bg(rgb(p.hover)))
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    this.usage_popover_provider = None;
                    cx.notify();
                }))
                .child(
                    Icon::new(IconName::ArrowLeft)
                        .size_3p5()
                        .text_color(rgb(p.muted)),
                )
                .child(agent_icon_tile(provider, 20., 11.))
                .child(
                    div()
                        .text_size(px(12.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(p.text))
                        .child(format!("{} Accounts", provider.display_name())),
                ),
        )
        .child(
            div()
                .text_size(px(10.5))
                .text_color(rgb(p.muted))
                .child("Click to switch"),
        );

    let rows = accounts.into_iter().enumerate().map(|(idx, acct)| {
        let is_active = acct.id == active_id;
        let aid = acct.id.clone();
        let snap = shell.usage_store.get(provider, &acct.id);

        let radio = div()
            .w(px(14.))
            .h(px(14.))
            .rounded_full()
            .border_1()
            .border_color(rgb(if is_active { p.success } else { p.muted }))
            .flex()
            .items_center()
            .justify_center()
            .flex_none()
            .when(is_active, |d| {
                d.child(div().w(px(6.)).h(px(6.)).rounded_full().bg(rgb(p.success)))
            });

        div()
            .id(("pop-acct-row", idx))
            .p_2p5()
            .rounded(px(9.))
            .bg(rgb(if is_active { p.selected } else { p.panel }))
            .border_1()
            .border_color(rgb(if is_active { p.popover_border } else { p.border }))
            .flex()
            .flex_col()
            .gap_2()
            .cursor_pointer()
            .hover(|s| s.bg(rgb(p.hover)))
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                this.switch_ai_account(provider, aid.clone(), window, cx);
            }))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .min_w_0()
                            .child(radio)
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .min_w_0()
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap_1p5()
                                            .child(
                                                div()
                                                    .text_size(px(12.))
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(rgb(p.text))
                                                    .child(acct.label),
                                            )
                                            .when_some(acct.plan_type, |d, plan| {
                                                d.child(pill(
                                                    plan,
                                                    None,
                                                    p.muted,
                                                    with_alpha(p.muted, 0.16),
                                                ))
                                            }),
                                    )
                                    .when_some(acct.email, |d, email| {
                                        d.child(
                                            div()
                                                .text_size(px(10.5))
                                                .text_color(rgb(p.muted))
                                                .truncate()
                                                .child(email),
                                        )
                                    }),
                            ),
                    )
                    .when(is_active, |d| {
                        d.child(pill(
                            "Active",
                            None,
                            p.success,
                            with_alpha(p.success, 0.14),
                        ))
                    }),
            )
            .when_some(snap, |d, s| {
                if !s.windows.is_empty() {
                    d.child(render_windows_two_col(&s.windows, mode, 4., p))
                } else {
                    d.child(
                        div()
                            .text_size(px(10.5))
                            .text_color(rgb(p.muted))
                            .child(format_snapshot_compact(s, mode)),
                    )
                }
            })
    });

    div()
        .flex()
        .flex_col()
        .child(
            div()
                .p_3p5()
                .flex()
                .flex_col()
                .child(header)
                .child(div().flex().flex_col().gap_2().children(rows)),
        )
        .child(div().h(px(1.)).bg(rgb(p.border)))
        .child(div().p_1p5().child(popover_footer_link(
            "pop-link-add-account",
            IconName::Plus,
            "Add Account or configure CLI…",
            p,
            cx.listener(move |this, _: &ClickEvent, window, cx| {
                this.set_usage_popover_open(false, cx);
                this.open_settings_route(SettingsRoute::agent_detail(provider), window, cx);
            }),
        )))
}

/// Renders usage windows in a clean 2-column grid of full-width rounded progress bars.
pub fn render_windows_two_col(
    windows: &[UsageWindow],
    mode: UsageDisplayMode,
    bar_height: f32,
    p: &Palette,
) -> Div {
    let mut rows: Vec<Div> = Vec::new();
    for pair in windows.chunks(2) {
        let mut row = div().flex().items_center().gap_3();
        for w in pair {
            let fill = visual_fill_fraction(w, mode);
            let color = meter_color(meter_tone(w), p);
            let val = format_window_value(w, mode);
            row = row.child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_1()
                            .text_size(px(11.))
                            .child(
                                div()
                                    .text_color(rgb(p.muted))
                                    .truncate()
                                    .child(w.label.clone()),
                            )
                            .child(
                                div()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(p.text))
                                    .flex_none()
                                    .child(val),
                            ),
                    )
                    .child(progress_track(fill, color, bar_height, p)),
            );
        }
        if pair.len() == 1 {
            row = row.child(div().flex_1());
        }
        rows.push(row);
    }
    div().flex().flex_col().gap_2().children(rows)
}

fn render_window_compact_chip(
    w: &UsageWindow,
    mode: UsageDisplayMode,
    p: &Palette,
) -> Div {
    let fill = visual_fill_fraction(w, mode);
    let color = meter_color(meter_tone(w), p);
    let val = format_window_value(w, mode);

    div()
        .flex()
        .items_center()
        .gap_1p5()
        .text_size(px(11.))
        .child(div().text_color(rgb(p.muted)).child(w.label.clone()))
        .child(
            div()
                .w(px(30.))
                .child(progress_track(fill, color, 4., p)),
        )
        .child(
            div()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(p.text))
                .child(val),
        )
}

fn popover_footer_link(
    id: &'static str,
    icon: IconName,
    label: &'static str,
    p: &Palette,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    div()
        .id(id)
        .px_2p5()
        .py_2()
        .rounded(px(7.))
        .flex()
        .items_center()
        .justify_between()
        .text_size(px(12.))
        .text_color(rgb(p.text))
        .cursor_pointer()
        .hover(|s| s.bg(rgb(p.hover)))
        .on_click(on_click)
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(Icon::new(icon).size_3p5().text_color(rgb(p.muted)))
                .child(label),
        )
        .child(
            Icon::new(IconName::ChevronRight)
                .size_3p5()
                .text_color(rgb(p.muted)),
        )
}
