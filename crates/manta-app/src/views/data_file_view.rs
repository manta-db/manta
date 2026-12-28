//! Standalone Data Files view (no database connection required): inspect, filter, find & replace,
//! deduplicate, view column statistics, and save CSV / TSV / JSON / JSONL (XLSX opens read-only).

use manta_app::i18n::tr;
use manta_app::trf;
use std::cell::{Cell, RefCell};
use std::ops::Range;
use std::path::PathBuf;
use std::rc::Rc;

use gpui_kit::assets::IconName;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use manta_app::ui::menu::{DropdownMenuExt as _, MenuItem};
use manta_app::ui::components::{InputSize, MantaInputExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use manta_app::chart::format_compact_num;
use manta_app::data_file::{DataFileDoc, MAX_DATA_FILE_ROWS};
use manta_app::export::dialog::thousands;
use manta_app::export::options::Delimiter;
use manta_app::import::DataFormat;
use manta_app::ui::chrome::{
    TypeStyleExt, card_frame, empty_state, pane_footer_frame, pane_header_frame, sub_strip_frame,
    ui_rem,
};
use manta_app::ui::button::ButtonSize;
use manta_app::ui::components::{danger_button, ghost_button, icon_button, pill, primary_button};
use manta_app::ui::theme_runtime::{
    current_ui_prefs, mono_font, mono_font_size, palette, save_ui_prefs, ui_scale_factor,
    with_alpha,
};
use manta_app::ui::tokens::{GridMetrics, RADIUS_LG, TypeRole};
use manta_core::connection::EngineKind;
use manta_core::driver::QueryResult;

use crate::views::data_grid::{self, WheelGlide, column_widths_with_metrics};

pub enum DataFileEvent {
    Closed,
    ImportToConnection {
        connection_id: String,
        path: PathBuf,
    },
}

impl EventEmitter<DataFileEvent> for DataFileView {}

pub struct DataFileView {
    doc: DataFileDoc,
    connections: Vec<(String, String, EngineKind)>,
    filtered: QueryResult,
    col_widths: RefCell<(GridMetrics, Vec<Pixels>)>,
    filter_input: Entity<InputState>,
    show_sql: bool,
    sql_input: Entity<InputState>,
    sql_running: bool,
    sql_active: bool,
    sql_gen: u64,
    show_replace: bool,
    replace_col: Option<usize>,
    find_input: Entity<InputState>,
    replace_input: Entity<InputState>,
    show_stats: bool,
    stats_col: usize,
    confirm_discard: bool,
    saving: bool,
    view_width: Rc<Cell<Pixels>>,
    status: Option<(bool, String)>,
    list_scroll: UniformListScrollHandle,
    h_scroll: ScrollHandle,
    wheel: WheelGlide,
    _subscriptions: Vec<Subscription>,
}

impl DataFileView {
    pub fn new(
        doc: DataFileDoc,
        connections: Vec<(String, String, EngineKind)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let filtered = doc.result.clone();
        let m = Self::grid_metrics(cx);
        let col_widths = RefCell::new((m, column_widths_with_metrics(&filtered, m)));
        let filter_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr("Filter rows (or column:term)…"))
        });
        let sql_input = cx.new(|cx| {
            let mut s = InputState::new(window, cx)
                .placeholder(tr("DuckDB SQL over table `data` (e.g. SELECT * FROM data LIMIT 100)"));
            s.set_value("SELECT * FROM data LIMIT 100", window, cx);
            s
        });
        let find_input = cx.new(|cx| InputState::new(window, cx).placeholder(tr("Find text…")));
        let replace_input = cx.new(|cx| InputState::new(window, cx).placeholder(tr("Replace with…")));
        let s1 = cx.subscribe(&filter_input, |this: &mut Self, _, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::Change) {
                this.sql_active = false;
                this.refresh_filtered(cx);
            }
        });
        let s2 = cx.subscribe(&replace_input, |this: &mut Self, _, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::PressEnter { .. }) {
                this.run_replace(cx);
            }
        });
        let s3 = cx.subscribe(&sql_input, |this: &mut Self, _, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::PressEnter { .. }) && this.show_sql && !this.sql_running {
                this.run_sql_query(cx);
            }
        });
        Self {
            doc,
            connections,
            filtered,
            col_widths,
            filter_input,
            show_sql: false,
            sql_input,
            sql_running: false,
            sql_active: false,
            sql_gen: 0,
            show_replace: false,
            replace_col: None,
            find_input,
            replace_input,
            show_stats: false,
            stats_col: 0,
            confirm_discard: false,
            saving: false,
            view_width: Rc::new(Cell::new(px(0.))),
            status: None,
            list_scroll: UniformListScrollHandle::new(),
            h_scroll: ScrollHandle::new(),
            wheel: WheelGlide::default(),
            _subscriptions: vec![s1, s2, s3],
        }
    }

    pub fn is_dirty(&self) -> bool {
        self.doc.dirty
    }

    /// Shows the unsaved-changes confirmation strip when the user attempts to leave while dirty.
    pub fn prompt_discard(&mut self, cx: &mut Context<Self>) {
        self.confirm_discard = true;
        cx.notify();
    }

    fn grid_metrics(cx: &App) -> GridMetrics {
        current_ui_prefs(cx)
            .grid_density
            .metrics(mono_font_size(cx), ui_scale_factor(cx))
    }

    fn widths_for(&self, m: GridMetrics) -> Vec<Pixels> {
        let mut cache = self.col_widths.borrow_mut();
        if cache.0 != m {
            cache.1 = column_widths_with_metrics(&self.filtered, m);
            cache.0 = m;
        }
        cache.1.clone()
    }

    fn refresh_filtered(&mut self, cx: &mut Context<Self>) {
        let query = self.filter_input.read(cx).value().to_string();
        let indices = self.doc.filtered_indices(&query);
        self.filtered = self.doc.view_for_indices(&indices);
        let m = Self::grid_metrics(cx);
        *self.col_widths.borrow_mut() = (m, column_widths_with_metrics(&self.filtered, m));
        cx.notify();
    }

    fn run_sql_query(&mut self, cx: &mut Context<Self>) {
        let sql = self.sql_input.read(cx).value().to_string();
        let cols = self.doc.result.columns.clone();
        let rows = self.doc.result.rows.clone();
        self.sql_running = true;
        self.sql_gen = self.sql_gen.wrapping_add(1);
        let generation = self.sql_gen;
        cx.notify();

        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    manta_drivers::duckdb::query_tabular_with_duckdb(
                        &cols,
                        &rows,
                        &sql,
                        Some(MAX_DATA_FILE_ROWS),
                    )
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.sql_gen != generation {
                    return;
                }
                this.sql_running = false;
                match res {
                    Ok(qr) => {
                        let count = qr.rows.len();
                        let ms = qr.execution_time_ms;
                        this.filtered = qr;
                        let m = Self::grid_metrics(cx);
                        *this.col_widths.borrow_mut() =
                            (m, column_widths_with_metrics(&this.filtered, m));
                        this.sql_active = true;
                        this.status = Some((
                            true,
                            trf!("DuckDB SQL: {count} row(s) in {ms} ms.", count = thousands(count as u64), ms = ms),
                        ));
                    }
                    Err(e) => {
                        this.status = Some((false, e));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn reset_sql_view(&mut self, cx: &mut Context<Self>) {
        self.sql_active = false;
        self.status = None;
        self.refresh_filtered(cx);
    }

    fn import_to_connection(&mut self, connection_id: String, cx: &mut Context<Self>) {
        if self.sql_active || self.doc.dirty {
            let stem = self
                .doc
                .path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("data");
            let tmp = std::env::temp_dir().join(format!(
                "manta-import-{stem}-{}.csv",
                uuid::Uuid::new_v4()
            ));
            let rows_to_import = if self.sql_active {
                &self.filtered
            } else {
                &self.doc.result
            };
            match DataFileDoc::save_rows_to_path(&tmp, DataFormat::Csv, Delimiter::Comma, rows_to_import) {
                Ok(()) => {
                    cx.emit(DataFileEvent::ImportToConnection {
                        connection_id,
                        path: tmp,
                    });
                }
                Err(e) => {
                    self.status = Some((false, trf!("Could not stage rows for import: {err}", err = e)));
                    cx.notify();
                }
            }
        } else {
            cx.emit(DataFileEvent::ImportToConnection {
                connection_id,
                path: self.doc.path.clone(),
            });
        }
    }

    fn run_replace(&mut self, cx: &mut Context<Self>) {
        let find = self.find_input.read(cx).value().to_string();
        let repl = self.replace_input.read(cx).value().to_string();
        match self.doc.find_and_replace(&find, &repl, self.replace_col) {
            Ok(n) => {
                self.status = Some((true, trf!("Replaced {count} cell(s).", count = n)));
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
                        tr("No duplicate rows found.").into()
                    } else {
                        trf!("Removed {count} duplicate row(s).", count = thousands(n as u64))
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
                self.confirm_discard = false;
                self.status = Some((true, trf!("Saved {file}.", file = self.doc.file_name)));
                cx.notify();
            }
            Err(e) => {
                self.status = Some((false, e));
                cx.notify();
            }
        }
    }

    fn save_as_prompt(&mut self, filtered_only: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.saving {
            return;
        }
        let dir = self
            .doc
            .path
            .parent()
            .filter(|p| p.is_dir())
            .map(PathBuf::from)
            .or_else(|| current_ui_prefs(cx).export_dir.filter(|d| d.is_dir()))
            .or_else(dirs::home_dir)
            .unwrap_or_else(|| PathBuf::from("."));
        let stem = self
            .doc
            .path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("data");
        let suggested = if filtered_only {
            format!("{stem}_filtered.csv")
        } else if self.doc.read_only {
            format!("{stem}.csv")
        } else {
            self.doc.file_name.clone()
        };
        let filtered_snapshot = filtered_only.then(|| self.filtered.clone());
        self.saving = true;
        cx.notify();
        let rx = cx.prompt_for_new_path(&dir, Some(&suggested));
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(mut path))) = rx.await else {
                let _ = this.update(cx, |v, cx| {
                    v.saving = false;
                    cx.notify();
                });
                return;
            };
            if path.extension().is_none() {
                path.set_extension("csv");
            }
            let _ = this.update(cx, |v, cx| {
                v.saving = false;
                let res = if let Some(subset) = filtered_snapshot {
                    let (fmt, delim) = DataFileDoc::format_from_save_path(&path);
                    DataFileDoc::save_rows_to_path(&path, fmt, delim, &subset).map(|()| {
                        let name = path
                            .file_name()
                            .and_then(|s| s.to_str())
                            .unwrap_or("filtered.csv");
                        trf!("Exported {count} filtered row(s) to {file}.", count = subset.rows.len(), file = name)
                    })
                } else {
                    v.doc.save_as(path.clone()).map(|()| {
                        v.confirm_discard = false;
                        trf!("Saved as {file}.", file = v.doc.file_name)
                    })
                };
                match res {
                    Ok(msg) => {
                        if let Some(parent) = path.parent().map(PathBuf::from) {
                            save_ui_prefs(cx, |prefs| prefs.export_dir = Some(parent));
                        }
                        v.status = Some((true, msg));
                    }
                    Err(e) => v.status = Some((false, e)),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn request_close(&mut self, cx: &mut Context<Self>) {
        if self.doc.dirty {
            self.confirm_discard = true;
            cx.notify();
        } else {
            cx.emit(DataFileEvent::Closed);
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
            format!("{} · {}", self.doc.format.label(), tr("Read-only"))
        } else {
            self.doc.format.label().to_string()
        };

        let filter_active = !self.filter_input.read(cx).value().trim().is_empty();
        let save_disabled = !self.doc.dirty || self.doc.read_only || self.doc.result.truncated;
        let save_tooltip = if self.doc.read_only {
            tr("XLSX files are read-only in place — use Save As… to export CSV/JSON")
        } else if self.doc.result.truncated {
            tr("File truncated at 100,000 rows — use Save As… to avoid overwriting omitted rows")
        } else if !self.doc.dirty {
            tr("No unsaved changes")
        } else {
            tr("Save changes in place (Ctrl+S)")
        };

        // Narrow views fold the header: below 420px the filter moves to a strip under it, below
        // 300px the format pill hides, below 200px Save moves into `⋯`.
        let measured = f32::from(self.view_width.get());
        let width = if measured > 0.0 { measured } else { 1000.0 };
        let (filter_in_strip, pill_hidden, save_in_menu) = df_header_folds(width);
        let save_label_disabled = save_disabled;
        let weak_more = cx.entity().downgrade();
        let conns = self.connections.clone();
        let (read_only, saving) = (self.doc.read_only, self.saving);
        let (show_replace, show_stats, show_sql) =
            (self.show_replace, self.show_stats, self.show_sql || self.sql_active);
        let save_filtered = filter_active || self.sql_active;
        // Save stays in the header; every other control of the old toolbar lives in `⋯`.
        let more_menu = icon_button("df-more-actions", IconName::Ellipsis, tr("More actions"))
            .size(ButtonSize::IconSm)
            .flex_none()
            .dropdown_menu_with_anchor(Anchor::TopRight, move |mut menu, window, cx| {
                if save_in_menu {
                    let w = weak_more.clone();
                    menu = menu.item(
                        MenuItem::new(tr("Save"))
                            .icon(IconName::Save)
                            .disabled(save_label_disabled)
                            .on_click(move |_, _, cx| {
                                w.update(cx, |this, cx| this.save_doc(cx)).ok();
                            }),
                    );
                }
                let w = weak_more.clone();
                menu = menu.item(
                    MenuItem::new(tr("Find & Replace"))
                        .icon(IconName::Search)
                        .checked(show_replace)
                        .disabled(read_only)
                        .on_click(move |_, window, cx| {
                            w.update(cx, |this, cx| {
                                this.show_replace = !this.show_replace;
                                if this.show_replace {
                                    this.find_input.focus_handle(cx).focus(window, cx);
                                }
                                cx.notify();
                            })
                            .ok();
                        }),
                );
                let w = weak_more.clone();
                menu = menu.item(
                    MenuItem::new(tr("Deduplicate"))
                        .icon(IconName::BroomSparkles)
                        .disabled(read_only)
                        .on_click(move |_, _, cx| {
                            w.update(cx, |this, cx| this.run_dedup(cx)).ok();
                        }),
                );
                let w = weak_more.clone();
                menu = menu.item(
                    MenuItem::new(tr("Column Stats"))
                        .icon(IconName::Columns3)
                        .checked(show_stats)
                        .on_click(move |_, _, cx| {
                            w.update(cx, |this, cx| {
                                this.show_stats = !this.show_stats;
                                cx.notify();
                            })
                            .ok();
                        }),
                );
                let w = weak_more.clone();
                menu = menu.item(
                    MenuItem::new(tr("SQL Query"))
                        .icon(IconName::Terminal)
                        .checked(show_sql)
                        .on_click(move |_, window, cx| {
                            w.update(cx, |this, cx| {
                                this.show_sql = !this.show_sql;
                                if this.show_sql {
                                    this.sql_input.focus_handle(cx).focus(window, cx);
                                }
                                cx.notify();
                            })
                            .ok();
                        }),
                );
                menu = menu.separator();
                if !conns.is_empty() {
                    let w_sub = weak_more.clone();
                    let conns_sub = conns.clone();
                    menu = menu.submenu(tr("Import to DB"), window, cx, move |mut sub, _, _| {
                        sub = sub.scrollable(true).max_h(px(260.)).min_w(px(200.));
                        for (cid, cname, engine) in &conns_sub {
                            let id = cid.clone();
                            let w = w_sub.clone();
                            sub = sub.item(
                                MenuItem::new(format!("{cname} ({})", engine.short_badge()))
                                    .on_click(move |_, _, cx| {
                                        w.update(cx, |this, cx| {
                                            this.import_to_connection(id.clone(), cx);
                                        })
                                        .ok();
                                    }),
                            );
                        }
                        sub
                    });
                }
                if save_filtered {
                    let w = weak_more.clone();
                    menu = menu.item(
                        MenuItem::new(tr("Save Filtered…"))
                            .icon(IconName::Download)
                            .disabled(saving)
                            .on_click(move |_, window, cx| {
                                w.update(cx, |this, cx| this.save_as_prompt(true, window, cx))
                                    .ok();
                            }),
                    );
                }
                let w = weak_more.clone();
                menu.item(
                    MenuItem::new(tr("Save As…"))
                        .icon(IconName::Download)
                        .disabled(saving)
                        .on_click(move |_, window, cx| {
                            w.update(cx, |this, cx| this.save_as_prompt(false, window, cx))
                                .ok();
                        }),
                )
            });

        let card_content_inset = RADIUS_LG * (1.0 - std::f32::consts::FRAC_1_SQRT_2);
        let toolbar = pane_header_frame()
            .w_full()
            .min_w_0()
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .font_family(mono.clone())
                    .type_role(TypeRole::Body)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(p.text))
                    .child(title),
            )
            .when(!pill_hidden, |d| {
                d.child(div().flex_none().child(pill(
                    fmt_label,
                    None,
                    if self.doc.read_only { p.warning } else { p.accent },
                    with_alpha(if self.doc.read_only { p.warning } else { p.accent }, 0.14),
                )))
            })
            .child(div().flex_1())
            .when(!filter_in_strip, |d| {
                d.child(
                    div()
                        .w(px(200.))
                        .min_w(px(80.))
                        .child(Input::new(&self.filter_input).manta_input(InputSize::Regular)),
                )
            })
            .when(!save_in_menu, |d| {
                d.child(
                    primary_button("df-save", tr("Save"), Some(IconName::Save))
                        .flex_none()
                        .disabled(save_disabled)
                        .tooltip(save_tooltip)
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.save_doc(cx);
                        })),
                )
            })
            .child(more_menu)
            .child(
                icon_button("df-close", IconName::Close, tr("Close data file"))
                    .size(ButtonSize::IconSm)
                    .flex_none()
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.request_close(cx);
                    })),
            );

        let filter_strip = filter_in_strip.then(|| {
            sub_strip_frame(&p).w_full().min_w_0().child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(Input::new(&self.filter_input).manta_input(InputSize::Regular)),
            )
        });

        let discard_banner = self.confirm_discard.then(|| {
            sub_strip_frame(&p)
                .bg(with_alpha(p.warning, 0.12))
                .type_role(TypeRole::Body)
                .child(
                    div()
                        .flex_1()
                        .text_color(rgb(p.warning))
                        .child(trf!("Unsaved changes in {file}. Discard?", file = self.doc.file_name)),
                )
                .when(!save_disabled, |d| {
                    d.child(
                        primary_button("df-discard-save", tr("Save"), None)
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.save_doc(cx);
                                if !this.doc.dirty {
                                    cx.emit(DataFileEvent::Closed);
                                }
                            })),
                    )
                })
                .child(
                    danger_button("df-discard-yes", tr("Discard & Close"), None)
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.doc.dirty = false;
                            this.confirm_discard = false;
                            cx.emit(DataFileEvent::Closed);
                        })),
                )
                .child(
                    ghost_button("df-discard-cancel", tr("Cancel"), None)
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.confirm_discard = false;
                            cx.notify();
                        })),
                )
        });

        let sql_strip = self.show_sql.then(|| {
            sub_strip_frame(&p)
                .w_full()
                .type_role(TypeRole::Secondary)
                .gap_1p5()
                .child(pill(
                    "DuckDB",
                    None,
                    p.warning,
                    with_alpha(p.warning, 0.14),
                ))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(200.))
                        .child(Input::new(&self.sql_input).manta_input(InputSize::Regular)),
                )
                .child(
                    primary_button("df-sql-run", tr("Run SQL"), Some(IconName::Play))
                        .loading(self.sql_running)
                        .disabled(self.sql_running)
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.run_sql_query(cx);
                        })),
                )
                .when(self.sql_active, |d| {
                    d.child(
                        ghost_button("df-sql-reset", tr("Reset to File"), None)
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.reset_sql_view(cx);
                            })),
                    )
                })
        });

        let replace_strip = self.show_replace.then(|| {
            let col_names: Vec<String> = self
                .doc
                .result
                .columns
                .iter()
                .map(|c| c.name.clone())
                .collect();
            let scope_label = self
                .replace_col
                .and_then(|i| col_names.get(i))
                .map(|c| trf!("Col: {column}", column = c))
                .unwrap_or_else(|| tr("All columns").into());
            let selected_col = self.replace_col;
            let weak_rc = cx.entity().downgrade();
            let col_picker = ghost_button("df-replace-col", scope_label, Some(IconName::ChevronDown))
                .dropdown_menu(move |mut m, _, _| {
                    let w0 = weak_rc.clone();
                    m = m.item(
                        MenuItem::new(tr("All columns"))
                            .checked(selected_col.is_none())
                            .on_click(move |_, _, cx| {
                                w0.update(cx, |this, cx| {
                                    this.replace_col = None;
                                    cx.notify();
                                })
                                .ok();
                            }),
                    );
                    for (idx, name) in col_names.iter().enumerate() {
                        let w = weak_rc.clone();
                        m = m.item(
                            MenuItem::new(name.clone())
                                .checked(selected_col == Some(idx))
                                .on_click(move |_, _, cx| {
                                    w.update(cx, |this, cx| {
                                        this.replace_col = Some(idx);
                                        cx.notify();
                                    })
                                    .ok();
                                }),
                        );
                    }
                    m
                });

            sub_strip_frame(&p)
                .type_role(TypeRole::Secondary)
                .child(col_picker)
                .child(
                    div()
                        .w(px(170.))
                        .child(Input::new(&self.find_input).manta_input(InputSize::Regular)),
                )
                .child(
                    div()
                        .w(px(170.))
                        .child(Input::new(&self.replace_input).manta_input(InputSize::Regular)),
                )
                .child(
                    primary_button("df-replace-all", tr("Replace All"), None)
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.run_replace(cx);
                        })),
                )
        });

        let grid: AnyElement = if self.filtered.columns.is_empty() {
            empty_state(&p, tr("Empty file — no columns found")).into_any_element()
        } else {
            let m = Self::grid_metrics(cx);
            let widths = self.widths_for(m);
            let header = data_grid::header_row_with_metrics(
                &p,
                m,
                self.filtered.columns.iter().enumerate().map(|(c, col)| {
                    data_grid::header_cell_with_metrics(&p, m, c, widths[c], col, false, None)
                }),
            );
            let rows = uniform_list(
                "df-rows",
                self.filtered.rows.len(),
                cx.processor(move |this, range: Range<usize>, window, cx| {
                    let m = Self::grid_metrics(cx);
                    let widths = this.widths_for(m);
                    data_grid::read_only_rows_with_metrics(
                        &p,
                        m,
                        &this.filtered,
                        &widths,
                        range,
                        &this.h_scroll,
                        window,
                    )
                }),
            );
            data_grid::frame_with_metrics(
                cx,
                m,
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
                .dropdown_menu(move |mut m, _, _| {
                    for (idx, name) in col_names.iter().enumerate() {
                        let w = weak.clone();
                        m = m.item(MenuItem::new(name.clone()).on_click(move |_, _, cx| {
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
                    .child(
                        div()
                            .type_role(TypeRole::Secondary)
                            .text_color(rgb(p.muted))
                            .child(k),
                    )
                    .child(
                        div()
                            .type_role(TypeRole::Body)
                            .font_family(mono.clone())
                            .child(v),
                    )
            };

            div()
                .id("df-stats-drawer")
                .flex_none()
                .w(ui_rem(260.))
                .h_full()
                .overflow_y_scroll()
                .bg(rgb(p.sidebar2))
                .border_l_1()
                .border_color(rgb(p.border))
                .p_3()
                .type_role(TypeRole::Body)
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
                                .type_role(TypeRole::GroupLabel)
                                .text_color(rgb(p.muted))
                                .child(tr("COLUMN STATS")),
                        )
                        .child(col_picker),
                )
                .child(
                    div()
                        .type_role(TypeRole::Secondary)
                        .text_color(rgb(p.muted))
                        .child(trf!("Stats cover full loaded file ({count} rows)", count = thousands(self.doc.result.rows.len() as u64))),
                )
                .when_some(stats, |d, st| {
                    d.child(kv(tr("Rows"), thousands(st.total_rows as u64)))
                        .child(kv(tr("Nulls"), thousands(st.null_count as u64)))
                        .child(kv(tr("Distinct"), thousands(st.distinct_count as u64)))
                        .when_some(st.min_num, |d, v| d.child(kv(tr("Min"), format_compact_num(v))))
                        .when_some(st.max_num, |d, v| d.child(kv(tr("Max"), format_compact_num(v))))
                        .when_some(st.avg_num, |d, v| d.child(kv(tr("Avg"), format_compact_num(v))))
                        .when_some(st.sum_num, |d, v| d.child(kv(tr("Sum"), format_compact_num(v))))
                        .when(!st.top_values.is_empty(), |d| {
                            d.child(
                                div()
                                    .pt_2()
                                    .type_role(TypeRole::GroupLabel)
                                    .text_color(rgb(p.muted))
                                    .child(tr("TOP VALUES")),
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
                                            .type_role(TypeRole::Body)
                                            .font_family(mono.clone())
                                            .child(val),
                                    )
                                    .child(
                                        div()
                                            .type_role(TypeRole::Secondary)
                                            .text_color(rgb(p.muted))
                                            .child(format!("{cnt}")),
                                    )
                            }))
                        })
                })
        });

        let footer = pane_footer_frame(&p)
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .child({
                        let shown = thousands(self.filtered.rows.len() as u64);
                        let total = thousands(self.doc.result.rows.len() as u64);
                        let cols = self.doc.result.columns.len();
                        if self.doc.result.truncated {
                            trf!(
                                "{shown} / {total} rows · {cols} cols (capped at 100,000)",
                                shown = shown,
                                total = total,
                                cols = cols
                            )
                        } else {
                            trf!("{shown} / {total} rows · {cols} cols", shown = shown, total = total, cols = cols)
                        }
                    }),
            )
            .child(div().flex_1())
            .when_some(self.status.as_ref(), |d, (ok, msg)| {
                d.child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_color(rgb(if *ok { p.success } else { p.danger }))
                        .child(msg.clone()),
                )
            });

        div()
            .size_full()
            .flex()
            .flex_col()
            .relative()
            .child(data_grid::width_probe(self.view_width.clone(), cx.entity().downgrade()))
            .text_color(rgb(p.text))
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                let primary = ev.keystroke.modifiers.control || ev.keystroke.modifiers.platform;
                let key = ev.keystroke.key.to_ascii_lowercase();
                if primary && key == "s" {
                    if !this.doc.read_only && !this.doc.result.truncated && this.doc.dirty {
                        this.save_doc(cx);
                    } else {
                        this.save_as_prompt(false, window, cx);
                    }
                    cx.stop_propagation();
                } else if primary && key == "f" && !this.doc.read_only {
                    this.show_replace = !this.show_replace;
                    if this.show_replace {
                        this.find_input.focus_handle(cx).focus(window, cx);
                    }
                    cx.notify();
                    cx.stop_propagation();
                } else if key == "escape" {
                    if this.confirm_discard {
                        this.confirm_discard = false;
                        cx.notify();
                        cx.stop_propagation();
                    } else if this.show_replace {
                        this.show_replace = false;
                        cx.notify();
                        cx.stop_propagation();
                    } else if this.show_sql {
                        this.show_sql = false;
                        cx.notify();
                        cx.stop_propagation();
                    } else if this.show_stats {
                        this.show_stats = false;
                        cx.notify();
                        cx.stop_propagation();
                    }
                }
            }))
            .child(
                card_frame(&p)
                    .size_full()
                    .child(toolbar)
                    .child(
                        // Inset like a pane card so square view corners clear the rounded ones.
                        div()
                            .flex_1()
                            .min_h_0()
                            .flex()
                            .flex_col()
                            .px(px(card_content_inset))
                            .pb(px(card_content_inset))
                            .children(filter_strip)
                            .children(discard_banner)
                            .children(sql_strip)
                            .children(replace_strip)
                            .child(
                                div()
                                    .flex_1()
                                    .min_h_0()
                                    .flex()
                                    .child(div().flex_1().min_w_0().h_full().child(grid))
                                    .children(stats_drawer),
                            )
                            .child(footer),
                    ),
            )
    }
}

/// Which parts of the data file header fold at `width_px`: `(filter moves to a strip, format pill
/// hidden, Save moves into ⋯)`.
fn df_header_folds(width_px: f32) -> (bool, bool, bool) {
    (width_px < 420.0, width_px < 300.0, width_px < 200.0)
}

#[cfg(test)]
mod header_fold_tests {
    use super::df_header_folds;

    #[test]
    fn header_folds_by_width() {
        assert_eq!(df_header_folds(800.0), (false, false, false));
        assert_eq!(df_header_folds(420.0), (false, false, false));
        assert_eq!(df_header_folds(419.9), (true, false, false));
        assert_eq!(df_header_folds(300.0), (true, false, false));
        assert_eq!(df_header_folds(299.9), (true, true, false));
        assert_eq!(df_header_folds(200.0), (true, true, false));
        assert_eq!(df_header_folds(199.9), (true, true, true));
    }
}
