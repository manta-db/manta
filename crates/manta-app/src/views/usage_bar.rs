//! Orca-style Bottom Usage Status Bar (`28px`) and anchored Floating Usage Popover:
//! - Shows compact live 5h / weekly / model-group usage across detected AI agents.
//! - Clicking the bar opens a floating `356px` popover with `Used ↑↓` / `Left ↑↓` toggle,
//!   `[ Detailed | Compact ]` segmented switch, inline 2-click Quick Account Switcher, and
//!   direct footer links to `Usage & Limits` and `AI Provider Accounts` in Full-Page Settings.

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::popover::Popover;
use gpui_kit::component::{Icon, Selectable as _, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use manta_app::settings_state::{SettingsRoute, SettingsSection};
use manta_app::ui::brand::agent_icon;
use manta_app::ui::chrome::segmented_switch;
use manta_app::ui::components::pill;
use manta_app::ui::prefs::UsagePopoverDensity;
use manta_app::ui::theme_runtime::{palette, with_alpha};
use manta_app::ui::tokens::Palette;
use manta_app::usage_state::{
    bar_fill_fraction, format_snapshot_compact, format_window_value, is_warning_usage,
    snapshot_reset_caption,
};
use manta_core::agent::{AgentId, BuiltInAgent};
use manta_core::agent_account::{current_user_home, resolve_provider_accounts};
use manta_core::agent_usage::{UsageStatus, UsageWindow};

use crate::panes::Shell;

pub const USAGE_BAR_HEIGHT: f32 = 28.;
const POPOVER_WIDTH: f32 = 356.;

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
                        .text_size(px(11.))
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
        .w(px(20.))
        .h(px(20.))
        .rounded(px(4.))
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
        .gap_2p5()
        .text_size(px(11.))
        .text_color(rgb(p.muted))
        .when(shell.usage_store.refreshing, |d| d.child("Updating…"))
        .child(
            div()
                .id("usage-bar-mcp-link")
                .flex()
                .items_center()
                .gap_1p5()
                .px_1p5()
                .py(px(1.))
                .rounded(px(4.))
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
                    "MCP Bridge · Ready"
                } else {
                    "MCP Bridge · Off"
                }),
        );

    div()
        .h(px(USAGE_BAR_HEIGHT))
        .flex_none()
        .px_2p5()
        .bg(rgb(p.sidebar))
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
                    .text_size(px(11.))
                    .text_color(rgb(p.border))
                    .child("|")
                    .into_any_element(),
            );
        }
        shown += 1;

        let summary_text = snap
            .windows
            .iter()
            .take(4)
            .map(|w| format!("{} {}", w.label, format_window_value(w, mode)))
            .collect::<Vec<_>>()
            .join(" · ");

        let primary_bar = snap
            .windows
            .iter()
            .filter_map(|w| bar_fill_fraction(w, mode).map(|f| (f, w.used_percent.unwrap_or(0))))
            .max_by(|a, b| a.1.cmp(&b.1));

        out.push(
            div()
                .flex()
                .items_center()
                .gap_1p5()
                .text_size(px(11.))
                .child(
                    Icon::new(agent_icon(&AgentId::BuiltIn(agent)))
                        .size_3()
                        .text_color(rgb(p.text)),
                )
                .when_some(primary_bar, |d, (frac, used)| {
                    d.child(
                        div()
                            .w(px(22.))
                            .h(px(4.))
                            .rounded_full()
                            .bg(rgb(p.border))
                            .overflow_hidden()
                            .child(
                                div()
                                    .h_full()
                                    .w(relative(frac))
                                    .rounded_full()
                                    .bg(rgb(if is_warning_usage(used) {
                                        p.warning
                                    } else {
                                        p.text
                                    })),
                            ),
                    )
                })
                .child(
                    div()
                        .text_color(rgb(p.text))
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
        .bg(rgb(p.panel))
        .border_1()
        .border_color(rgb(p.border))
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
                        .text_size(px(12.5))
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
                        .p_1()
                        .rounded(px(4.))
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
    .mb_2();

    let rows = providers.iter().map(|&agent| {
        let acct_id = shell.ui_prefs.ai_agents.active_account_id(agent);
        let acct_label = shell.ui_prefs.ai_agents.active_account_label(agent);
        let snap = shell.usage_store.get(agent, acct_id);
        let reset = snap.and_then(snapshot_reset_caption);

        let metrics_el = match snap {
            Some(s) if !s.windows.is_empty() => {
                let take_n = if detailed { s.windows.len() } else { 2 };
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_x_3()
                    .gap_y_1()
                    .children(
                        s.windows
                            .iter()
                            .take(take_n)
                            .map(|w| render_window_chip(w, mode, detailed, p)),
                    )
                    .into_any_element()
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
            .px_2p5()
            .py_2()
            .rounded(px(8.))
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .cursor_pointer()
            .hover(|s| s.bg(rgb(p.hover)))
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                this.usage_popover_provider = Some(agent);
                cx.notify();
            }))
            .child(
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
                            .gap_1p5()
                            .text_size(px(12.))
                            .child(
                                Icon::new(agent_icon(&AgentId::BuiltIn(agent)))
                                    .size_3p5()
                                    .text_color(rgb(p.text)),
                            )
                            .child(
                                div()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(p.text))
                                    .child(agent.display_name()),
                            )
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .text_color(rgb(p.muted))
                                    .child(format!("· {acct_label}")),
                            )
                            .when_some(reset, |d, r| {
                                d.child(
                                    div()
                                        .text_size(px(11.))
                                        .text_color(rgb(p.muted))
                                        .truncate()
                                        .child(r),
                                )
                            }),
                    )
                    .child(metrics_el),
            )
            .child(
                Icon::new(IconName::ChevronRight)
                    .size_3p5()
                    .text_color(rgb(p.muted)),
            )
    });

    div()
        .flex()
        .flex_col()
        .child(
            div()
                .p_3()
                .flex()
                .flex_col()
                .child(header)
                .child(density_bar)
                .child(div().flex().flex_col().gap_0p5().children(rows)),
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
        .mb_2()
        .child(
            div()
                .id("pop-switcher-back")
                .px_1()
                .py_0p5()
                .rounded(px(5.))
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
                .text_size(px(11.))
                .text_color(rgb(p.muted))
                .child("Click to switch"),
        );

    let rows = accounts.into_iter().enumerate().map(|(idx, acct)| {
        let is_active = acct.id == active_id;
        let aid = acct.id.clone();
        let summary = shell
            .usage_store
            .get(provider, &acct.id)
            .map(|s| format_snapshot_compact(s, mode));

        div()
            .id(("pop-acct-row", idx))
            .px_2p5()
            .py_2()
            .rounded(px(8.))
            .when(is_active, |d| {
                d.bg(rgb(p.selected))
                    .border_1()
                    .border_color(rgb(p.border))
            })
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
                    .flex_col()
                    .gap_0p5()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .child(
                                div()
                                    .w(px(7.))
                                    .h(px(7.))
                                    .rounded_full()
                                    .bg(rgb(if is_active { p.success } else { p.border })),
                            )
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(p.text))
                                    .child(acct.label),
                            )
                            .when_some(acct.plan_type, |d, plan| {
                                d.child(pill(plan, None, p.muted, with_alpha(p.muted, 0.16)))
                            }),
                    )
                    .when_some(acct.email, |d, email| {
                        d.child(
                            div()
                                .text_size(px(11.))
                                .text_color(rgb(p.muted))
                                .truncate()
                                .child(email),
                        )
                    }),
            )
            .when_some(summary, |d, txt| {
                d.child(
                    div()
                        .flex_none()
                        .text_size(px(11.))
                        .text_color(rgb(p.muted))
                        .child(txt),
                )
            })
    });

    div()
        .flex()
        .flex_col()
        .child(
            div()
                .p_3()
                .flex()
                .flex_col()
                .child(header)
                .child(div().flex().flex_col().gap_1().children(rows)),
        )
        .child(div().h(px(1.)).bg(rgb(p.border)))
        .child(div().p_1p5().child(popover_footer_link(
            "pop-link-add-account",
            "+ Add Account or configure CLI…",
            p,
            cx.listener(move |this, _: &ClickEvent, window, cx| {
                this.set_usage_popover_open(false, cx);
                this.open_settings_route(SettingsRoute::agent_detail(provider), window, cx);
            }),
        )))
}

fn render_window_chip(
    w: &UsageWindow,
    mode: manta_app::ui::prefs::UsageDisplayMode,
    detailed: bool,
    p: &Palette,
) -> Div {
    let frac = bar_fill_fraction(w, mode);
    let warn = w.used_percent.is_some_and(is_warning_usage);
    let val = format_window_value(w, mode);

    div()
        .flex()
        .items_center()
        .gap_1p5()
        .text_size(px(11.))
        .child(div().text_color(rgb(p.muted)).child(w.label.clone()))
        .when(detailed, |d| {
            d.when_some(frac, |d, f| {
                d.child(
                    div()
                        .w(px(32.))
                        .h(px(4.))
                        .rounded_full()
                        .bg(rgb(p.border))
                        .overflow_hidden()
                        .child(
                            div()
                                .h_full()
                                .w(relative(f))
                                .rounded_full()
                                .bg(rgb(if warn { p.warning } else { p.text })),
                        ),
                )
            })
        })
        .child(
            div()
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgb(p.text))
                .child(val),
        )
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
        .py_1p5()
        .rounded(px(7.))
        .flex()
        .items_center()
        .justify_between()
        .text_size(px(12.))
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
