//! The plan of an Explain: a bar (Diagram / Tree / Raw, the timing summary, Copy) above one of
//! three views. The diagram draws tinted cards in a top-down tree joined by curved
//! connectors; Tree is an indented list with every condition; Raw is the engine's own output.

use manta_app::i18n::tr;
use manta_app::trf;
use manta_app::ui::chrome::CornerExt as _;
use std::cell::Cell;
use std::ops::Range;
use std::rc::Rc;

use gpui_kit::assets::IconName;
use manta_app::ui::button::{ButtonSize, MantaButton};
use gpui_kit::component::{Icon, Sizable as _, Theme};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use manta_app::explain::compare::{
    ComparedRow, DeltaVerdict, NodeDiff, PlanComparison, PlanHistory, compare_plans,
    format_comparison_text,
};
use manta_app::explain::format::{card_lines, fmt_cost, fmt_ms, fmt_rows, fmt_share};
use manta_app::explain::layout::{
    AUTO_FIT_MIN, CARD_H, WheelDelta, ZOOM_STEP, card_width_with, diagram, fit_zoom, is_click,
    step_zoom, wheel_zoom_steps,
};
use manta_app::explain::{Plan, Severity};
use manta_app::ui::chrome::{TypeStyleExt, empty_state, segmented_switch, sub_strip_frame, ui_rem};
use manta_app::ui::components::{composite, icon_button};
use manta_app::ui::shortcuts::CloseOverlay;
use manta_app::ui::theme_runtime::{
    current_ui_prefs, mono_font, mono_font_size, palette, ui_scale_factor,
};
use manta_app::ui::tokens::{Palette, TypeRole};

use crate::views::data_grid::{self, WheelGlide, column_widths_with_metrics};

/// The plan was copied to the clipboard; the Query tab says so in its status line.
pub struct PlanCopied;

/// Which view of the plan is shown.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum PlanTab {
    Diagram,
    Tree,
    Raw,
    Compare,
}

pub struct PlanPanel {
    plan: Plan,
    /// Per-tab baseline and current snapshot history for Compare mode.
    history: PlanHistory,
    /// Cached diff between `history.baseline` and `history.current` when both exist.
    comparison: Option<PlanComparison>,
    /// Width every card of this plan shares (at 100 %).
    card_w: f32,
    tab: PlanTab,
    /// Diagram zoom (1.0 = 100 %).
    zoom: f32,
    scroll: ScrollHandle,
    raw_list: UniformListScrollHandle,
    raw_wheel: WheelGlide,
    raw_h: ScrollHandle,
    compare_left_scroll: ScrollHandle,
    compare_right_scroll: ScrollHandle,
    /// The card whose details show on the right, as an index into `Plan::rows()` order (the
    /// diagram places cards in that order too).
    selected: Option<usize>,
    /// Focused by a press on the diagram, so Esc reaches the panel.
    focus: FocusHandle,
    /// The diagram viewport's size, captured while painting (zero before the first frame).
    viewport: Rc<Cell<(f32, f32)>>,
    /// A press on empty space: where it started and the scroll offset then. Moving pans;
    /// releasing where it started (a click) clears the selection.
    drag: Option<(Point<Pixels>, Point<Pixels>)>,
    /// Touchpad pixels of Ctrl+wheel not yet turned into a zoom step.
    wheel_carry: f32,
    /// Fit a new plan that is wider than its viewport, once the viewport is known.
    auto_fit: bool,
}

/// Width of the detail panel.
const DETAIL_W: f32 = 260.;

impl EventEmitter<PlanCopied> for PlanPanel {}

/// The colour of a severity: High = danger, Medium = warning, Low = success, else muted.
pub fn severity_color(p: &Palette, severity: Severity) -> u32 {
    match severity {
        Severity::High => p.danger,
        Severity::Medium => p.warning,
        Severity::Low => p.success,
        Severity::Neutral => p.muted,
    }
}

/// Sum of glyph advances of `text` in `font` at `size` (no kerning; close enough to size a card).
fn text_width(ts: &TextSystem, font: &Font, size: f32, text: &str) -> f32 {
    let id = ts.resolve_font(font);
    text.chars()
        .map(|c| {
            ts.advance(id, px(size), c)
                .map_or(size * 0.6, |a| a.width.as_f32())
        })
        .sum()
}

/// [`card_width_with`] measuring the card's fonts: the bold 12 px operation, the 9.5 px
/// badge and the 10.5 px monospace numbers.
fn measured_card_width(plan: &Plan, cx: &App) -> f32 {
    let ts = cx.text_system();
    let theme = Theme::global(cx);
    let mut bold = font(theme.font_family.clone());
    bold.weight = FontWeight::SEMIBOLD;
    let regular = font(theme.font_family.clone());
    let mono = text_width(ts, &font(theme.mono_font_family.clone()), 10.5, "m");
    card_width_with(plan, mono, &|s| text_width(ts, &bold, 12., s), &|s| {
        text_width(ts, &regular, 9.5, s)
    })
}

