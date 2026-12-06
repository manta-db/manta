//! Standalone Data Files view (no database connection required): inspect, filter, find & replace,
//! deduplicate, view column statistics, and save CSV / TSV / JSON / JSONL (XLSX opens read-only).

use std::ops::Range;

use gpui_kit::assets::IconName;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::{Disableable as _, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use manta_app::chart::format_compact_num;
use manta_app::data_file::DataFileDoc;
use manta_app::export::dialog::thousands;
use manta_app::ui::chrome::{empty_state, status_footer_frame, sub_strip_frame, view_toolbar_frame};
use manta_app::ui::components::{ghost_button, icon_button, pill, primary_button};
use manta_app::ui::theme_runtime::{mono_font, palette, with_alpha};
use manta_core::driver::QueryResult;

use crate::views::data_grid::{self, WheelGlide, column_widths};

pub struct DataFileClosed;

impl EventEmitter<DataFileClosed> for DataFileView {}

pub struct DataFileView {
    doc: DataFileDoc,
    filtered: QueryResult,
    filter_input: Entity<InputState>,
    show_replace: bool,
    find_input: Entity<InputState>,
    replace_input: Entity<InputState>,
    show_stats: bool,
    stats_col: usize,
    status: Option<(bool, String)>,
    list_scroll: UniformListScrollHandle,
    h_scroll: ScrollHandle,
    wheel: WheelGlide,
    _subscriptions: Vec<Subscription>,
}

impl DataFileView {
    pub fn new(doc: DataFileDoc, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let filtered = doc.result.clone();
        let filter_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Filter rows (or column:term)…")
        });
        let find_input = cx.new(|cx| InputState::new(window, cx).placeholder("Find text…"));
        let replace_input = cx.new(|cx| InputState::new(window, cx).placeholder("Replace with…"));
        let s1 = cx.subscribe(&filter_input, |this: &mut Self, _, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::Change) {
                this.refresh_filtered(cx);
            }
        });
        Self {
            doc,
            filtered,
            filter_input,
            show_replace: false,
            find_input,
            replace_input,
            show_stats: false,
            stats_col: 0,
            status: None,
            list_scroll: UniformListScrollHandle::new(),
            h_scroll: ScrollHandle::new(),
            wheel: WheelGlide::default(),
            _subscriptions: vec![s1],
        }
    }

    fn refresh_filtered(&mut self, cx: &mut Context<Self>) {
        let query = self.filter_input.read(cx).value().to_string();
        let indices = self.doc.filtered_indices(&query);
        self.filtered = self.doc.view_for_indices(&indices);
        cx.notify();
    }

    fn run_replace(&mut self, cx: &mut Context<Self>) {
        let find = self.find_input.read(cx).value().to_string();
        let repl = self.replace_input.read(cx).value().to_string();
        match self.doc.find_and_replace(&find, &repl, None) {
            Ok(n) => {
                self.status = Some((true, format!("Replaced {n} cell(s).")));
                self.refresh_filtered(cx);
            }
            Err(e) => {
                self.status = Some((false, e));
                cx.notify();
            }
        }
    }

    fn run_dedup(&mut self, cx: &mut Context<Self>) {
        match self.doc.deduplicate_rows() {
            Ok(n) => {
                self.status = Some((
                    true,
                    if n == 0 {
                        "No duplicate rows found.".into()
                    } else {
                        format!("Removed {} duplicate row(s).", thousands(n as u64))
                    },
                ));
                self.refresh_filtered(cx);
            }
            Err(e) => {
                self.status = Some((false, e));
                cx.notify();
            }
        }
    }

    fn save_doc(&mut self, cx: &mut Context<Self>) {
        match self.doc.save() {
            Ok(()) => {
                self.status = Some((true, format!("Saved {}.", self.doc.file_name)));
                cx.notify();
            }
            Err(e) => {
                self.status = Some((false, e));
                cx.notify();
            }
        }
    }
}

