//! Orca-style Bottom Usage Status Bar (`30px`) and Dual-Panel Floating Usage Popover:
//! - Left Panel (`336px`): `Usage · all agents ↻` | `Used ↑↓`, `[ Detailed | Compact ]`, clean
//!   flat provider rows with compact inline progress tracks, and footer links into Settings.
//! - Right Flyout Panel (`352px`, side-by-side when a provider is selected): full-width stacked
//!   progress bars (`5h`, `Weekly · resets in 3d`, `Gemini · 5h`, `Gemini · Weekly`, etc.) with
//!   semantic utilization colors, plus 1-click inline `Accounts` switcher with checkmark & mini
//!   progress bars.

use manta_app::ui::chrome::CornerExt as _;
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::popover::Popover;
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::{Icon, Selectable as _, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use manta_app::settings_state::{SettingsRoute, SettingsSection};
use manta_app::ui::brand::{agent_accent_color, agent_icon};
use manta_app::ui::chrome::{TypeStyleExt, segmented_switch, ui_rem};
use manta_app::ui::prefs::{UsageDisplayMode, UsagePopoverDensity};
use manta_app::ui::theme_runtime::{palette, with_alpha};
use manta_app::ui::tokens::{Palette, TypeRole};
use manta_app::usage_state::{
    UsageMeterTone, format_snapshot_compact, format_window_value, headline_metric_badge,
    meter_tone, snapshot_reset_caption, visual_fill_fraction,
};
use manta_core::agent::{AgentId, BuiltInAgent};
use manta_core::agent_account::{
    current_user_home, resolve_provider_accounts, supports_multi_account,
};
use manta_core::agent_usage::{UsageStatus, UsageWindow, now_unix_secs};

use crate::panes::Shell;

pub const USAGE_BAR_HEIGHT: f32 = 30.;
const LEFT_PANEL_WIDTH: f32 = 336.;
const RIGHT_PANEL_WIDTH: f32 = 352.;

pub fn meter_color(tone: UsageMeterTone, p: &Palette) -> u32 {
    match tone {
        UsageMeterTone::Healthy => p.success,
        UsageMeterTone::Warning => p.warning,
        UsageMeterTone::Critical => p.danger,
        UsageMeterTone::Activity => p.accent,
    }
}

/// Renders `RefreshCw` icon — spinning smoothly while `spinning` is true.
pub fn refresh_icon(spinning: bool, size: Pixels, p: &Palette) -> AnyElement {
    if spinning {
        Spinner::new()
            .icon(IconName::RefreshCw)
            .with_size(size)
            .ease(|t| t)
            .color(rgb(p.accent).into())
            .into_any_element()
    } else {
        Icon::new(IconName::RefreshCw)
            .size(size)
            .into_any_element()
    }
}

/// Reusable smooth rounded progress bar track.
pub fn progress_track(fill: f32, color: u32, height: f32, p: &Palette) -> Div {
    let clamped = fill.clamp(0.0, 1.0);
    div()
        .w_full()
        .h(px(height))
        .rounded_full()
        .bg(with_alpha(p.muted, 0.24))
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

/// Formats a nice detail title for a usage window (`"Gemini 5h"` -> `"Gemini · 5h"`,
/// `"Gemini wk"` -> `"Gemini · Weekly"`, `"wk"` -> `"Weekly"`).
pub fn window_detail_title(w: &UsageWindow) -> String {
    match w.id.as_str() {
        "gemini-5h" => "Gemini · 5h".to_string(),
        "gemini-weekly" => "Gemini · Weekly".to_string(),
        "3p-5h" => "Claude/GPT · 5h".to_string(),
        "3p-weekly" => "Claude/GPT · Weekly".to_string(),
        "5h" => "5h".to_string(),
        "weekly" => "Weekly".to_string(),
        _ => w.label.clone(),
    }
}

/// Renders full-width stacked progress bars (Orca detail card style):
/// `Label · resets in X` on left, bold `%` on right, smooth rounded bar underneath.
pub fn render_stacked_progress_rows(
    windows: &[UsageWindow],
    mode: UsageDisplayMode,
    bar_height: f32,
    p: &Palette,
) -> Div {
    div()
        .flex()
        .flex_col()
        .gap_3()
        .children(windows.iter().map(|w| {
            let fill = visual_fill_fraction(w, mode);
            let color = meter_color(meter_tone(w), p);
            let val = format_window_value(w, mode);
            let title = window_detail_title(w);
            let meta_suffix = w
                .reset_short
                .as_ref()
                .map(|r| format!("· resets in {r}"))
                .or_else(|| w.local_messages.map(|m| format!("· {m} turns")));

            div()
                .flex()
                .flex_col()
                .gap_1p5()
                .child(
                    div()
                        .flex()
                        .items_baseline()
                        .justify_between()
                        .gap_2()
                        .child(
                            div()
                                .flex()
                                .items_baseline()
                                .gap_1p5()
                                .min_w_0()
                                .child(
                                    div()
                                        .type_role(TypeRole::Secondary)
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(p.text))
                                        .child(title),
                                )
                                .when_some(meta_suffix, |d, suf| {
                                    d.child(
                                        div()
                                            .type_role(TypeRole::Secondary)
                                            .text_color(rgb(p.muted))
                                            .truncate()
                                            .child(suf),
                                    )
                                }),
                        )
                        .child(
                            div()
                                .type_role(TypeRole::Secondary)
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(p.text))
                                .flex_none()
                                .child(val),
                        ),
                )
                .child(progress_track(fill, color, bar_height, p))
        }))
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

    let bar_segments = build_bar_segments(shell, &providers, &p);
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
                        .corner_sm()
                        .bg(with_alpha(p.muted, 0.14))
                        .type_role(TypeRole::Micro)
                        .text_color(rgb(p.muted))
                        .child(usage_prefs.display_mode.short_label()),
                )
                .children(bar_segments),
        );

    let weak = cx.entity().downgrade();
    let popover = Popover::new("ai-usage-popover")
        .anchor(Anchor::BottomLeft)
        .appearance(false)
        .overlay_closable(true)
        .open(shell.usage_popover_open)
        .on_open_change(move |open, _, cx| {
            weak.update(cx, |this, cx| this.set_usage_popover_open(*open, cx))
                .ok();
        })
        .trigger(trigger)
        .when(shell.usage_popover_open, |pop| {
            pop.child(render_dual_popover(shell, &providers, &p, cx))
        });

    let refresh_btn = div()
        .id("usage-bar-refresh")
        .w(px(22.))
        .h(px(22.))
        .corner_sm()
        .flex()
        .items_center()
        .justify_center()
        .text_color(rgb(p.muted))
        .cursor_pointer()
        .hover(|s| s.bg(rgb(p.hover)).text_color(rgb(p.text)))
        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
            this.refresh_ai_usage(window, cx);
        }))
        .child(refresh_icon(shell.usage_store.refreshing, px(12.), &p));

    let mcp_active = shell.ui_prefs.mcp.enabled && shell.services.bridge.is_ok();
    let right_status = div()
        .flex()
        .items_center()
        .gap_2()
        .type_role(TypeRole::Secondary)
        .text_color(rgb(p.muted))
        .when(shell.usage_store.refreshing, |d| {
            d.child(
                div()
                    .px_1p5()
                    .py(px(1.))
                    .corner_sm()
                    .bg(with_alpha(p.accent, 0.12))
                    .type_role(TypeRole::Micro)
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
                .corner_sm()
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
        .h(ui_rem(USAGE_BAR_HEIGHT))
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
                .type_role(TypeRole::Secondary)
                .child(
                    Icon::new(agent_icon(&AgentId::BuiltIn(agent)))
                        .size_3()
                        .text_color(rgb(tint)),
                )
                .child(
                    div()
                        .w(px(30.))
                        .child(progress_track(fill, fill_color, 5., p)),
                )
                .child(
                    div()
                        .text_color(rgb(p.text))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(summary_text),
                )
                .into_any_element(),
        );
    }

    if out.is_empty() {
        out.push(
            div()
                .type_role(TypeRole::Secondary)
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

/// Renders the Orca dual-panel floating popover: Left overview card + optional Right detail flyout.
fn render_dual_popover(
    shell: &Shell,
    providers: &[BuiltInAgent],
    p: &Palette,
    cx: &mut Context<Shell>,
) -> Div {
    let left = render_left_overview_card(shell, providers, p, Some(LEFT_PANEL_WIDTH), cx);
    let right = shell.usage_popover_provider.map(|provider| {
        render_right_detail_card(shell, provider, p, Some(RIGHT_PANEL_WIDTH), cx)
    });

    div()
        .flex()
        .items_end()
        .gap_2()
        .child(left)
        .children(right)
}

/// Usage panel body for the right dock: overview card plus the open provider's detail, full width.
pub fn render_usage_panel(shell: &Shell, cx: &mut Context<Shell>) -> Div {
    let p = palette(cx);
    let providers = shell.usage_tracked_providers();
    let detail = shell
        .usage_popover_provider
        .map(|provider| render_right_detail_card(shell, provider, &p, None, cx));
    div().flex_1().min_h_0().child(
        div()
            .id("usage-panel")
            .size_full()
            .overflow_y_scroll()
            .p_2()
            .flex()
            .flex_col()
            .gap_2()
            .child(render_left_overview_card(shell, &providers, &p, None, cx))
            .children(detail),
    )
}

fn render_left_overview_card(
    shell: &Shell,
    providers: &[BuiltInAgent],
    p: &Palette,
    width: Option<f32>,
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
                        .type_role(TypeRole::SectionTitle)
                        .text_color(rgb(p.text))
                        .child("Usage"),
                )
                .child(
                    div()
                        .type_role(TypeRole::Secondary)
                        .text_color(rgb(p.muted))
                        .child("· all agents"),
                )
                .child(
                    div()
                        .id("pop-usage-refresh")
                        .w(px(22.))
                        .h(px(22.))
                        .corner_sm()
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_color(rgb(p.muted))
                        .cursor_pointer()
                        .hover(|s| s.bg(rgb(p.hover)).text_color(rgb(p.text)))
                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                            this.refresh_ai_usage(window, cx);
                        }))
                        .child(refresh_icon(shell.usage_store.refreshing, px(12.), p)),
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
    .mb_2p5();

    let rows = providers.iter().map(|&agent| {
        let selected = shell.usage_popover_provider == Some(agent);
        let acct_id = shell.ui_prefs.ai_agents.active_account_id(agent);
        let acct_label = shell.ui_prefs.ai_agents.active_account_label(agent);
        let snap = shell.usage_store.get(agent, acct_id);
        let reset = snap.and_then(snapshot_reset_caption);

        let metrics_el = match snap {
            Some(s) if !s.windows.is_empty() => {
                if detailed {
                    let mut lines = Vec::new();
                    for pair in s.windows.chunks(2) {
                        lines.push(
                            div()
                                .flex()
                                .items_center()
                                .gap_3()
                                .children(
                                    pair.iter().map(|w| render_inline_metric_chip(w, mode, true, p)),
                                ),
                        );
                    }
                    div().flex().flex_col().gap_1().children(lines).into_any_element()
                } else {
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_3()
                        .children(
                            s.windows
                                .iter()
                                .take(2)
                                .map(|w| render_inline_metric_chip(w, mode, false, p)),
                        )
                        .into_any_element()
                }
            }
            Some(s) => div()
                .type_role(TypeRole::Secondary)
                .text_color(rgb(p.muted))
                .child(format_snapshot_compact(s, mode))
                .into_any_element(),
            None => div()
                .type_role(TypeRole::Secondary)
                .text_color(rgb(p.muted))
                .child("Waiting for usage…")
                .into_any_element(),
        };

        div()
            .id(("pop-usage-agent", agent as usize))
            .px_2p5()
            .py_2p5()
            .corner_lg()
            .when(selected, |d| d.bg(rgb(p.selected)))
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .cursor_pointer()
            .hover(|s| s.bg(rgb(p.hover)))
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                if this.usage_popover_provider == Some(agent) {
                    this.usage_popover_provider = None;
                } else {
                    this.usage_popover_provider = Some(agent);
                }
                cx.notify();
            }))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap_1p5()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .child(agent_icon_tile(agent, 20., 11.))
                            .child(
                                div()
                                    .type_role(TypeRole::Body)
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(p.text))
                                    .child(agent.display_name()),
                            )
                            .when(acct_label != "System", |d| {
                                d.child(
                                    div()
                                        .type_role(TypeRole::Secondary)
                                        .text_color(rgb(p.muted))
                                        .child(format!("· {acct_label}")),
                                )
                            })
                            .when_some(reset, |d, r| {
                                d.child(
                                    div()
                                        .type_role(TypeRole::Secondary)
                                        .text_color(rgb(p.muted))
                                        .truncate()
                                        .child(r),
                                )
                            }),
                    )
                    .child(div().pl(px(26.)).child(metrics_el)),
            )
            .child(
                Icon::new(IconName::ChevronRight)
                    .size_3p5()
                    .text_color(rgb(p.muted)),
            )
    });

    div()
        .map(|d| match width {
            Some(w) => d.w(ui_rem(w)),
            None => d.w_full(),
        })
        .corner_lg()
        .bg(rgb(p.popover))
        .border_1()
        .border_color(rgb(p.popover_border))
        .shadow_lg()
        .overflow_hidden()
        .flex()
        .flex_col()
        .child(
            div()
                .p_3()
                .flex()
                .flex_col()
                .child(header)
                .child(density_bar)
                .child(div().flex().flex_col().gap_1().children(rows)),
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

/// Right flyout detail card matching Orca's per-provider breakdown + inline account switcher.
fn render_right_detail_card(
    shell: &Shell,
    provider: BuiltInAgent,
    p: &Palette,
    width: Option<f32>,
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
    let active_acct = accounts
        .iter()
        .find(|a| a.id == active_id)
        .or_else(|| accounts.first());
    let snap = shell.usage_store.get(provider, active_id);
    let updated_caption = format_updated_ago(snap.map(|s| s.fetched_at_secs));
    let show_accounts_list =
        supports_multi_account(provider) && (accounts.len() > 1 || provider != BuiltInAgent::Antigravity);

    let mode_toggle = Button::new("pop-right-mode-toggle")
        .label(format!("{} ↑↓", mode.short_label()))
        .xsmall()
        .ghost()
        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
            this.toggle_usage_display_mode(cx);
        }));

    let bars_content = match snap {
        Some(s) if !s.windows.is_empty() => {
            let sync_note = (provider == BuiltInAgent::ClaudeCode
                && s.status == UsageStatus::LocalActivityOnly)
                .then_some("Run Claude inside Manta to sync exact 5h & Weekly %.");
            div()
                .flex()
                .flex_col()
                .gap_2p5()
                .child(render_stacked_progress_rows(&s.windows, mode, 5., p))
                .when_some(sync_note, |d, note| {
                    d.child(
                        div()
                            .type_role(TypeRole::Secondary)
                            .text_color(rgb(p.muted))
                            .child(note),
                    )
                })
                .into_any_element()
        }
        Some(s) => div()
            .type_role(TypeRole::Secondary)
            .text_color(rgb(p.muted))
            .child(format_snapshot_compact(s, mode))
            .into_any_element(),
        None => div()
            .type_role(TypeRole::Secondary)
            .text_color(rgb(p.muted))
            .child("Not checked yet — click Refresh.")
            .into_any_element(),
    };

    let mut card = div()
        .map(|d| match width {
            Some(w) => d.w(ui_rem(w)),
            None => d.w_full(),
        })
        .corner_lg()
        .bg(rgb(p.popover))
        .border_1()
        .border_color(rgb(p.popover_border))
        .shadow_lg()
        .overflow_hidden()
        .flex()
        .flex_col();

    if show_accounts_list {
        let acct_heading = active_acct
            .and_then(|a| a.email.clone())
            .or_else(|| active_acct.map(|a| a.label.clone()))
            .unwrap_or_else(|| "System default".to_string());

        let header = div()
            .px_4()
            .pt_3p5()
            .pb_2p5()
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(agent_icon_tile(provider, 22., 12.))
                    .child(
                        div()
                            .type_role(TypeRole::SectionTitle)
                            .text_color(rgb(p.text))
                            .child(provider.display_name()),
                    ),
            )
            .child(
                div()
                    .type_role(TypeRole::Secondary)
                    .text_color(rgb(p.muted))
                    .child(updated_caption),
            );

        let metrics_box = div()
            .mx_3()
            .p_3()
            .corner_lg()
            .bg(rgb(p.panel))
            .border_1()
            .border_color(rgb(p.border))
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .type_role(TypeRole::Body)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(p.text))
                            .truncate()
                            .child(acct_heading),
                    )
                    .child(mode_toggle),
            )
            .child(bars_content);

        let account_rows = accounts.into_iter().enumerate().map(|(idx, acct)| {
            let is_active = acct.id == active_id;
            let aid = acct.id.clone();
            let acct_snap = shell.usage_store.get(provider, &acct.id);
            let headline_pct = acct_snap.and_then(|s| headline_metric_badge(s, mode));
            let headline_bar = acct_snap.and_then(|s| {
                let w = s
                    .windows
                    .iter()
                    .find(|w| w.id.contains("week"))
                    .or_else(|| s.windows.first())?;
                Some((
                    visual_fill_fraction(w, mode),
                    meter_color(meter_tone(w), p),
                ))
            });
            let primary_title = if acct.is_system {
                acct.email
                    .clone()
                    .unwrap_or_else(|| "System default".to_string())
            } else {
                acct.email.clone().unwrap_or_else(|| acct.label.clone())
            };
            let secondary_sub = acct
                .organization
                .clone()
                .or_else(|| (!acct.is_system).then_some(acct.label.clone()))
                .or_else(|| acct.plan_type.clone());

            div()
                .id(("pop-flyout-acct", idx))
                .px_2p5()
                .py_2()
                .corner_md()
                .when(is_active, |d| d.bg(rgb(p.selected)))
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .cursor_pointer()
                .hover(|s| s.bg(rgb(p.hover)))
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                    this.switch_ai_account(provider, aid.clone(), window, cx);
                }))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .w(px(14.))
                                .flex_none()
                                .flex()
                                .items_center()
                                .justify_center()
                                .when(is_active, |d| {
                                    d.child(
                                        Icon::new(IconName::Check)
                                            .size_3p5()
                                            .text_color(rgb(p.text)),
                                    )
                                }),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .child(
                                    div()
                                        .type_role(TypeRole::Body)
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(rgb(p.text))
                                        .truncate()
                                        .child(primary_title),
                                )
                                .when_some(secondary_sub, |d, sub| {
                                    d.child(
                                        div()
                                            .type_role(TypeRole::Secondary)
                                            .text_color(rgb(p.muted))
                                            .truncate()
                                            .child(sub),
                                    )
                                }),
                        ),
                )
                .child(match (headline_bar, headline_pct) {
                    (Some((fill, col)), Some(val)) => div()
                        .flex_none()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(div().w(px(26.)).child(progress_track(fill, col, 4., p)))
                        .child(
                            div()
                                .type_role(TypeRole::Secondary)
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(p.text))
                                .child(val),
                        )
                        .into_any_element(),
                    _ => div()
                        .flex_none()
                        .type_role(TypeRole::Secondary)
                        .text_color(rgb(p.muted))
                        .child("Not checked")
                        .into_any_element(),
                })
        });

        let accounts_section = div()
            .px_3()
            .pt_3()
            .pb_2p5()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .px_1()
                    .pb_1()
                    .flex()
                    .items_center()
                    .justify_between()
                    .type_role(TypeRole::Secondary)
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(p.muted))
                    .child("Accounts")
                    .child(mode.short_label()),
            )
            .children(account_rows);

        card = card
            .child(header)
            .child(metrics_box)
            .child(accounts_section)
            .child(div().h(px(1.)).bg(rgb(p.border)))
            .child(div().p_1p5().child(popover_footer_link(
                "pop-right-manage-accounts",
                "Manage Accounts…",
                p,
                cx.listener(move |this, _: &ClickEvent, window, cx| {
                    this.set_usage_popover_open(false, cx);
                    this.open_settings_route(SettingsRoute::agent_detail(provider), window, cx);
                }),
            )));
    } else {
        // Streamlined detail card (e.g. Antigravity Screenshot 2 style).
        let header = div()
            .flex()
            .items_start()
            .justify_between()
            .gap_2()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(agent_icon_tile(provider, 22., 12.))
                            .child(
                                div()
                                    .type_role(TypeRole::SectionTitle)
                                    .text_color(rgb(p.text))
                                    .child(provider.display_name()),
                            ),
                    )
                    .child(
                        div()
                            .type_role(TypeRole::Secondary)
                            .text_color(rgb(p.muted))
                            .child(updated_caption),
                    ),
            )
            .child(mode_toggle);

        card = card.child(
            div()
                .p_4()
                .flex()
                .flex_col()
                .gap_4()
                .child(header)
                .child(bars_content),
        );
    }

    card
}

