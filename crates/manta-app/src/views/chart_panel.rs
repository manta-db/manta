//! Result Charts panel rendered inside a Query tab (`Results | Charts | Explain | History`):
//! Bar, Line, Area, and Scatter plots over the query result (up to 50,000 rows) with native
//! GPUI canvas rendering and 2x PNG export.

use std::path::PathBuf;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::{Disableable as _, Selectable as _, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use manta_app::chart::{
    ChartData, ChartKind, ChartSpec, build_chart_data, default_chart_spec, format_compact_num,
    is_numeric_column, render_chart_png, scatter_x_ticks, truncate_label, y_ticks,
};
use manta_app::export::dialog::thousands;
use manta_app::ui::chrome::{TypeStyleExt, empty_state, segmented_switch, sub_strip_frame};
use manta_app::ui::components::{composite, ghost_button};
use manta_app::ui::theme_runtime::{current_ui_prefs, mono_font, palette, save_ui_prefs};
use manta_app::ui::tokens::TypeRole;
use manta_core::driver::QueryResult;

/// Emitted after a chart PNG export finishes (`(is_error, message)`).
pub struct ChartStatusMessage(pub bool, pub String);

impl EventEmitter<ChartStatusMessage> for ChartPanel {}

pub struct ChartPanel {
    result: QueryResult,
    spec: Option<ChartSpec>,
    columns: Vec<(String, bool)>, // (name, is_numeric)
    data: Result<ChartData, String>,
    export_prompt: Option<Task<()>>,
}

impl ChartPanel {
    pub fn new(result: QueryResult) -> Self {
        let mut panel = Self {
            result: QueryResult::default(),
            spec: None,
            columns: Vec::new(),
            data: Err("No data to plot".into()),
            export_prompt: None,
        };
        panel.set_result(result);
        panel
    }

    pub fn has_data(&self) -> bool {
        self.data.as_ref().is_ok_and(|d| !d.points.is_empty())
    }

    /// Updates the chart from a newly arrived `QueryResult`, keeping the user's chart kind and
    /// column indices when still valid.
    pub fn set_result(&mut self, result: QueryResult) {
        self.columns = result
            .columns
            .iter()
            .enumerate()
            .map(|(i, c)| (c.name.clone(), is_numeric_column(&result, i)))
            .collect();
        let next_spec = match self.spec {
            Some(prev)
                if prev.x_col < self.columns.len()
                    && prev.y_col < self.columns.len()
                    && self.columns[prev.y_col].1 =>
            {
                Some(prev)
            }
            _ => default_chart_spec(&result),
        };
        self.spec = next_spec;
        self.data = match next_spec {
            Some(spec) => build_chart_data(&result, &spec),
            None => Err("Query result has no numeric column to plot.".into()),
        };
        self.result = result;
    }

    fn update_spec(&mut self, f: impl FnOnce(&mut ChartSpec), cx: &mut Context<Self>) {
        if let Some(spec) = &mut self.spec {
            f(spec);
            self.data = build_chart_data(&self.result, spec);
            cx.notify();
        }
    }

    fn export_png(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.export_prompt.is_some() {
            return;
        }
        let (Ok(data), Some(spec)) = (&self.data, self.spec) else {
            return;
        };
        let data = data.clone();
        let kind = spec.kind;
        let p = palette(cx);
        let dir = current_ui_prefs(cx)
            .export_dir
            .filter(|d| d.is_dir())
            .or_else(dirs::download_dir)
            .or_else(dirs::home_dir)
            .unwrap_or_else(|| PathBuf::from("."));
        let rx = cx.prompt_for_new_path(&dir, Some("chart.png"));
        self.export_prompt = Some(cx.spawn_in(window, async move |this, cx| {
            let picked = rx.await;
            let Ok(Ok(Some(mut path))) = picked else {
                let _ = this.update(cx, |panel, _| panel.export_prompt = None);
                return;
            };
            if path.extension().is_none() {
                path.set_extension("png");
            }
            let write_path = path.clone();
            let res = cx
                .background_executor()
                .spawn(async move {
                    let png = render_chart_png(&data, kind, 960.0, 520.0, &p)?;
                    std::fs::write(&write_path, png).map_err(|e| e.to_string())
                })
                .await;
            let _ = this.update(cx, |panel, cx| {
                panel.export_prompt = None;
                match res {
                    Ok(()) => {
                        if let Some(parent) = path.parent().map(PathBuf::from) {
                            save_ui_prefs(cx, |prefs| prefs.export_dir = Some(parent));
                        }
                        let name = path
                            .file_name()
                            .and_then(|s| s.to_str())
                            .unwrap_or("chart.png");
                        cx.emit(ChartStatusMessage(false, format!("Saved {name}")));
                    }
                    Err(err) => {
                        cx.emit(ChartStatusMessage(true, format!("Chart export failed: {err}")));
                    }
                }
                cx.notify();
            });
        }));
    }

}

impl Render for ChartPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette(cx);
        let mono = mono_font(cx);

        let Some(spec) = self.spec else {
            return empty_state(&p, "Run a query with at least one numeric column to plot charts")
                .into_any_element();
        };

        let kind_switch = segmented_switch(
            &p,
            ChartKind::ALL.into_iter().enumerate().map(|(i, k)| {
                Button::new(("chart-kind", i))
                    .label(k.label())
                    .xsmall()
                    .ghost()
                    .selected(spec.kind == k)
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.update_spec(|s| s.kind = k, cx);
                    }))
            }),
        );

        let x_name = self
            .columns
            .get(spec.x_col)
            .map(|(n, _)| n.clone())
            .unwrap_or_default();
        let y_name = self
            .columns
            .get(spec.y_col)
            .map(|(n, _)| n.clone())
            .unwrap_or_default();

        let cols_x = self.columns.clone();
        let weak_x = cx.entity().downgrade();
        let x_picker = ghost_button(
            "chart-x-col",
            format!("X: {}", truncate_label(&x_name, 16)),
            Some(IconName::ChevronDown),
        )
        .xsmall()
        .max_w(px(150.))
        .dropdown_menu(move |mut m, _, _| {
            for (i, (name, _)) in cols_x.iter().enumerate() {
                let w = weak_x.clone();
                m = m.item(
                    PopupMenuItem::new(name.clone())
                        .checked(i == spec.x_col)
                        .on_click(move |_, _, cx| {
                            w.update(cx, |this, cx| this.update_spec(|s| s.x_col = i, cx))
                                .ok();
                        }),
                );
            }
            m
        });

        let cols_y = self.columns.clone();
        let weak_y = cx.entity().downgrade();
        let y_picker = ghost_button(
            "chart-y-col",
            format!("Y: {}", truncate_label(&y_name, 16)),
            Some(IconName::ChevronDown),
        )
        .xsmall()
        .max_w(px(150.))
        .dropdown_menu(move |mut m, _, _| {
                for (i, (name, is_num)) in cols_y.iter().enumerate() {
                    let w = weak_y.clone();
                    m = m.item(
                        PopupMenuItem::new(name.clone())
                            .checked(i == spec.y_col)
                            .disabled(!*is_num)
                            .on_click(move |_, _, cx| {
                                w.update(cx, |this, cx| this.update_spec(|s| s.y_col = i, cx))
                                    .ok();
                            }),
                    );
                }
                m
            });

        let meta_note = match &self.data {
            Ok(d) if d.downsampled => format!(
                "{} pts (sampled from {} rows)",
                thousands(d.points.len() as u64),
                thousands(d.total_rows as u64)
            ),
            Ok(d) => format!("{} pts", thousands(d.points.len() as u64)),
            Err(_) => String::new(),
        };

        let bar = sub_strip_frame(&p)
            .type_role(TypeRole::Secondary)
            .child(kind_switch)
            .child(x_picker)
            .child(y_picker)
            .when(!meta_note.is_empty(), |d| {
                d.child(div().text_color(rgb(p.muted)).child(meta_note))
            })
            .child(div().flex_1())
            .child(
                ghost_button("chart-export-png", "Export PNG…", Some(IconName::Download))
                    .xsmall()
                    .flex_none()
                    .loading(self.export_prompt.is_some())
                    .disabled(self.data.is_err() || self.export_prompt.is_some())
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.export_png(window, cx);
                    })),
            );

        let body: AnyElement = match &self.data {
            Err(err) => empty_state(&p, err.clone()).into_any_element(),
            Ok(data) => {
                let data_paint = data.clone();
                let kind = spec.kind;
                let grid_color = rgb(composite(p.border, 0.75, p.panel));
                let accent = rgb(p.accent);
                let area_fill = rgb(composite(p.accent, 0.22, p.panel));

                let ticks = y_ticks(data.y_min, data.y_max);
                let y_axis = div()
                    .flex_none()
                    .w(px(58.))
                    .h_full()
                    .pr_2()
                    .py_2()
                    .flex()
                    .flex_col()
                    .justify_between()
                    .items_end()
                    .font_family(mono.clone())
                    .type_role(TypeRole::Micro)
                    .text_color(rgb(p.muted))
                    .children(ticks.into_iter().rev().map(|t| div().child(format_compact_num(t))));

                let n = data.points.len();
                let x_labels: Vec<String> =
                    if kind == ChartKind::Scatter
                        && let (Some(x_min), Some(x_max)) = (data.x_min, data.x_max)
                    {
                        scatter_x_ticks(x_min, x_max).into_iter().collect()
                    } else {
                        let label_count = n.min(6);
                        (0..label_count)
                            .map(|k| {
                                let idx = if label_count <= 1 {
                                    0
                                } else {
                                    k * (n - 1) / (label_count - 1)
                                };
                                truncate_label(&data.points[idx].label, 14)
                            })
                            .collect()
                    };

                let plot_canvas = canvas(
                    |_, _, _| {},
                    move |bounds, (), window, _| {
                        let w = f32::from(bounds.size.width).max(1.0);
                        let h = f32::from(bounds.size.height).max(1.0);
                        let ox = f32::from(bounds.origin.x);
                        let oy = f32::from(bounds.origin.y);
                        let pad = 8.0_f32;
                        let pw = (w - pad * 2.0).max(1.0);
                        let ph = (h - pad * 2.0).max(1.0);

                        let map_y = |v: f64| -> f32 {
                            let t = ((v - data_paint.y_min)
                                / (data_paint.y_max - data_paint.y_min))
                                .clamp(0.0, 1.0) as f32;
                            oy + pad + ph * (1.0 - t)
                        };
                        let map_x = |idx: usize, x_num: Option<f64>| -> f32 {
                            if let (Some(xn), Some(lo), Some(hi)) =
                                (x_num, data_paint.x_min, data_paint.x_max)
                            {
                                let t = ((xn - lo) / (hi - lo)).clamp(0.0, 1.0) as f32;
                                ox + pad + t * pw
                            } else if data_paint.points.len() <= 1 {
                                ox + pad + pw * 0.5
                            } else {
                                ox + pad
                                    + (idx as f32 / (data_paint.points.len() - 1) as f32) * pw
                            }
                        };

                        // 5 horizontal gridlines.
                        for tick in y_ticks(data_paint.y_min, data_paint.y_max) {
                            let y = map_y(tick);
                            let mut line = PathBuilder::stroke(px(1.0));
                            line.move_to(point(px(ox + pad), px(y)));
                            line.line_to(point(px(ox + pad + pw), px(y)));
                            if let Ok(path) = line.build() {
                                window.paint_path(path, grid_color);
                            }
                        }

                        let zero_y = map_y(0.0_f64.clamp(data_paint.y_min, data_paint.y_max));
                        let len = data_paint.points.len();
                        match kind {
                            ChartKind::Bar => {
                                let slot = pw / len.max(1) as f32;
                                let bar_w = (slot * 0.72).clamp(2.0, 48.0);
                                for (i, pt) in data_paint.points.iter().enumerate() {
                                    let cx = ox + pad + (i as f32 + 0.5) * slot;
                                    let y = map_y(pt.y);
                                    let top = y.min(zero_y);
                                    let bh = (y - zero_y).abs().max(1.5);
                                    window.paint_quad(fill(
                                        Bounds::new(
                                            point(px(cx - bar_w * 0.5), px(top)),
                                            size(px(bar_w), px(bh)),
                                        ),
                                        accent,
                                    ));
                                }
                            }
                            ChartKind::Line | ChartKind::Area => {
                                let coords: Vec<Point<Pixels>> = data_paint
                                    .points
                                    .iter()
                                    .enumerate()
                                    .map(|(i, pt)| point(px(map_x(i, pt.x_num)), px(map_y(pt.y))))
                                    .collect();
                                if kind == ChartKind::Area && coords.len() >= 2 {
                                    let mut area = PathBuilder::fill();
                                    area.move_to(point(coords[0].x, px(zero_y)));
                                    for &pt in &coords {
                                        area.line_to(pt);
                                    }
                                    area.line_to(point(coords[coords.len() - 1].x, px(zero_y)));
                                    area.close();
                                    if let Ok(path) = area.build() {
                                        window.paint_path(path, area_fill);
                                    }
                                }
                                if coords.len() >= 2 {
                                    let mut stroke = PathBuilder::stroke(px(2.0));
                                    stroke.move_to(coords[0]);
                                    for &pt in &coords[1..] {
                                        stroke.line_to(pt);
                                    }
                                    if let Ok(path) = stroke.build() {
                                        window.paint_path(path, accent);
                                    }
                                }
                                if coords.len() <= 80 {
                                    for pt in coords {
                                        window.paint_quad(fill(
                                            Bounds::new(
                                                point(pt.x - px(2.5), pt.y - px(2.5)),
                                                size(px(5.0), px(5.0)),
                                            ),
                                            accent,
                                        ));
                                    }
                                }
                            }
                            ChartKind::Scatter => {
                                for (i, pt) in data_paint.points.iter().enumerate() {
                                    let x = map_x(i, pt.x_num);
                                    let y = map_y(pt.y);
                                    window.paint_quad(fill(
                                        Bounds::new(
                                            point(px(x - 3.0), px(y - 3.0)),
                                            size(px(6.0), px(6.0)),
                                        ),
                                        accent,
                                    ));
                                }
                            }
                        }
                    },
                )
                .size_full();

                div()
                    .flex_1()
                    .min_h_0()
                    .p_3()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .flex_1()
                            .min_h_0()
                            .flex()
                            .child(y_axis)
                            .child(div().flex_1().min_w_0().h_full().child(plot_canvas)),
                    )
                    .child(
                        div()
                            .pl(px(58.))
                            .pr_2()
                            .flex()
                            .justify_between()
                            .font_family(mono)
                            .type_role(TypeRole::Micro)
                            .text_color(rgb(p.muted))
                            .children(x_labels.into_iter().map(|lbl| div().child(lbl))),
                    )
                    .into_any_element()
            }
        };

        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(p.panel))
            .child(bar)
            .child(div().flex_1().min_h_0().child(body))
            .into_any_element()
    }
}