impl Render for DataFileView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette(cx);
        let mono = mono_font(cx);

        let title = if self.doc.dirty {
            format!("{}*", self.doc.file_name)
        } else {
            self.doc.file_name.clone()
        };
        let fmt_label = if self.doc.read_only {
            format!("{} · Read-only", self.doc.format.label())
        } else {
            self.doc.format.label().to_string()
        };

        let toolbar = view_toolbar_frame(p)
            .w_full()
            .min_w_0()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .child(
                        div()
                            .font_family(mono.clone())
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(title),
                    )
                    .child(pill(
                        fmt_label,
                        None,
                        if self.doc.read_only { p.warning } else { p.accent },
                        with_alpha(if self.doc.read_only { p.warning } else { p.accent }, 0.14),
                    )),
            )
            .child(
                div()
                    .w(px(210.))
                    .child(Input::new(&self.filter_input).xsmall()),
            )
            .child(
                ghost_button("df-toggle-replace", "Find & Replace", Some(IconName::Search))
                    .xsmall()
                    .disabled(self.doc.read_only)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.show_replace = !this.show_replace;
                        cx.notify();
                    })),
            )
            .child(
                ghost_button("df-dedup", "Deduplicate", Some(IconName::BroomSparkles))
                    .xsmall()
                    .disabled(self.doc.read_only)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.run_dedup(cx);
                    })),
            )
            .child(
                ghost_button("df-stats", "Column Stats", Some(IconName::Columns3))
                    .xsmall()
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.show_stats = !this.show_stats;
                        cx.notify();
                    })),
            )
            .child(div().flex_1())
            .child(
                primary_button("df-save", "Save", Some(IconName::Save))
                    .xsmall()
                    .disabled(!self.doc.dirty || self.doc.read_only || self.doc.result.truncated)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.save_doc(cx);
                    })),
            )
            .child(
                icon_button("df-close", IconName::Close, "Close data file")
                    .xsmall()
                    .on_click(cx.listener(|_, _: &ClickEvent, _, cx| {
                        cx.emit(DataFileClosed);
                    })),
            );

        let replace_strip = self.show_replace.then(|| {
            sub_strip_frame(p)
                .text_xs()
                .child(div().w(px(180.)).child(Input::new(&self.find_input).xsmall()))
                .child(div().w(px(180.)).child(Input::new(&self.replace_input).xsmall()))
                .child(
                    primary_button("df-replace-all", "Replace All", None)
                        .xsmall()
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.run_replace(cx);
                        })),
                )
        });

        let grid: AnyElement = if self.filtered.columns.is_empty() {
            empty_state(p, "Empty file — no columns found").into_any_element()
        } else {
            let widths = column_widths(&self.filtered);
            let header = data_grid::header_row(
                p,
                self.filtered.columns.iter().enumerate().map(|(c, col)| {
                    data_grid::header_cell(p, c, widths[c], col, false, None)
                }),
            );
            let rows = uniform_list(
                "df-rows",
                self.filtered.rows.len(),
                cx.processor(|this, range: Range<usize>, window, _cx| {
                    let widths = column_widths(&this.filtered);
                    data_grid::read_only_rows(
                        p,
                        &this.filtered,
                        &widths,
                        range,
                        &this.h_scroll,
                        window,
                    )
                }),
            );
            data_grid::frame(
                cx,
                header,
                rows,
                &widths,
                &self.list_scroll,
                &self.h_scroll,
                &self.wheel,
                data_grid::RowNumberGutter::simple(self.filtered.rows.len()),
                None,
            )
            .into_any_element()
        };

        let stats_drawer = self.show_stats.then(|| {
            let col_names: Vec<String> = self
                .doc
                .result
                .columns
                .iter()
                .map(|c| c.name.clone())
                .collect();
            let cur_name = col_names
                .get(self.stats_col)
                .cloned()
                .unwrap_or_else(|| "—".into());
            let weak = cx.entity().downgrade();
            let col_picker = ghost_button("df-stats-col", cur_name, Some(IconName::ChevronDown))
                .xsmall()
                .dropdown_menu(move |mut m, _, _| {
                    for (idx, name) in col_names.iter().enumerate() {
                        let w = weak.clone();
                        m = m.item(PopupMenuItem::new(name.clone()).on_click(move |_, _, cx| {
                            w.update(cx, |this, cx| {
                                this.stats_col = idx;
                                cx.notify();
                            })
                            .ok();
                        }));
                    }
                    m
                });

            let stats = self.doc.column_stats(self.stats_col);
            let kv = |k: &'static str, v: String| {
                div()
                    .flex()
                    .justify_between()
                    .py(px(2.))
                    .child(div().text_color(rgb(p.muted)).child(k))
                    .child(div().font_family(mono.clone()).child(v))
            };

            div()
                .flex_none()
                .w(px(260.))
                .h_full()
                .bg(rgb(p.sidebar2))
                .border_l_1()
                .border_color(rgb(p.border))
                .p_3()
                .text_xs()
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
                                .text_color(rgb(p.muted))
                                .child("COLUMN STATS"),
                        )
                        .child(col_picker),
                )
                .when_some(stats, |d, st| {
                    d.child(kv("Rows", thousands(st.total_rows as u64)))
                        .child(kv("Nulls", thousands(st.null_count as u64)))
                        .child(kv("Distinct", thousands(st.distinct_count as u64)))
                        .when_some(st.min_num, |d, v| d.child(kv("Min", format_compact_num(v))))
                        .when_some(st.max_num, |d, v| d.child(kv("Max", format_compact_num(v))))
                        .when_some(st.avg_num, |d, v| d.child(kv("Avg", format_compact_num(v))))
                        .when_some(st.sum_num, |d, v| d.child(kv("Sum", format_compact_num(v))))
                        .when(!st.top_values.is_empty(), |d| {
                            d.child(
                                div()
                                    .pt_2()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(p.muted))
                                    .child("TOP VALUES"),
                            )
                            .children(st.top_values.into_iter().map(|(val, cnt)| {
                                div()
                                    .flex()
                                    .justify_between()
                                    .gap_2()
                                    .child(
                                        div()
                                            .min_w_0()
                                            .truncate()
                                            .font_family(mono.clone())
                                            .child(val),
                                    )
                                    .child(div().text_color(rgb(p.muted)).child(format!("{cnt}")))
                            }))
                        })
                })
        });

        let footer = status_footer_frame(p)
            .text_xs()
            .text_color(rgb(p.muted))
            .child(format!(
                "{} / {} rows · {} cols{}",
                thousands(self.filtered.rows.len() as u64),
                thousands(self.doc.result.rows.len() as u64),
                self.doc.result.columns.len(),
                if self.doc.result.truncated {
                    " (capped at 100,000)"
                } else {
                    ""
                }
            ))
            .child(div().flex_1())
            .when_some(self.status.as_ref(), |d, (ok, msg)| {
                d.child(
                    div()
                        .text_color(rgb(if *ok { p.success } else { p.danger }))
                        .child(msg.clone()),
                )
            });

        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(p.bg))
            .text_color(rgb(p.text))
            .child(toolbar)
            .children(replace_strip)
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .child(div().flex_1().min_w_0().h_full().child(grid))
                    .children(stats_drawer),
            )
            .child(footer)
    }
}