fn render_inline_metric_chip(
    w: &UsageWindow,
    mode: UsageDisplayMode,
    show_bar: bool,
    p: &Palette,
) -> Div {
    let fill = visual_fill_fraction(w, mode);
    let color = meter_color(meter_tone(w), p);
    let val = format_window_value(w, mode);

    div()
        .flex()
        .items_center()
        .gap_1p5()
        .type_role(TypeRole::Secondary)
        .child(div().text_color(rgb(p.muted)).child(w.label.clone()))
        .when(show_bar, |d| {
            d.child(div().w(px(28.)).child(progress_track(fill, color, 4., p)))
        })
        .child(
            div()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(p.text))
                .child(val),
        )
}

fn format_updated_ago(fetched_at_secs: Option<i64>) -> String {
    let Some(ts) = fetched_at_secs else {
        return "Not checked".to_string();
    };
    let delta = now_unix_secs().saturating_sub(ts);
    if delta < 60 {
        "Updated just now".to_string()
    } else if delta < 3600 {
        format!("Updated {}m ago", delta / 60)
    } else {
        format!("Updated {}h ago", delta / 3600)
    }
}

fn popover_footer_link(
    id: &'static str,
    label: &'static str,
    p: &Palette,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    div()
        .id(id)
        .px_2p5()
        .py_2()
        .corner_md()
        .flex()
        .items_center()
        .justify_between()
        .type_role(TypeRole::Body)
        .text_color(rgb(p.text))
        .cursor_pointer()
        .hover(|s| s.bg(rgb(p.hover)))
        .on_click(on_click)
        .child(label)
        .child(
            Icon::new(IconName::ChevronRight)
                .size_3p5()
                .text_color(rgb(p.muted)),
        )
}