impl PlanPanel {
    pub fn new(history: PlanHistory, initial_tab: PlanTab, cx: &mut Context<Self>) -> Self {
        let plan = history
            .current
            .as_ref()
            .map(|s| s.plan.clone())
            .unwrap_or_default();
        let tab = if initial_tab == PlanTab::Compare && !history.has_baseline() {
            PlanTab::Diagram
        } else {
            initial_tab
        };
        let mut panel = Self {
            card_w: measured_card_width(&plan, cx),
            plan,
            history,
            comparison: None,
            tab,
            zoom: 1.0,
            scroll: ScrollHandle::new(),
            raw_list: UniformListScrollHandle::new(),
            raw_wheel: WheelGlide::default(),
            raw_h: ScrollHandle::new(),
            compare_left_scroll: ScrollHandle::new(),
            compare_right_scroll: ScrollHandle::new(),
            selected: None,
            focus: cx.focus_handle(),
            viewport: Rc::default(),
            drag: None,
            wheel_carry: 0.,
            auto_fit: true,
        };
        panel.recompute_comparison();
        panel
    }

    /// Exports the panel's baseline history and active tab so the Query tab can preserve them
    /// across subsequent query runs and Explain retries.
    pub fn export_history(&self) -> (PlanHistory, PlanTab) {
        (self.history.clone(), self.tab)
    }

    fn recompute_comparison(&mut self) {
        self.comparison = match (&self.history.baseline, &self.history.current) {
            (Some(base), Some(cur)) if !self.history.waiting_for_next_run() => {
                Some(compare_plans(&base.snapshot, cur))
            }
            _ => None,
        };
    }

    fn toggle_pin_current(&mut self, cx: &mut Context<Self>) {
        self.history.toggle_pin_current();
        self.recompute_comparison();
        if !self.history.has_baseline() && self.tab == PlanTab::Compare {
            self.tab = PlanTab::Diagram;
        }
        cx.notify();
    }

    fn toggle_pin_baseline(&mut self, cx: &mut Context<Self>) {
        self.history.toggle_pin_baseline();
        cx.notify();
    }

    fn clear_baseline(&mut self, cx: &mut Context<Self>) {
        self.history.clear_baseline();
        self.comparison = None;
        if self.tab == PlanTab::Compare {
            self.tab = PlanTab::Diagram;
        }
        cx.notify();
    }

    /// Selects a card (or clears the selection) and takes keyboard focus, so Esc closes the
    /// panel. Prevents the default, so the Query tab does not move focus back to its editor.
    fn select(&mut self, index: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        self.selected = index;
        self.take_focus(window, cx);
        cx.notify();
    }

