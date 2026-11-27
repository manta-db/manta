//! The plan of an Explain: a bar (Diagram / Tree / Raw, the timing summary, Copy) above one of
//! three views. The diagram draws tinted cards in a top-down tree joined by curved
//! connectors; Tree is an indented list with every condition; Raw is the engine's own output.

use std::ops::Range;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{Sizable as _, Theme};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use manta_app::explain::format::card_lines;
use manta_app::explain::layout::{CARD_H, ZOOM_STEP, card_width_with, diagram, step_zoom};
use manta_app::explain::{Plan, Severity};
use manta_app::ui::components::{composite, icon_button};
use manta_app::ui::theme_runtime::{mono_font, palette};
use manta_app::ui::tokens::Palette;

use crate::views::data_grid::{self, column_widths};

/// The plan was copied to the clipboard; the Query tab says so in its status line.
pub struct PlanCopied;

/// Which view of the plan is shown.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum PlanTab {
    Diagram,
    Tree,
    Raw,
}

pub struct PlanPanel {
    plan: Plan,
    /// Width every card of this plan shares (at 100 %).
    card_w: f32,
    tab: PlanTab,
    /// Diagram zoom (1.0 = 100 %).
    zoom: f32,
    scroll: ScrollHandle,
    raw_list: UniformListScrollHandle,
    raw_h: ScrollHandle,
}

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
    pub fn new(plan: Plan, cx: &mut Context<Self>) -> Self {
        Self {
            card_w: measured_card_width(&plan, cx),
            plan,
            tab: PlanTab::Diagram,
            zoom: 1.0,
            scroll: ScrollHandle::new(),
            raw_list: UniformListScrollHandle::new(),
            raw_h: ScrollHandle::new(),
        }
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

    fn copy(&mut self, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(self.plan.raw.clone()));
        cx.emit(PlanCopied);
    }

    /// Diagram / Tree / Raw as one segmented control: the active segment stands out.
    fn render_tabs(&self, cx: &mut Context<Self>) -> Div {
        let p = palette(cx);
        let segment = |id: &'static str, label: &'static str, tab: PlanTab| {
            let active = self.tab == tab;
            div()
                .id(id)
                .px_2p5()
                .py(px(2.))
                .rounded(px(5.))
                .cursor_pointer()
                .when(active, |d| d.bg(rgb(p.selected)).text_color(rgb(p.text)))
                .when(!active, |d| {
                    d.text_color(rgb(p.muted))
                        .hover(|s| s.text_color(rgb(p.text)))
                })
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.set_tab(tab, cx)))
                .child(label)
        };
        div()
            .flex()
            .flex_none()
            .gap(px(2.))
            .p(px(2.))
            .rounded(px(7.))
            .bg(rgb(p.bg))
            .border_1()
            .border_color(rgb(p.border))
            .child(segment("plan-tab-diagram", "Diagram", PlanTab::Diagram))
            .child(segment("plan-tab-tree", "Tree", PlanTab::Tree))
            .child(segment("plan-tab-raw", "Raw", PlanTab::Raw))
    }

    fn render_bar(&self, cx: &mut Context<Self>) -> Div {
        let p = palette(cx);
        let zoom = (self.tab == PlanTab::Diagram).then(|| {
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap_0p5()
                .child(
                    icon_button("plan-zoom-out", IconName::ZoomOut, "Zoom out")
                        .xsmall()
                        .on_click(
                            cx.listener(|this, _: &ClickEvent, _, cx| this.zoom_by(-ZOOM_STEP, cx)),
                        ),
                )
                .child(
                    Button::new("plan-zoom-reset")
                        .label(format!("{:.0}%", self.zoom * 100.))
                        .xsmall()
                        .ghost()
                        .tooltip("Reset to 100%")
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.zoom_by(0., cx))),
                )
                .child(
                    icon_button("plan-zoom-in", IconName::ZoomIn, "Zoom in")
                        .xsmall()
                        .on_click(
                            cx.listener(|this, _: &ClickEvent, _, cx| this.zoom_by(ZOOM_STEP, cx)),
                        ),
                )
        });
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap_2()
            .px_2()
            .py_1()
            .border_b_1()
            .border_color(rgb(p.border))
            .text_xs()
            .child(self.render_tabs(cx))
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
            .children(zoom)
            .child(
                icon_button("plan-copy", IconName::Copy, "Copy the plan")
                    .xsmall()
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
            let color = severity_color(p, b.node.severity);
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
        div()
            .id("plan-diagram")
            .size_full()
            .overflow_scroll()
            .track_scroll(&self.scroll)
            .child(
                div()
                    .relative()
                    .w(px(layout.width * z))
                    .h(px(layout.height * z))
                    .child(connectors)
                    .children(cards),
            )
            .into_any_element()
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
            .overflow_y_scroll()
            .py_1()
            .text_size(px(12.))
            .children(rows.into_iter().enumerate().map(|(i, row)| {
                let node = row.node;
                let lines = card_lines(node);
                let notable = matches!(node.severity, Severity::Medium | Severity::High);
                let color = severity_color(p, node.severity);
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
                    .hover(|s| s.bg(rgb(p.hover)))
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
                                        .rounded(px(4.))
                                        .text_xs()
                                        .text_color(rgb(p.danger))
                                        .bg(rgb(composite(p.danger, 0.18, p.panel)))
                                        .child(badge),
                                )
                            })
                            .child(div().flex_1())
                            .child(
                                div()
                                    .flex_none()
                                    .text_xs()
                                    .text_color(rgb(p.muted))
                                    .child(summary),
                            ),
                    )
                    .children(node.details.iter().map(|line| {
                        div()
                            .pl(px(20.))
                            .truncate()
                            .font_family(mono.clone())
                            .text_size(px(11.))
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
            let widths = column_widths(table);
            let header = data_grid::header_row(
                p,
                table.columns.iter().enumerate().map(|(c, column)| {
                    data_grid::header_cell(p, c, widths[c], column, false, None)
                }),
            );
            let rows = uniform_list(
                "plan-raw-rows",
                table.rows.len(),
                cx.processor(
                    |this, range: Range<usize>, _window, _cx| match &this.plan.table {
                        Some(table) => {
                            data_grid::read_only_rows(p, table, &column_widths(table), range)
                        }
                        None => Vec::new(),
                    },
                ),
            );
            return data_grid::frame(cx, header, rows, &widths, &self.raw_list, &self.raw_h)
                .into_any_element();
        }
        div()
            .id("plan-raw")
            .size_full()
            .overflow_scroll()
            .px_3()
            .py_2()
            .font_family(mono_font(cx))
            .text_size(px(12.))
            .children(
                self.plan
                    .raw
                    .lines()
                    .map(|line| div().whitespace_nowrap().child(line.to_string())),
            )
            .into_any_element()
    }
}

impl Render for PlanPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let body = match self.tab {
            PlanTab::Diagram => self.render_diagram(cx),
            PlanTab::Tree => self.render_tree(cx),
            PlanTab::Raw => self.render_raw(cx),
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(self.render_bar(cx))
            .child(div().flex_1().min_h_0().child(body))
    }
}