    /// Takes keyboard focus (so Esc reaches the panel) and prevents the default, so the Query
    /// tab does not move focus back to its editor.
    fn take_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus.focus(window, cx);
        window.prevent_default();
    }

    /// Whether keyboard focus is inside the panel (the Query tab takes it back before
    /// replacing the panel, so focus never ends up nowhere).
    pub fn has_focus(&self, window: &Window, cx: &App) -> bool {
        self.focus.contains_focused(window, cx)
    }

    fn set_tab(&mut self, tab: PlanTab, cx: &mut Context<Self>) {
        self.tab = tab;
        cx.notify();
    }

    /// Changes the zoom by `delta` (0 resets it to 100 %).
    fn zoom_by(&mut self, delta: f32, cx: &mut Context<Self>) {
        self.zoom = if delta == 0. {
            1.
        } else {
            step_zoom(self.zoom, delta)
        };
        cx.notify();
    }

    /// The largest zoom (at most 100 %) that shows the whole diagram, scrolled to its origin.
    fn fit(&mut self, cx: &mut Context<Self>) {
        let viewport = self.viewport.get();
        if viewport.0 > 0. {
            let d = diagram(&self.plan, self.card_w);
            self.zoom = fit_zoom((d.width, d.height), viewport);
            self.scroll.set_offset(point(px(0.), px(0.)));
        }
        cx.notify();
    }

    /// On the first frame that knows the viewport: fit a plan wider than it, never below
    /// [`AUTO_FIT_MIN`]; until then, ask for another frame.
    fn apply_auto_fit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.auto_fit || self.tab != PlanTab::Diagram {
            return;
        }
        let viewport = self.viewport.get();
        if viewport.0 <= 0. {
            cx.on_next_frame(window, |_, _, cx| cx.notify());
            return;
        }
        self.auto_fit = false;
        let d = diagram(&self.plan, self.card_w);
        if d.width > viewport.0 {
            self.zoom = fit_zoom((d.width, d.height), viewport).max(AUTO_FIT_MIN);
        }
    }

    /// `−  100%  +  Fit`, floating at the diagram's bottom-right corner.
    fn render_zoom(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let p = palette(cx);
        div()
            .id("plan-zoom")
            .absolute()
            .right_3()
            .bottom_3()
            // Presses on the controls never reach the diagram underneath (no pan, no deselect).
            .occlude()
            .flex()
            .items_center()
            .gap_0p5()
            .px_1()
            .py_0p5()
            .corner_md()
            .bg(rgb(p.tabbar))
            .border_1()
            .border_color(rgb(p.border))
            .type_role(TypeRole::Secondary)
            .child(
                icon_button("plan-zoom-out", IconName::ZoomOut, tr("Zoom out"))
                    .size(ButtonSize::IconSm)
                    .on_click(
                        cx.listener(|this, _: &ClickEvent, _, cx| this.zoom_by(-ZOOM_STEP, cx)),
                    ),
            )
            .child(
                MantaButton::new("plan-zoom-reset")
                    .label(format!("{:.0}%", self.zoom * 100.))
                    .ghost()
                    .size(ButtonSize::Compact)
                    .tooltip(tr("Reset to 100%"))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.zoom_by(0., cx))),
            )
            .child(
                icon_button("plan-zoom-in", IconName::ZoomIn, tr("Zoom in"))
                    .size(ButtonSize::IconSm)
                    .on_click(
                        cx.listener(|this, _: &ClickEvent, _, cx| this.zoom_by(ZOOM_STEP, cx)),
                    ),
            )
            .child(div().w(px(1.)).h(px(14.)).mx_0p5().bg(rgb(p.border)))
            .child(
                MantaButton::new("plan-zoom-fit")
                    .icon(Icon::new(IconName::Maximize2))
                    .label(tr("Fit"))
                    .ghost()
                    .size(ButtonSize::Compact)
                    .tooltip(tr("Show the whole plan"))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.fit(cx))),
            )
    }

    fn copy(&mut self, cx: &mut Context<Self>) {
        let text = if self.tab == PlanTab::Compare
            && let (Some(base), Some(cur), Some(cmp)) =
                (&self.history.baseline, &self.history.current, &self.comparison)
        {
            format_comparison_text(&base.snapshot, cur, base.pinned, cmp)
        } else {
            self.plan.raw.clone()
        };
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        cx.emit(PlanCopied);
    }

    /// Diagram / Tree / Raw (plus Compare once a baseline exists) as one segmented control.
    fn render_tabs(&self, cx: &mut Context<Self>) -> Div {
        let p = palette(cx);
        let segment = |id: &'static str, label: String, tab: PlanTab| {
            MantaButton::new(id)
                .label(label)
                .ghost()
                .size(ButtonSize::Compact)
                .selected(self.tab == tab)
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.set_tab(tab, cx)))
        };
        let mut items = vec![
            segment("plan-tab-diagram", tr("Diagram").into(), PlanTab::Diagram),
            segment("plan-tab-tree", tr("Tree").into(), PlanTab::Tree),
            segment("plan-tab-raw", tr("Raw").into(), PlanTab::Raw),
        ];
        if self.history.has_baseline() {
            let label = match self.comparison.as_ref().map(PlanComparison::notable_change_count) {
                Some(n) if n > 0 => trf!("Compare ({count})", count = n),
                _ => tr("Compare").into(),
            };
            items.push(segment("plan-tab-compare", label, PlanTab::Compare));
        }
        segmented_switch(&p, items)
    }

    fn render_bar(&self, cx: &mut Context<Self>) -> Div {
        let p = palette(cx);
        let current_pinned = self.history.is_current_pinned();
        let copy_tip = if self.tab == PlanTab::Compare {
            tr("Copy comparison summary")
        } else {
            tr("Copy the plan")
        };
        sub_strip_frame(&p)
            .overflow_hidden()
            .type_role(TypeRole::Secondary)
            .child(self.render_tabs(cx))
            .child(
                MantaButton::new("plan-pin-current")
                    .icon(Icon::new(if current_pinned {
                        IconName::PinOff
                    } else {
                        IconName::Pin
                    }))
                    .label(if current_pinned {
                        tr("Pinned")
                    } else {
                        tr("Pin baseline")
                    })
                    .ghost()
                    .selected(current_pinned)
                    .tooltip(if current_pinned {
                        tr("Unpin baseline (resume comparing with previous run)")
                    } else {
                        tr("Pin current plan as baseline for future Explain runs")
                    })
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.toggle_pin_current(cx)
                    })),
            )
            .when(!self.history.has_baseline(), |d| {
                d.child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_color(rgb(p.muted))
                        .child(tr("Run EXPLAIN again to compare")),
                )
            })
            .when_some(self.plan.summary.clone(), |d, summary| {
                d.child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_color(rgb(p.muted))
                        .child(summary),
                )
            })
            .child(div().flex_1())
            .child(
                icon_button("plan-copy", IconName::Copy, copy_tip)
                    .size(ButtonSize::IconSm)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.copy(cx))),
            )
    }

    /// Cards in a top-down tree, tinted by severity, joined by curved connectors with
    /// arrowheads painted underneath. Scrolls both ways.
    fn render_diagram(&self, cx: &mut Context<Self>) -> AnyElement {
        let p = palette(cx);
        let mono = mono_font(cx);
        let (z, card_w) = (self.zoom, self.card_w);
        let layout = diagram(&self.plan, card_w);
        let at = |v: f32| px(v * z);
        // Parent bottom-centre → child top-centre, at 100 %.
        let edges: Vec<((f32, f32), (f32, f32))> = layout
            .boxes
            .iter()
            .filter_map(|b| {
                let parent = &layout.boxes[b.parent?];
                Some((
                    (parent.x + card_w / 2., parent.y + CARD_H),
                    (b.x + card_w / 2., b.y),
                ))
            })
            .collect();
        let stroke = rgb(composite(p.muted, 0.55, p.panel));
        let connectors = canvas(
            |_, _, _| {},
            move |bounds, (), window, _| {
                let o = bounds.origin;
                let pt = |x: f32, y: f32| point(o.x + px(x * z), o.y + px(y * z));
                for &((x1, y1), (x2, y2)) in &edges {
                    let mid = (y1 + y2) / 2.;
                    let mut curve = PathBuilder::stroke(px(1.4 * z));
                    curve.move_to(pt(x1, y1));
                    curve.cubic_bezier_to(pt(x2, y2), pt(x1, mid), pt(x2, mid));
                    let mut head = PathBuilder::stroke(px(1.4 * z));
                    head.move_to(pt(x2 - 4., y2 - 5.));
                    head.line_to(pt(x2, y2));
                    head.line_to(pt(x2 + 4., y2 - 5.));
                    for path in [curve.build(), head.build()].into_iter().flatten() {
                        window.paint_path(path, stroke);
                    }
                }
            },
        )
        .absolute()
        .size_full();
        let cards = layout.boxes.iter().enumerate().map(|(i, b)| {
            let lines = card_lines(b.node);
            let color = severity_color(&p, b.node.severity);
            let mono_line = |text: String| {
                div()
                    .truncate()
                    .font_family(mono.clone())
                    .text_size(px(10.5 * z))
                    .text_color(rgb(p.muted))
                    .child(text)
            };
            div()
                .id(("plan-card", i))
                .absolute()
                .left(at(b.x))
                .top(at(b.y))
                .w(px(card_w * z))
                .h(px(CARD_H * z))
                .flex()
                .flex_col()
                .px(px(10. * z))
                .py(px(7. * z))
                .rounded(px(8. * z))
                .border_1()
                .border_color(rgb(color))
                .bg(rgb(composite(color, 0.13, p.panel)))
                .hover(|s| s.bg(rgb(composite(color, 0.20, p.panel))))
                .cursor_pointer()
                .overflow_hidden()
                .when(self.selected == Some(i), |d| {
                    d.border_2().border_color(rgb(p.accent))
                })
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _: &MouseDownEvent, window, cx| {
                        cx.stop_propagation();
                        this.select(Some(i), window, cx);
                    }),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6. * z))
                        .child(
                            div()
                                .flex_none()
                                .size(px(7. * z))
                                .rounded_full()
                                .bg(rgb(color)),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(px(12. * z))
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(lines.op),
                        )
                        .when_some(lines.badge, |d, badge| {
                            d.child(
                                div()
                                    .flex_none()
                                    .whitespace_nowrap()
                                    .px(px(5. * z))
                                    .rounded(px(4. * z))
                                    .text_size(px(9.5 * z))
                                    .text_color(rgb(p.danger))
                                    .bg(rgb(composite(p.danger, 0.18, p.panel)))
                                    .child(badge),
                            )
                        }),
                )
                .child(
                    div()
                        .pl(px(13. * z))
                        .truncate()
                        .text_size(px(11. * z))
                        .text_color(rgb(p.muted))
                        .child(lines.subject),
                )
                .child(div().pl(px(13. * z)).child(mono_line(lines.numbers)))
                .child(
                    div()
                        .pl(px(13. * z))
                        .flex()
                        .gap(px(6. * z))
                        .font_family(mono.clone())
                        .text_size(px(10.5 * z))
                        .when(!lines.time.is_empty(), |d| {
                            d.child(div().text_color(rgb(p.muted)).child(lines.time.clone()))
                        })
                        .when(!lines.time.is_empty() && lines.share.is_some(), |d| {
                            d.child(div().text_color(rgb(p.muted)).child("·"))
                        })
                        .when_some(lines.share, |d, share| {
                            d.child(
                                div()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(color))
                                    .child(share),
                            )
                        }),
                )
        });
        let viewport = self.viewport.clone();
        let probe = canvas(
            move |bounds, _, _| {
                viewport.set((bounds.size.width.as_f32(), bounds.size.height.as_f32()))
            },
            |_, _, _, _| {},
        )
        .absolute()
        .size_full();
        // The content box fills at least the viewport, so presses and wheel events on empty
        // space reach it before the scroll container.
        let content = div()
            .id("plan-canvas")
            .relative()
            .min_w_full()
            .min_h_full()
            .w(px(layout.width * z))
            .h(px(layout.height * z))
            // A press on empty space starts a pan; releasing it where it started clears the
            // selection (cards and the zoom controls stop the press first).
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, window, cx| {
                    this.take_focus(window, cx);
                    this.drag = Some((event.position, this.scroll.offset()));
                }),
            )
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                let Some((start, offset)) = this.drag else {
                    return;
                };
                if event.pressed_button == Some(MouseButton::Left) {
                    this.scroll.set_offset(offset + (event.position - start));
                    cx.notify();
                } else {
                    this.drag = None;
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, event: &MouseUpEvent, window, cx| {
                    let Some((start, _)) = this.drag.take() else {
                        return;
                    };
                    let at = |p: Point<Pixels>| (p.x.as_f32(), p.y.as_f32());
                    if is_click(at(start), at(event.position)) {
                        this.select(None, window, cx);
                    }
                }),
            )
            // Ctrl+wheel (Cmd+wheel on macOS) zooms instead of scrolling.
            .on_scroll(cx.listener(|this, event: &ScrollEvent, _, cx| {
                let m = &event.modifiers;
                let zoom_key = if cfg!(target_os = "macos") {
                    m.platform
                } else {
                    m.control
                };
                if !zoom_key {
                    return;
                }
                let delta = match event.delta {
                    ScrollDelta::Lines(lines) => WheelDelta::Lines(lines.y),
                    ScrollDelta::Pixels(pixels) => WheelDelta::Pixels(pixels.y.as_f32()),
                };
                let (steps, carry) = wheel_zoom_steps(this.wheel_carry, delta);
                this.wheel_carry = carry;
                if steps != 0 {
                    this.zoom_by(steps as f32 * ZOOM_STEP, cx);
                }
                cx.stop_propagation();
            }))
            .child(connectors)
            .children(cards);
        div()
            .relative()
            .size_full()
            .child(probe)
            .child(
                div()
                    .id("plan-diagram")
                    .size_full()
                    .overflow_scroll()
                    .track_scroll(&self.scroll)
                    .child(content),
            )
            .child(self.render_zoom(cx))
            .into_any_element()
    }

    /// Everything known about the selected node, in sections that only show with data: time,
    /// rows, cost, conditions and the remaining facts.
    fn render_detail(&self, index: usize, cx: &mut Context<Self>) -> Option<Stateful<Div>> {
        let rows = self.plan.rows();
        let node = rows.get(index)?.node;
        let p = palette(cx);
        let mono = mono_font(cx);
        let mono_px = mono_font_size(cx);
        let color = severity_color(&p, node.severity);
        let heading = |text: &'static str| {
            div()
                .pt_3()
                .pb_1()
                .type_role(TypeRole::GroupLabel)
                .text_color(rgb(p.muted))
                .child(text)
        };
        let row = |label: &str, value: String| {
            div()
                .flex()
                .justify_between()
                .gap_2()
                .py(px(2.))
                .child(div().text_color(rgb(p.muted)).child(label.to_string()))
                .child(div().font_family(mono.clone()).child(value))
        };
        let block = |text: &String| {
            div()
                .mt_1()
                .px_1p5()
                .py_1()
                .corner_sm()
                .bg(rgb(p.bg))
                .font_family(mono.clone())
                .text_size(px(mono_px))
                .child(text.clone())
        };
        let mut time = Vec::new();
        if let Some(own) = node.self_ms {
            let share = node.weight.map(|w| format!(" · {}", fmt_share(w)));
            time.push(row(
                tr("Self"),
                format!("{}{}", fmt_ms(own), share.unwrap_or_default()),
            ));
        }
        if let Some(total) = node.total_ms {
            time.push(row(tr("Total (incl. children)"), fmt_ms(total)));
        }
        if let Some(loops) = node.loops {
            time.push(row(tr("Loops"), fmt_rows(loops)));
        }
        let mut counts = Vec::new();
        if let Some(est) = node.est_rows {
            counts.push(row(tr("Estimated"), fmt_rows(est)));
        }
        if let Some(actual) = node.actual_rows {
            counts.push(row(tr("Actual"), fmt_rows(actual)));
        }
        if node.never_executed() {
            counts.push(row(tr("Never executed"), tr("0 loops").into()));
        }
        let misestimate = node.misestimate.map(|m| {
            let factor = format!("{:.0}", m.factor.round());
            if m.under {
                trf!("{factor}× more than estimated", factor = factor)
            } else {
                trf!("{factor}× fewer than estimated", factor = factor)
            }
        });
        let other: Vec<_> = node
            .metrics
            .iter()
            .map(|m| match m.split_once(": ") {
                Some((label, value)) => row(label, value.to_string()),
                None => div().py(px(2.)).font_family(mono.clone()).child(m.clone()),
            })
            .collect();
        Some(
            div()
                .id("plan-detail")
                .flex_none()
                .w(ui_rem(DETAIL_W))
                .h_full()
                .overflow_y_scroll()
                .px_3()
                .py_2()
                .bg(rgb(p.sidebar2))
                .border_l_1()
                .border_color(rgb(p.border))
                .type_role(TypeRole::Secondary)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1p5()
                        .child(div().flex_none().size(px(8.)).rounded_full().bg(rgb(color)))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .type_role(TypeRole::SectionTitle)
                                .child(node.op.clone()),
                        )
                        .child(
                            icon_button("plan-detail-close", IconName::Close, tr("Close details"))
                                .size(ButtonSize::IconSm)
                                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                    this.select(None, window, cx)
                                })),
                        ),
                )
                .when_some(node.subject.clone(), |d, subject| {
                    d.child(div().text_color(rgb(p.muted)).child(subject))
                })
                .when(!time.is_empty(), |d| {
                    d.child(heading(tr("TIME"))).children(time)
                })
                .when(!counts.is_empty() || misestimate.is_some(), |d| {
                    d.child(heading(tr("ROWS")))
                        .children(counts)
                        .when_some(misestimate, |d, text| {
                            d.child(div().py(px(2.)).text_color(rgb(p.danger)).child(text))
                        })
                })
                .when_some(node.cost, |d, (a, b)| {
                    d.child(heading(tr("COST"))).child(row(
                        tr("Startup..total"),
                        format!("{}..{}", fmt_cost(a), fmt_cost(b)),
                    ))
                })
                .when(!node.details.is_empty(), |d| {
                    d.child(heading(tr("CONDITIONS")))
                        .children(node.details.iter().map(block))
                })
                .when(!other.is_empty(), |d| {
                    d.child(heading(tr("OTHER"))).children(other)
                }),
        )
    }

    /// The plan as an indented list: each operation with its numbers, then its conditions (the
    /// remaining facts are in the detail panel). Notable operations take their severity colour.
    fn render_tree(&self, cx: &mut Context<Self>) -> AnyElement {
        let p = palette(cx);
        let mono = mono_font(cx);
        let rows = self.plan.rows();
        div()
            .id("plan-tree")
            .size_full()
            .overflow_scroll()
            .py_1()
            .type_role(TypeRole::Body)
            .children(rows.into_iter().enumerate().map(|(i, row)| {
                let node = row.node;
                let lines = card_lines(node);
                let notable = matches!(node.severity, Severity::Medium | Severity::High);
                let color = severity_color(&p, node.severity);
                let selected = self.selected == Some(i);
                let node_id = i;
                let summary = [lines.numbers, lines.time]
                    .into_iter()
                    .chain(lines.share)
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>()
                    .join(" · ");
                div()
                    .id(("plan-row", i))
                    .pl(px(12. + 18. * row.depth as f32))
                    .pr_3()
                    .py(px(3.))
                    .cursor_pointer()
                    .when(selected, |d| d.bg(rgb(p.selected)))
                    .when(!selected, |d| d.hover(|s| s.bg(rgb(p.hover))))
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        let next = if this.selected == Some(node_id) {
                            None
                        } else {
                            Some(node_id)
                        };
                        this.select(next, window, cx);
                    }))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .flex_none()
                                    .text_color(rgb(if notable { color } else { p.muted }))
                                    .child(if row.depth == 0 { "●" } else { "↳" }),
                            )
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .when(notable, |d| d.text_color(rgb(color)))
                                    .child(node.title()),
                            )
                            .when_some(lines.badge, |d, badge| {
                                d.child(
                                    div()
                                        .flex_none()
                                        .px_1()
                                        .corner_sm()
                                        .type_role(TypeRole::Micro)
                                        .text_color(rgb(p.danger))
                                        .bg(rgb(composite(p.danger, 0.18, p.panel)))
                                        .child(badge),
                                )
                            })
                            .child(div().flex_1())
                            .child(
                                div()
                                    .flex_none()
                                    .type_role(TypeRole::Secondary)
                                    .text_color(rgb(p.muted))
                                    .child(summary),
                            ),
                    )
                    .children(node.details.iter().map(|line| {
                        div()
                            .pl(px(20.))
                            .truncate()
                            .font_family(mono.clone())
                            .type_role(TypeRole::Secondary)
                            .text_color(rgb(p.muted))
                            .child(line.clone())
                    }))
            }))
            .into_any_element()
    }

    /// The engine's own output: a grid when it is a table (SQLite, MariaDB, classic MySQL),
    /// otherwise its text line by line in the monospace font.
    fn render_raw(&self, cx: &mut Context<Self>) -> AnyElement {
        if let Some(table) = &self.plan.table {
            let p = palette(cx);
            let m = current_ui_prefs(cx)
                .grid_density
                .metrics(mono_font_size(cx), ui_scale_factor(cx));
            let widths = column_widths_with_metrics(table, m);
            let header = data_grid::header_row_with_metrics(
                &p,
                m,
                table.columns.iter().enumerate().map(|(c, column)| {
                    data_grid::header_cell_with_metrics(&p, m, c, widths[c], column, false, None)
                }),
            );
            let rows = uniform_list(
                "plan-raw-rows",
                table.rows.len(),
                cx.processor(
                    move |this, range: Range<usize>, window, cx| match &this.plan.table {
                        Some(table) => {
                            let m = current_ui_prefs(cx)
                                .grid_density
                                .metrics(mono_font_size(cx), ui_scale_factor(cx));
                            let widths = column_widths_with_metrics(table, m);
                            data_grid::read_only_rows_with_metrics(
                                &p,
                                m,
                                table,
                                &widths,
                                range,
                                &this.raw_h,
                                window,
                            )
                        }
                        None => Vec::new(),
                    },
                ),
            );
            return data_grid::frame_with_metrics(
                cx,
                m,
                header,
                rows,
                &widths,
                &self.raw_list,
                &self.raw_h,
                &self.raw_wheel,
                data_grid::RowNumberGutter::simple(table.rows.len()),
                None,
            )
            .into_any_element();
        }
        div()
            .id("plan-raw")
            .size_full()
            .overflow_scroll()
            .px_3()
            .py_2()
            .font_family(mono_font(cx))
            .text_size(px(mono_font_size(cx)))
            .children(
                self.plan
                    .raw
                    .lines()
                    .map(|line| div().whitespace_nowrap().child(line.to_string())),
            )
            .into_any_element()
    }
    fn render_compare(&self, cx: &mut Context<Self>) -> AnyElement {
        let p = palette(cx);
        let mono = mono_font(cx);
        let (Some(base), Some(cur)) = (&self.history.baseline, &self.history.current) else {
            return empty_state(&p, tr("Run Explain twice to compare plans")).into_any_element();
        };
        if self.history.waiting_for_next_run() {
            return empty_state(
                &p,
                tr("Baseline pinned — edit your query and run Explain again to compare"),
            )
            .into_any_element();
        }
        let Some(cmp) = &self.comparison else {
            return empty_state(&p, tr("Run Explain twice to compare plans")).into_any_element();
        };

        let verdict_color = |v: DeltaVerdict| match v {
            DeltaVerdict::Improved => p.success,
            DeltaVerdict::Regressed => p.danger,
            DeltaVerdict::Noise => p.muted,
        };

        let delta_strip = div()
            .flex_none()
            .flex()
            .flex_col()
            .gap_1()
            .px_3()
            .py_1p5()
            .bg(rgb(p.sidebar2))
            .border_b_1()
            .border_color(rgb(p.border))
            .type_role(TypeRole::Secondary)
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_x_4()
                    .gap_y_1()
                    .children(cmp.metrics.iter().map(|m| {
                        let color = verdict_color(m.verdict);
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .child(div().text_color(rgb(p.muted)).child(format!("{}:", m.label)))
                            .child(
                                div()
                                    .font_family(mono.clone())
                                    .text_color(rgb(p.text))
                                    .child(format!("{} -> {}", m.fmt_before(), m.fmt_after())),
                            )
                            .child(
                                div()
                                    .px_1()
                                    .corner_sm()
                                    .font_family(mono.clone())
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(color))
                                    .when(m.verdict != DeltaVerdict::Noise, |d| {
                                        d.bg(rgb(composite(color, 0.16, p.sidebar2)))
                                    })
                                    .child(m.badge()),
                            )
                    })),
            )
            .when(!cmp.warnings.is_empty(), |d| {
                d.child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_2()
                        .children(cmp.warnings.iter().map(|w| {
                            div()
                                .flex()
                                .items_center()
                                .gap_1()
                                .px_1p5()
                                .py(px(1.))
                                .corner_sm()
                                .bg(rgb(composite(p.warning, 0.16, p.sidebar2)))
                                .text_color(rgb(p.warning))
                                .child(Icon::new(IconName::TriangleAlert).xsmall())
                                .child(w.message())
                        })),
                )
            });

        let render_rows = |side: &'static str, rows: &[ComparedRow]| -> Vec<Stateful<Div>> {
            rows.iter()
                .enumerate()
                .map(|(i, row)| {
                    let node = &row.node;
                    let lines = card_lines(node);
                    let summary = [lines.numbers, lines.time]
                        .into_iter()
                        .chain(lines.share)
                        .filter(|s| !s.is_empty())
                        .collect::<Vec<_>>()
                        .join(" · ");
                    let (row_bg, tag): (Option<u32>, Option<(String, u32)>) = match &row.diff {
                        NodeDiff::Removed => (
                            Some(composite(p.danger, 0.10, p.panel)),
                            Some((tr("removed").into(), p.danger)),
                        ),
                        NodeDiff::Added => (
                            Some(composite(p.success, 0.10, p.panel)),
                            Some((tr("added").into(), p.success)),
                        ),
                        NodeDiff::OpChanged {
                            metric_delta: Some(d),
                            ..
                        } => (
                            Some(composite(p.warning, 0.10, p.panel)),
                            Some((trf!("op · {change}", change = d.badge()), verdict_color(d.verdict))),
                        ),
                        NodeDiff::OpChanged {
                            metric_delta: None, ..
                        } => (
                            Some(composite(p.warning, 0.10, p.panel)),
                            Some((tr("op changed").into(), p.warning)),
                        ),
                        NodeDiff::MetricChanged(d) => (
                            None,
                            Some((d.badge(), verdict_color(d.verdict))),
                        ),
                        NodeDiff::Unchanged => (None, None),
                    };
                    div()
                        .id((side, i))
                        .pl(px(10. + 16. * row.depth as f32))
                        .pr_2p5()
                        .py(px(3.))
                        .when_some(row_bg, |d, bg| d.bg(rgb(bg)))
                        .hover(|s| s.bg(rgb(p.hover)))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_1p5()
                                .child(
                                    div()
                                        .flex_none()
                                        .text_color(rgb(p.muted))
                                        .child(if row.depth == 0 { "●" } else { "↳" }),
                                )
                                .child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .child(node.title()),
                                )
                                .when_some(tag, |d, (label, color)| {
                                    d.child(
                                        div()
                                            .flex_none()
                                            .px_1()
                                            .corner_sm()
                                            .type_role(TypeRole::Micro)
                                            .font_family(mono.clone())
                                            .text_color(rgb(color))
                                            .bg(rgb(composite(color, 0.16, p.panel)))
                                            .child(label),
                                    )
                                })
                                .child(div().flex_1())
                                .child(
                                    div()
                                        .flex_none()
                                        .type_role(TypeRole::Secondary)
                                        .text_color(rgb(p.muted))
                                        .child(summary),
                                ),
                        )
                        .children(node.details.iter().map(|line| {
                            div()
                                .pl(px(18.))
                                .truncate()
                                .font_family(mono.clone())
                                .type_role(TypeRole::Secondary)
                                .text_color(rgb(p.muted))
                                .child(line.clone())
                        }))
                })
                .collect()
        };

        let base_time = &base.snapshot.captured_label;
        let base_title = if base.pinned {
            trf!("BASELINE (Pinned · {time})", time = base_time)
        } else {
            trf!("BASELINE (Previous · {time})", time = base_time)
        };
        let base_header = div()
            .flex_none()
            .flex()
            .items_center()
            .gap_1p5()
            .px_2p5()
            .py_1()
            .bg(rgb(p.tabbar))
            .border_b_1()
            .border_color(rgb(p.border))
            .type_role(TypeRole::Secondary)
            .child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(p.muted))
                    .child(base_title),
            )
            .child(div().flex_1())
            .child(
                MantaButton::new("plan-compare-pin-base")
                    .icon(Icon::new(if base.pinned {
                        IconName::PinOff
                    } else {
                        IconName::Pin
                    }))
                    .label(if base.pinned { tr("Unpin") } else { tr("Pin") })
                    .ghost()
                    .selected(base.pinned)
                    .tooltip(if base.pinned {
                        tr("Unpin this baseline")
                    } else {
                        tr("Lock this baseline across future Explain runs")
                    })
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.toggle_pin_baseline(cx)
                    })),
            )
            .child(
                icon_button("plan-compare-clear-base", IconName::X, tr("Clear baseline"))
                    .size(ButtonSize::IconSm)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.clear_baseline(cx)
                    })),
            );

        let cur_header = div()
            .flex_none()
            .flex()
            .items_center()
            .gap_1p5()
            .px_2p5()
            .py_1()
            .bg(rgb(p.tabbar))
            .border_b_1()
            .border_color(rgb(p.border))
            .type_role(TypeRole::Secondary)
            .child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(p.text))
                    .child(trf!("CURRENT ({time})", time = cur.captured_label)),
            );

        let left_col = div()
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .flex_col()
            .border_r_1()
            .border_color(rgb(p.border))
            .child(base_header)
            .child(
                div()
                    .id("plan-compare-left")
                    .flex_1()
                    .min_h_0()
                    .overflow_scroll()
                    .track_scroll(&self.compare_left_scroll)
                    .py_1()
                    .type_role(TypeRole::Body)
                    .children(render_rows("plan-cmp-base", &cmp.baseline_rows)),
            );

        let right_col = div()
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .flex_col()
            .child(cur_header)
            .child(
                div()
                    .id("plan-compare-right")
                    .flex_1()
                    .min_h_0()
                    .overflow_scroll()
                    .track_scroll(&self.compare_right_scroll)
                    .py_1()
                    .type_role(TypeRole::Body)
                    .children(render_rows("plan-cmp-cur", &cmp.current_rows)),
            );

        div()
            .size_full()
            .flex()
            .flex_col()
            .child(delta_strip)
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .child(left_col)
                    .child(right_col),
            )
            .into_any_element()
    }
}

impl Render for PlanPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.apply_auto_fit(window, cx);
        let body = match self.tab {
            PlanTab::Diagram => div()
                .size_full()
                .flex()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .child(self.render_diagram(cx)),
                )
                .children(self.selected.and_then(|i| self.render_detail(i, cx)))
                .into_any_element(),
            PlanTab::Tree => div()
                .size_full()
                .flex()
                .child(div().flex_1().min_w_0().h_full().child(self.render_tree(cx)))
                .children(self.selected.and_then(|i| self.render_detail(i, cx)))
                .into_any_element(),
            PlanTab::Raw => self.render_raw(cx),
            PlanTab::Compare => self.render_compare(cx),
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .track_focus(&self.focus)
            // Esc closes the details.
            .on_action(cx.listener(|this, _: &CloseOverlay, window, cx| {
                if this.selected.is_some() {
                    this.select(None, window, cx);
                } else {
                    cx.propagate();
                }
            }))
            .child(self.render_bar(cx))
            .child(div().flex_1().min_h_0().child(body))
    }
}
