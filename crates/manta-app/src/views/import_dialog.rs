//! Modal dialog for importing CSV / TSV / JSON / JSONL / XLSX into an existing or new table.

use manta_app::ui::chrome::CornerExt as _;
use manta_app::ui::components::{InputSize, MantaInputExt as _, checkbox_sized, popover_frame};
use gpui_kit::assets::IconName;
use gpui_kit::base::FocusTrapElement as _;
use manta_app::ui::button::{ButtonSize, MantaButton};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::popover::Popover;
use gpui_kit::component::Icon;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use manta_app::export::Delimiter;
use manta_app::export::dialog::size_label;
use manta_app::grid::object_ref;
use manta_app::import::dialog::{ImportDataModel, TargetMode};
use manta_app::import::infer::DOCUMENT_FIELD_TYPES;
use manta_app::import::run::DataImportRequest;
use manta_app::import::tabular::sample_file;
use manta_app::import::{CsvImportDefaults, ImportFileKind};
use manta_app::ui::chrome::{ModalKind, TypeStyleExt as _, modal_shell, modal_spec, ui_rem};
use manta_app::ui::components::{danger_button, ghost_button, kbd, primary_button};
use manta_app::ui::theme_runtime::{
    current_ui_prefs, mono_font, mono_font_size, palette, save_ui_prefs, with_alpha,
};
use manta_app::ui::tokens::{Palette, TypeRole};
use manta_core::connection::EnvTag;
use manta_core::driver::RowErrorPolicy;

const LABEL_W: f32 = 86.;
const SAMPLE_ROWS: usize = 200;
const PREVIEW_ROWS: usize = 4;

pub enum ImportDialogEvent {
    Confirmed(DataImportRequest, Box<ImportDataModel>),
    ChangeFile,
    Cancelled,
}

impl EventEmitter<ImportDialogEvent> for ImportDialog {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActivePopover {
    ExistingTable,
    NewSchema,
    ColumnMap(usize),
    DocumentFieldType(usize),
}

pub struct ImportDialog {
    model: ImportDataModel,
    subtitle: String,
    focus: FocusHandle,
    active_popover: Option<ActivePopover>,
    restored_saved_mapping: bool,
    suppress_saved_mapping: bool,
    show_ddl: bool,
    resample_error: Option<String>,
    new_table_input: Entity<InputState>,
    prod_input: Entity<InputState>,
    col_name_inputs: Vec<Entity<InputState>>,
    col_type_inputs: Vec<Entity<InputState>>,
    _subscriptions: Vec<Subscription>,
    _col_subscriptions: Vec<Subscription>,
}

impl ImportDialog {
    pub fn new(
        model: ImportDataModel,
        subtitle: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let is_doc = model.is_document_engine();
        let new_table_placeholder = if is_doc {
            "collection_name"
        } else {
            "table_name"
        };
        let new_table_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(new_table_placeholder)
                .default_value(model.new_table_name.clone())
        });
        let prod_placeholder = model.prod_confirm_target();
        let prod_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(prod_placeholder)
                .default_value(model.prod_confirm.clone())
        });

        let subscriptions = vec![
            cx.subscribe_in(
                &new_table_input,
                window,
                |this: &mut Self, input, ev: &InputEvent, window, cx| {
                    if matches!(ev, InputEvent::Change) {
                        this.model.new_table_name = input.read(cx).value().to_string();
                        this.sync_prod_input(window, cx);
                        cx.notify();
                    }
                },
            ),
            cx.subscribe(&prod_input, |this: &mut Self, input, ev: &InputEvent, cx| {
                if matches!(ev, InputEvent::Change) {
                    this.model.prod_confirm = input.read(cx).value().to_string();
                    cx.notify();
                }
            }),
        ];

        let mut dlg = Self {
            model,
            subtitle,
            focus: cx.focus_handle(),
            active_popover: None,
            restored_saved_mapping: false,
            suppress_saved_mapping: false,
            show_ddl: false,
            resample_error: None,
            new_table_input,
            prod_input,
            col_name_inputs: Vec::new(),
            col_type_inputs: Vec::new(),
            _subscriptions: subscriptions,
            _col_subscriptions: Vec::new(),
        };
        dlg.try_restore_saved_mapping(cx);
        dlg.rebuild_inferred_inputs(window, cx);
        dlg
    }

    fn try_restore_saved_mapping(&mut self, cx: &App) {
        self.restored_saved_mapping = false;
        if self.suppress_saved_mapping {
            return;
        }
        let Some(key) = self.model.mapping_key() else {
            return;
        };
        let prefs = current_ui_prefs(cx);
        if let Some(saved) = prefs.import_mappings.get(&key)
            && self.model.apply_saved_mapping(saved) > 0
        {
            self.restored_saved_mapping = true;
        }
    }

    pub fn focus_initial(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus.focus(window, cx);
    }

    fn sync_prod_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.model.prod_confirm.clear();
        let placeholder = self.model.prod_confirm_target();
        self.prod_input.update(cx, |input, cx| {
            input.set_value("", window, cx);
            input.set_placeholder(placeholder, window, cx);
        });
    }

    fn rebuild_inferred_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.col_name_inputs.clear();
        self.col_type_inputs.clear();
        self._col_subscriptions.clear();

        for (idx, col) in self.model.inferred_cols.iter().enumerate() {
            let name_in = cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("column")
                    .default_value(col.name.clone())
            });
            let type_in = cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("TEXT")
                    .default_value(col.data_type.clone())
            });
            let s1 = cx.subscribe(&name_in, move |this: &mut Self, input, ev: &InputEvent, cx| {
                if matches!(ev, InputEvent::Change)
                    && let Some(c) = this.model.inferred_cols.get_mut(idx)
                {
                    c.name = input.read(cx).value().to_string();
                    cx.notify();
                }
            });
            let s2 = cx.subscribe(&type_in, move |this: &mut Self, input, ev: &InputEvent, cx| {
                if matches!(ev, InputEvent::Change)
                    && let Some(c) = this.model.inferred_cols.get_mut(idx)
                {
                    c.data_type = input.read(cx).value().to_string();
                    cx.notify();
                }
            });
            self.col_name_inputs.push(name_in);
            self.col_type_inputs.push(type_in);
            self._col_subscriptions.push(s1);
            self._col_subscriptions.push(s2);
        }
    }

    fn resample(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let ImportFileKind::Data(fmt) = self.model.probe.kind else {
            return;
        };
        let opts = self.model.csv_opts;
        save_ui_prefs(cx, move |p| {
            p.import_csv = CsvImportDefaults {
                has_header: opts.has_header,
                null_empty: opts.null_empty,
                trim: opts.trim,
            };
        });
        match sample_file(&self.model.probe.path, fmt, opts, SAMPLE_ROWS) {
            Ok(sample) => {
                self.resample_error = None;
                self.model.update_sample(sample);
                self.try_restore_saved_mapping(cx);
                self.rebuild_inferred_inputs(window, cx);
            }
            Err(e) => {
                self.resample_error = Some(e);
            }
        }
        cx.notify();
    }

    fn confirm(&mut self, cx: &mut Context<Self>) {
        if let Ok(req) = self.model.build_request() {
            if let Some(key) = self.model.mapping_key() {
                let snap = self.model.saved_mapping_snapshot();
                save_ui_prefs(cx, move |p| p.save_import_mapping(key, snap));
            }
            cx.emit(ImportDialogEvent::Confirmed(
                req,
                Box::new(self.model.clone()),
            ));
        }
    }

    fn cancel(&mut self, cx: &mut Context<Self>) {
        cx.emit(ImportDialogEvent::Cancelled);
    }

    fn render_file_row(&self, p: &Palette, cx: &mut Context<Self>) -> Div {
        let fmt_badge = match self.model.probe.kind {
            ImportFileKind::Data(f) => f.label(),
            ImportFileKind::Sql { .. } => "SQL",
        };
        div()
            .flex()
            .items_center()
            .gap_2p5()
            .child(row_label(p, "Source file"))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_2p5()
                    .py_1()
                    .corner_md()
                    .border_1()
                    .border_color(rgb(p.border))
                    .bg(rgb(p.panel))
                    .child(Icon::new(IconName::File).size_3p5().text_color(rgb(p.muted)))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .font_family(mono_font(cx))
                            .font_weight(FontWeight::MEDIUM)
                            .child(self.model.probe.file_name.clone()),
                    )
                    .child(
                        div()
                            .flex_none()
                            .type_role(TypeRole::Secondary)
                            .text_color(rgb(p.muted))
                            .child(size_label(self.model.probe.file_size)),
                    )
                    .child(
                        div()
                            .flex_none()
                            .px_1p5()
                            .py(px(1.))
                            .rounded_full()
                            .border_1()
                            .border_color(with_alpha(p.accent, 0.5))
                            .bg(with_alpha(p.accent, 0.12))
                            .type_role(TypeRole::Micro)
                            .text_color(rgb(p.accent))
                            .child(fmt_badge),
                    )
                    .child(div().flex_1())
                    .child(
                        ghost_button("import-change-file", "Change file…", None)
                            .on_click(cx.listener(|_, _: &ClickEvent, _, cx| {
                                cx.emit(ImportDialogEvent::ChangeFile);
                            })),
                    ),
            )
    }

    fn render_target_row(&self, p: &Palette, cx: &mut Context<Self>) -> Div {
        let mode = self.model.target_mode;
        let is_doc = self.model.is_document_engine();
        let weak = cx.entity().downgrade();

        let target_control = match mode {
            TargetMode::Existing => {
                let current = self.model.existing_table.clone().unwrap_or_else(|| {
                    if is_doc {
                        "Select collection…".into()
                    } else {
                        "Select table…".into()
                    }
                });
                let open = self.active_popover == Some(ActivePopover::ExistingTable);
                let tables: Vec<String> = self
                    .model
                    .tables
                    .iter()
                    .map(|t| object_ref(self.model.engine, t.schema.as_deref(), &t.name))
                    .collect();
                let trigger = MantaButton::new("import-existing-table-btn")
                    .label(current.clone())
                    .outline()
                    .icon(IconName::ChevronDown);

                Popover::new("import-existing-table-pop")
                    .anchor(Anchor::TopLeft)
                    .open(open)
                    .on_open_change(move |is_open, _, cx| {
                        let _ = weak.update(cx, |this, cx| {
                            this.active_popover =
                                (*is_open).then_some(ActivePopover::ExistingTable);
                            cx.notify();
                        });
                    })
                    .trigger(trigger)
                    .map(|pop| popover_frame(pop, cx))
                    .child(
                        div()
                            .id("import-table-list")
                            .w(px(240.))
                            .max_h(px(220.))
                            .overflow_y_scroll()
                            .flex()
                            .flex_col()
                            .children(tables.into_iter().enumerate().map(|(i, tbl)| {
                                let selected = self.model.existing_table.as_deref() == Some(&tbl);
                                let val = tbl.clone();
                                div()
                                    .id(("imp-tbl-opt", i))
                                    .px_2()
                                    .py_1()
                                    .corner_sm()
                                    .font_family(mono_font(cx))
                                    .type_role(TypeRole::Body)
                                    .cursor_pointer()
                                    .when(selected, |d| d.bg(rgb(p.selected)))
                                    .hover(|d| d.bg(rgb(p.hover)))
                                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                        this.model.select_existing_table(val.clone());
                                        this.suppress_saved_mapping = false;
                                        this.try_restore_saved_mapping(cx);
                                        this.active_popover = None;
                                        this.sync_prod_input(window, cx);
                                        cx.notify();
                                    }))
                                    .child(tbl)
                            })),
                    )
                    .into_any_element()
            }
            TargetMode::New => {
                let mut row = div().flex().items_center().gap_1p5();
                if self.model.engine.spec().uses_schema_namespace {
                    let cur_schema = self
                        .model
                        .new_schema
                        .clone()
                        .unwrap_or_else(|| {
                            self.model
                                .engine
                                .spec()
                                .default_schema
                                .unwrap_or("public")
                                .into()
                        });
                    let open = self.active_popover == Some(ActivePopover::NewSchema);
                    let schemas = self.model.available_schemas();
                    let trigger = MantaButton::new("import-new-schema-btn")
                        .label(cur_schema.clone())
                        .outline()
                        .icon(IconName::ChevronDown);
                    row = row
                        .child(
                            Popover::new("import-new-schema-pop")
                                .anchor(Anchor::TopLeft)
                                .open(open)
                                .on_open_change(move |is_open, _, cx| {
                                    let _ = weak.update(cx, |this, cx| {
                                        this.active_popover =
                                            (*is_open).then_some(ActivePopover::NewSchema);
                                        cx.notify();
                                    });
                                })
                                .trigger(trigger)
                                .map(|pop| popover_frame(pop, cx))
                                .child(
                                    div()
                                        .id("import-schema-list")
                                        .w(px(160.))
                                        .max_h(px(180.))
                                        .overflow_y_scroll()
                                        .flex()
                                        .flex_col()
                                        .children(schemas.into_iter().enumerate().map(|(i, s)| {
                                            let selected = s == cur_schema;
                                            let val = s.clone();
                                            div()
                                                .id(("imp-sch-opt", i))
                                                .px_2()
                                                .py_1()
                                                .corner_sm()
                                                .font_family(mono_font(cx))
                                                .type_role(TypeRole::Body)
                                                .cursor_pointer()
                                                .when(selected, |d| d.bg(rgb(p.selected)))
                                                .hover(|d| d.bg(rgb(p.hover)))
                                                .on_click(cx.listener(
                                                    move |this, _: &ClickEvent, _, cx| {
                                                        this.model.new_schema = Some(val.clone());
                                                        this.active_popover = None;
                                                        cx.notify();
                                                    },
                                                ))
                                                .child(s)
                                        })),
                                ),
                        )
                        .child(div().text_color(rgb(p.muted)).child("."));
                }
                row.child(
                    div()
                        .w(px(200.))
                        .child(Input::new(&self.new_table_input).manta_input(InputSize::Regular)),
                )
                .into_any_element()
            }
        };

        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2p5()
            .child(row_label(p, "Target"))
            .child(
                div()
                    .flex()
                    .flex_none()
                    .corner_md()
                    .border_1()
                    .border_color(rgb(p.border))
                    .overflow_hidden()
                    .child(
                        MantaButton::new("import-mode-existing")
                            .label(if is_doc {
                                "Existing collection"
                            } else {
                                "Existing table"
                            })
                            .ghost()
                            .selected(mode == TargetMode::Existing)
                            .disabled(self.model.tables.is_empty())
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.model.target_mode = TargetMode::Existing;
                                this.active_popover = None;
                                this.try_restore_saved_mapping(cx);
                                this.sync_prod_input(window, cx);
                                cx.notify();
                            })),
                    )
                    .child(
                        MantaButton::new("import-mode-new")
                            .label(if is_doc {
                                "New collection"
                            } else {
                                "New table"
                            })
                            .ghost()
                            .selected(mode == TargetMode::New)
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.model.target_mode = TargetMode::New;
                                this.active_popover = None;
                                this.sync_prod_input(window, cx);
                                cx.notify();
                            })),
                    ),
            )
            .child(target_control)
    }

    fn render_csv_options(&self, p: &Palette, cx: &mut Context<Self>) -> Option<Div> {
        let ImportFileKind::Data(fmt) = self.model.probe.kind else {
            return None;
        };
        if !fmt.is_delimited() {
            return None;
        }
        let opts = self.model.csv_opts;
        let delims = [
            (Delimiter::Comma, "Comma"),
            (Delimiter::Semicolon, "Semicolon"),
            (Delimiter::Tab, "Tab"),
        ];

        Some(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2p5()
                .child(row_label(p, "CSV options"))
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .corner_md()
                        .border_1()
                        .border_color(rgb(p.border))
                        .overflow_hidden()
                        .children(delims.into_iter().enumerate().map(|(i, (d, label))| {
                            MantaButton::new(("import-delim", i))
                                .label(label)
                                .ghost()
                                .selected(opts.delimiter == d)
                                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                    this.model.csv_opts.delimiter = d;
                                    this.resample(window, cx);
                                }))
                        })),
                )
                .child(
                    checkbox_sized(Checkbox::new("import-csv-header"))
                        .label("Header row")
                        .checked(opts.has_header)
                        .on_click(cx.listener(|this, checked: &bool, window, cx| {
                            this.model.csv_opts.has_header = *checked;
                            this.resample(window, cx);
                        })),
                )
                .child(
                    checkbox_sized(Checkbox::new("import-csv-null"))
                        .label("Empty → NULL")
                        .checked(opts.null_empty)
                        .on_click(cx.listener(|this, checked: &bool, window, cx| {
                            this.model.csv_opts.null_empty = *checked;
                            this.resample(window, cx);
                        })),
                )
                .child(
                    checkbox_sized(Checkbox::new("import-csv-trim"))
                        .label("Trim")
                        .checked(opts.trim)
                        .on_click(cx.listener(|this, checked: &bool, window, cx| {
                            this.model.csv_opts.trim = *checked;
                            this.resample(window, cx);
                        })),
                ),
        )
    }

    fn render_mapping_section(&self, p: &Palette, cx: &mut Context<Self>) -> Div {
        let total = self.model.mappings.len();
        let mapped = self.model.mapped_count();
        let target_cols: Vec<(String, String)> = self
            .model
            .writable_target_columns()
            .into_iter()
            .map(|c| {
                let mut desc = c.data_type.to_lowercase();
                if !c.nullable {
                    desc.push_str(" · NOT NULL");
                }
                (c.name.clone(), desc)
            })
            .collect();
        let warnings = self.model.unmapped_not_null_warnings();

        let rows = self.model.mappings.iter().enumerate().map(|(idx, m)| {
            let weak = cx.entity().downgrade();
            let open = self.active_popover == Some(ActivePopover::ColumnMap(idx));
            let label = m
                .target_column
                .clone()
                .unwrap_or_else(|| "— Skip —".to_string());
            let trigger = MantaButton::new(("imp-map-btn", idx))
                .label(label)
                .outline()
                .icon(IconName::ChevronDown);
            let opts = target_cols.clone();
            let cur_target = m.target_column.clone();

            div()
                .flex()
                .items_center()
                .gap_2()
                .px_2p5()
                .py_1()
                .border_b_1()
                .border_color(rgb(p.grid_line))
                .type_role(TypeRole::Body)
                .child(
                    div()
                        .w(px(160.))
                        .truncate()
                        .font_family(mono_font(cx))
                        .child(m.source_name.clone()),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .font_family(mono_font(cx))
                        .type_role(TypeRole::Secondary)
                        .text_color(rgb(p.muted))
                        .child(m.sample.clone()),
                )
                .child(
                    Popover::new(("imp-map-pop", idx))
                        .anchor(Anchor::TopLeft)
                        .open(open)
                        .on_open_change(move |is_open, _, cx| {
                            let _ = weak.update(cx, |this, cx| {
                                this.active_popover =
                                    (*is_open).then_some(ActivePopover::ColumnMap(idx));
                                cx.notify();
                            });
                        })
                        .trigger(trigger)
                        .map(|pop| popover_frame(pop, cx))
                        .child(
                            div()
                                .id(("imp-map-list", idx))
                                .w(px(230.))
                                .max_h(px(200.))
                                .overflow_y_scroll()
                                .flex()
                                .flex_col()
                                .child(
                                    div()
                                        .id(("imp-map-skip", idx))
                                        .px_2()
                                        .py_1()
                                        .corner_sm()
                                        .type_role(TypeRole::Body)
                                        .text_color(rgb(p.muted))
                                        .cursor_pointer()
                                        .when(cur_target.is_none(), |d| d.bg(rgb(p.selected)))
                                        .hover(|d| d.bg(rgb(p.hover)))
                                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                            if let Some(slot) = this.model.mappings.get_mut(idx) {
                                                slot.target_column = None;
                                            }
                                            this.restored_saved_mapping = false;
                                            this.active_popover = None;
                                            cx.notify();
                                        }))
                                        .child("— Skip —"),
                                )
                                .children(opts.into_iter().enumerate().map(|(ci, (cname, cdesc))| {
                                    let selected = cur_target.as_deref() == Some(&cname);
                                    let pick = cname.clone();
                                    div()
                                        .id(("imp-map-col", idx * 512 + ci))
                                        .flex()
                                        .items_center()
                                        .justify_between()
                                        .gap_2()
                                        .px_2()
                                        .py_1()
                                        .corner_sm()
                                        .type_role(TypeRole::Body)
                                        .cursor_pointer()
                                        .when(selected, |d| d.bg(rgb(p.selected)))
                                        .hover(|d| d.bg(rgb(p.hover)))
                                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                            if let Some(slot) = this.model.mappings.get_mut(idx) {
                                                slot.target_column = Some(pick.clone());
                                            }
                                            this.restored_saved_mapping = false;
                                            this.active_popover = None;
                                            cx.notify();
                                        }))
                                        .child(
                                            div()
                                                .font_family(mono_font(cx))
                                                .truncate()
                                                .child(cname),
                                        )
                                        .child(
                                            div()
                                                .flex_none()
                                                .type_role(TypeRole::Micro)
                                                .text_color(rgb(p.muted))
                                                .child(cdesc),
                                        )
                                })),
                        ),
                )
        });

        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .corner_md()
                    .border_1()
                    .border_color(rgb(p.border))
                    .bg(rgb(p.bg))
                    .overflow_hidden()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .px_2p5()
                            .py_1()
                            .bg(rgb(p.thead))
                            .border_b_1()
                            .border_color(rgb(p.border))
                            .type_role(TypeRole::Secondary)
                            .text_color(rgb(p.muted))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(format!(
                                        "Column mapping · {mapped} of {total} source columns mapped"
                                    ))
                                    .when(self.restored_saved_mapping, |d| {
                                        d.child(
                                            div()
                                                .px_1p5()
                                                .py(px(1.))
                                                .corner_sm()
                                                .bg(with_alpha(p.accent, 0.14))
                                                .text_color(rgb(p.accent))
                                                .child("Saved mapping"),
                                        )
                                        .child(
                                            ghost_button("import-reset-mapping", "Auto-match", None)
                                                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                                    this.model.reset_mappings_to_auto();
                                                    this.restored_saved_mapping = false;
                                                    this.suppress_saved_mapping = true;
                                                    cx.notify();
                                                })),
                                        )
                                    }),
                            )
                            .child(format!("{} rows sampled", self.model.sample.rows.len())),
                    )
                    .child(
                        div()
                            .id("import-map-scroll")
                            .max_h(px(175.))
                            .overflow_y_scroll()
                            .children(rows),
                    ),
            )
            .when(!warnings.is_empty(), |d| {
                d.child(
                    div()
                        .flex()
                        .items_start()
                        .gap_2()
                        .px_2p5()
                        .py_1p5()
                        .corner_md()
                        .border_1()
                        .border_color(with_alpha(p.warning, 0.45))
                        .bg(with_alpha(p.warning, 0.12))
                        .type_role(TypeRole::Secondary)
                        .child(
                            Icon::new(IconName::TriangleAlert)
                                .size_3p5()
                                .flex_none()
                                .text_color(rgb(p.warning)),
                        )
                        .child(format!(
                            "Unmapped NOT NULL column(s) without default: {}. Rows may fail unless mapped.",
                            warnings.join(", ")
                        )),
                )
            })
    }

    fn render_new_table_section(&self, p: &Palette, cx: &mut Context<Self>) -> Div {
        let rows = self
            .model
            .inferred_cols
            .iter()
            .enumerate()
            .map(|(idx, col)| {
                let name_in = &self.col_name_inputs[idx];
                let type_in = &self.col_type_inputs[idx];
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_2p5()
                    .py_1()
                    .border_b_1()
                    .border_color(rgb(p.grid_line))
                    .type_role(TypeRole::Body)
                    .child(
                        div()
                            .w(px(130.))
                            .truncate()
                            .font_family(mono_font(cx))
                            .text_color(rgb(p.muted))
                            .child(col.source_name.clone()),
                    )
                    .child(
                        div()
                            .w(px(160.))
                            .child(Input::new(name_in).manta_input(InputSize::Regular)),
                    )
                    .child(
                        div()
                            .w(px(150.))
                            .child(Input::new(type_in).manta_input(InputSize::Regular)),
                    )
                    .child(
                        checkbox_sized(Checkbox::new(("imp-col-null", idx)))
                            .label("Nullable")
                            .checked(col.nullable)
                            .on_click(cx.listener(move |this, checked: &bool, _, cx| {
                                if let Some(c) = this.model.inferred_cols.get_mut(idx) {
                                    c.nullable = *checked;
                                    cx.notify();
                                }
                            })),
                    )
            });

        let ddl_toggle_label = if self.show_ddl {
            "Hide Preview DDL"
        } else {
            "Show Preview DDL"
        };

        div()
            .corner_md()
            .border_1()
            .border_color(rgb(p.border))
            .bg(rgb(p.bg))
            .overflow_hidden()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .px_2p5()
                    .py_1()
                    .bg(rgb(p.thead))
                    .border_b_1()
                    .border_color(rgb(p.border))
                    .type_role(TypeRole::Secondary)
                    .text_color(rgb(p.muted))
                    .child(format!(
                        "Inferred columns ({} sampled rows)",
                        self.model.sample.rows.len()
                    ))
                    .child(
                        ghost_button("import-toggle-ddl", ddl_toggle_label, None)
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.show_ddl = !this.show_ddl;
                                cx.notify();
                            })),
                    ),
            )
            .child(
                div()
                    .id("import-inferred-scroll")
                    .max_h(px(165.))
                    .overflow_y_scroll()
                    .children(rows),
            )
            .when(self.show_ddl, |d| {
                d.child(
                    div()
                        .id("import-ddl-preview")
                        .max_h(px(110.))
                        .overflow_y_scroll()
                        .p_2()
                        .border_t_1()
                        .border_color(rgb(p.border))
                        .bg(rgb(p.panel))
                        .font_family(mono_font(cx))
                        .text_size(px(mono_font_size(cx)))
                        .child(self.model.ddl_preview()),
                )
            })
    }

    fn render_document_raw_section(&self, p: &Palette) -> Div {
        div()
            .flex()
            .items_start()
            .gap_2()
            .px_3()
            .py_2p5()
            .corner_md()
            .border_1()
            .border_color(rgb(p.border))
            .bg(rgb(p.panel))
            .type_role(TypeRole::Secondary)
            .text_color(rgb(p.muted))
            .child(format!(
                "Raw document import ({} sampled documents): each JSON object is inserted directly without schema mapping or DDL. Extended JSON types ($oid, $date, $numberInt, $numberDecimal) are preserved.",
                self.model.sample.rows.len()
            ))
    }

    fn render_document_fields_section(&self, p: &Palette, cx: &mut Context<Self>) -> Div {
        let rows = self
            .model
            .inferred_cols
            .iter()
            .enumerate()
            .map(|(idx, col)| {
                let name_in = &self.col_name_inputs[idx];
                let weak = cx.entity().downgrade();
                let open = self.active_popover == Some(ActivePopover::DocumentFieldType(idx));
                let cur_type = col.data_type.clone();
                let trigger = MantaButton::new(("imp-doc-type-btn", idx))
                    .label(cur_type.clone())
                    .outline()
                    .icon(IconName::ChevronDown);

                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_2p5()
                    .py_1()
                    .border_b_1()
                    .border_color(rgb(p.grid_line))
                    .type_role(TypeRole::Body)
                    .child(
                        div()
                            .w(px(150.))
                            .truncate()
                            .font_family(mono_font(cx))
                            .text_color(rgb(p.muted))
                            .child(col.source_name.clone()),
                    )
                    .child(
                        div()
                            .w(px(180.))
                            .child(Input::new(name_in).manta_input(InputSize::Regular)),
                    )
                    .child(
                        Popover::new(("imp-doc-type-pop", idx))
                            .anchor(Anchor::TopLeft)
                            .open(open)
                            .on_open_change(move |is_open, _, cx| {
                                let _ = weak.update(cx, |this, cx| {
                                    this.active_popover = (*is_open)
                                        .then_some(ActivePopover::DocumentFieldType(idx));
                                    cx.notify();
                                });
                            })
                            .trigger(trigger)
                            .map(|pop| popover_frame(pop, cx))
                            .child(
                                div()
                                    .id(("imp-doc-type-list", idx))
                                    .w(px(130.))
                                    .flex()
                                    .flex_col()
                                    .children(DOCUMENT_FIELD_TYPES.into_iter().enumerate().map(
                                        |(ti, ty)| {
                                            let selected = cur_type.eq_ignore_ascii_case(ty);
                                            div()
                                                .id(("imp-doc-type-opt", idx * 16 + ti))
                                                .px_2()
                                                .py_1()
                                                .corner_sm()
                                                .font_family(mono_font(cx))
                                                .type_role(TypeRole::Body)
                                                .cursor_pointer()
                                                .when(selected, |d| d.bg(rgb(p.selected)))
                                                .hover(|d| d.bg(rgb(p.hover)))
                                                .on_click(cx.listener(
                                                    move |this, _: &ClickEvent, _, cx| {
                                                        if let Some(c) =
                                                            this.model.inferred_cols.get_mut(idx)
                                                        {
                                                            c.data_type = ty.to_string();
                                                        }
                                                        this.active_popover = None;
                                                        cx.notify();
                                                    },
                                                ))
                                                .child(ty)
                                        },
                                    )),
                            ),
                    )
            });

        div()
            .corner_md()
            .border_1()
            .border_color(rgb(p.border))
            .bg(rgb(p.bg))
            .overflow_hidden()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .px_2p5()
                    .py_1()
                    .bg(rgb(p.thead))
                    .border_b_1()
                    .border_color(rgb(p.border))
                    .type_role(TypeRole::Secondary)
                    .text_color(rgb(p.muted))
                    .child(format!(
                        "Document fields ({} sampled rows · each row inserted as a document)",
                        self.model.sample.rows.len()
                    )),
            )
            .child(
                div()
                    .id("import-doc-fields-scroll")
                    .max_h(px(175.))
                    .overflow_y_scroll()
                    .children(rows),
            )
    }

    fn render_data_preview(&self, p: &Palette, cx: &Context<Self>) -> Div {
        let cols: Vec<(usize, String)> = if self.model.is_document_raw_mode() {
            self.model
                .sample
                .columns
                .iter()
                .enumerate()
                .map(|(i, c)| (i, c.clone()))
                .collect()
        } else if self.model.is_document_tabular_mode() {
            self.model
                .inferred_cols
                .iter()
                .enumerate()
                .map(|(i, c)| (i, c.name.clone()))
                .collect()
        } else {
            match self.model.target_mode {
                TargetMode::Existing => self
                    .model
                    .mappings
                    .iter()
                    .filter_map(|m| m.target_column.as_ref().map(|t| (m.source_index, t.clone())))
                    .collect(),
                TargetMode::New => self
                    .model
                    .inferred_cols
                    .iter()
                    .enumerate()
                    .map(|(i, c)| (i, c.name.clone()))
                    .collect(),
            }
        };
        let null_empty = self.model.csv_opts.null_empty;

        div()
            .corner_md()
            .border_1()
            .border_color(rgb(p.border))
            .bg(rgb(p.bg))
            .overflow_hidden()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .px_2p5()
                    .py_1()
                    .bg(rgb(p.thead))
                    .border_b_1()
                    .border_color(rgb(p.border))
                    .type_role(TypeRole::Secondary)
                    .text_color(rgb(p.muted))
                    .child("Data preview (first rows)")
                    .child(if !self.model.sample.malformed_in_sample.is_empty() {
                        format!(
                            "{} malformed row(s) in sample",
                            self.model.sample.malformed_in_sample.len()
                        )
                    } else {
                        "Streaming in batches of 500".into()
                    }),
            )
            .child(
                div()
                    .id("import-preview-scroll")
                    .max_h(px(115.))
                    .overflow_x_scroll()
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .when(cols.is_empty(), |d| {
                        d.child(
                            div()
                                .p_2p5()
                                .type_role(TypeRole::Secondary)
                                .text_color(rgb(p.muted))
                                .child("No columns mapped yet."),
                        )
                    })
                    .when(!cols.is_empty(), |d| {
                        d.child(
                            div()
                                .flex()
                                .bg(rgb(p.thead))
                                .border_b_1()
                                .border_color(rgb(p.border))
                                .children(cols.iter().map(|(_, name)| {
                                    div()
                                        .w(px(120.))
                                        .flex_none()
                                        .px_2()
                                        .py_1()
                                        .truncate()
                                        .border_r_1()
                                        .border_color(rgb(p.grid_line))
                                        .type_role(TypeRole::ColHeader)
                                        .child(name.clone())
                                })),
                        )
                        .children(
                            self.model
                                .sample
                                .rows
                                .iter()
                                .take(PREVIEW_ROWS)
                                .enumerate()
                                .map(|(ri, row)| {
                                    div()
                                        .flex()
                                        .when(ri % 2 == 1, |r| r.bg(rgb(p.zebra)))
                                        .children(cols.iter().map(|(src_i, _)| {
                                            let cell = row.get(*src_i);
                                            let is_null = cell
                                                .is_none_or(|c| c.is_empty_or_null(null_empty));
                                            let text = cell
                                                .map(|c| c.display_preview(null_empty))
                                                .unwrap_or_else(|| "NULL".into());
                                            div()
                                                .w(px(120.))
                                                .flex_none()
                                                .px_2()
                                                .py(px(3.))
                                                .truncate()
                                                .border_r_1()
                                                .border_color(rgb(p.grid_line))
                                                .font_family(mono_font(cx))
                                                .text_size(px(mono_font_size(cx)))
                                                .when(is_null, |c| {
                                                    c.text_color(rgb(p.muted)).italic()
                                                })
                                                .child(text)
                                        }))
                                }),
                        )
                    }),
            )
    }

    fn render_safety_row(&self, p: &Palette, cx: &mut Context<Self>) -> Div {
        let tx = self.model.single_transaction;
        let err_pol = self.model.on_error;

        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2p5()
            .child(row_label(p, "Safety"))
            .child(
                checkbox_sized(Checkbox::new("import-single-tx"))
                    .label("Run in a single transaction")
                    .checked(tx)
                    .on_click(cx.listener(|this, checked: &bool, _, cx| {
                        this.model.set_single_transaction(*checked);
                        cx.notify();
                    })),
            )
            .child(
                div()
                    .type_role(TypeRole::Body)
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(p.muted))
                    .child("On error:"),
            )
            .child(
                div()
                    .flex()
                    .flex_none()
                    .corner_md()
                    .border_1()
                    .border_color(rgb(p.border))
                    .overflow_hidden()
                    .child(
                        MantaButton::new("import-err-rollback")
                            .label("Roll back all")
                            .ghost()
                            .selected(err_pol == RowErrorPolicy::Rollback)
                            .disabled(!tx)
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.model.on_error = RowErrorPolicy::Rollback;
                                cx.notify();
                            })),
                    )
                    .child(
                        MantaButton::new("import-err-stop")
                            .label("Stop & keep")
                            .ghost()
                            .selected(err_pol == RowErrorPolicy::StopKeep)
                            .disabled(tx)
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.model.on_error = RowErrorPolicy::StopKeep;
                                cx.notify();
                            })),
                    )
                    .child(
                        MantaButton::new("import-err-skip")
                            .label("Skip failed rows")
                            .ghost()
                            .selected(err_pol == RowErrorPolicy::Skip)
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.model.on_error = RowErrorPolicy::Skip;
                                cx.notify();
                            })),
                    ),
            )
    }

    fn render_prod_guard(&self, p: &Palette) -> Option<Div> {
        if self.model.env_tag != EnvTag::Prod {
            return None;
        }
        let expected = self.model.prod_confirm_target();
        let target_noun = if self.model.is_document_engine() {
            "collection"
        } else {
            "table"
        };
        Some(
            div()
                .flex()
                .flex_col()
                .gap_1p5()
                .px_2p5()
                .py_2()
                .corner_md()
                .border_1()
                .border_color(with_alpha(p.danger, 0.45))
                .bg(with_alpha(p.danger, 0.11))
                .type_role(TypeRole::Secondary)
                .child(format!(
                    "Production connection: type \"{expected}\" below to confirm importing into this {target_noun}."
                ))
                .child(
                    div()
                        .w(px(240.))
                        .child(Input::new(&self.prod_input).manta_input(InputSize::Regular)),
                ),
        )
    }
}

impl Render for ImportDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette(cx);
        let (size, policy, allow_esc) = modal_spec(ModalKind::ImportData, false, false);
        let is_doc = self.model.is_document_engine();
        let title = match self.model.target_mode {
            TargetMode::Existing => format!("Import data into {}", self.model.target_display_name()),
            TargetMode::New => {
                if is_doc {
                    "Import data into new collection".to_string()
                } else {
                    "Import data into new table".to_string()
                }
            }
        };
        let validation = self.resample_error.clone().or_else(|| self.model.validation_error());
        let can_submit = self.resample_error.is_none() && self.model.can_submit();
        let is_prod = self.model.env_tag == EnvTag::Prod;

        let submit_btn = if is_prod {
            danger_button("import-confirm", "Import", None)
                .size(ButtonSize::Dialog)
                .disabled(!can_submit)
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.confirm(cx)))
        } else {
            primary_button("import-confirm", "Import", None)
                .size(ButtonSize::Dialog)
                .disabled(!can_submit)
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.confirm(cx)))
        };

        let header_extra = div()
            .flex_1()
            .min_w_0()
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .type_role(TypeRole::Secondary)
                    .text_color(rgb(p.muted))
                    .truncate()
                    .child(self.subtitle.clone()),
            )
            .when(is_prod, |d| {
                d.child(
                    div()
                        .flex_none()
                        .px_2()
                        .py(px(1.))
                        .rounded_full()
                        .border_1()
                        .border_color(with_alpha(p.danger, 0.55))
                        .bg(with_alpha(p.danger, 0.12))
                        .type_role(TypeRole::Micro)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(p.danger))
                        .child("PROD"),
                )
            })
            .into_any_element();

        let body = div()
            .id("import-data-body")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap_3()
            .px_4()
            .py_3()
            .type_role(TypeRole::Body)
            .child(self.render_file_row(&p, cx))
            .child(self.render_target_row(&p, cx))
            .children(self.render_csv_options(&p, cx))
            .child(if self.model.is_document_raw_mode() {
                self.render_document_raw_section(&p)
            } else if self.model.is_document_tabular_mode() {
                self.render_document_fields_section(&p, cx)
            } else {
                match self.model.target_mode {
                    TargetMode::Existing => self.render_mapping_section(&p, cx),
                    TargetMode::New => self.render_new_table_section(&p, cx),
                }
            })
            .child(self.render_data_preview(&p, cx))
            .child(self.render_safety_row(&p, cx))
            .children(self.render_prod_guard(&p));

        let footer_left = div()
            .flex()
            .items_center()
            .gap_2()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .type_role(TypeRole::Secondary)
                    .text_color(rgb(if validation.is_some() {
                        p.warning
                    } else {
                        p.muted
                    }))
                    .child(validation.unwrap_or_else(|| "Ready to import".to_string())),
            )
            .child(kbd("Esc", cx))
            .into_any_element();

        let footer_right = div()
            .flex()
            .items_center()
            .gap_2()
            .child(
                ghost_button("import-cancel-btn", "Cancel", None)
                    .size(ButtonSize::Dialog)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.cancel(cx))),
            )
            .child(submit_btn);

        let weak = cx.entity().downgrade();
        modal_shell(
            "import-data-dialog",
            size,
            window.viewport_size(),
            policy,
            allow_esc,
            move |_, cx| {
                if allow_esc {
                    weak.update(cx, |this, cx| this.cancel(cx)).ok();
                }
            },
            title,
            Some(header_extra),
            body,
            Some(footer_left),
            footer_right,
            cx,
        )
        .track_focus(&self.focus)
        .focus_trap("import-data-dialog", &self.focus)
        .capture_key_down(cx.listener(|this, ev: &KeyDownEvent, _, cx| {
            if ev.keystroke.key == "escape" && this.active_popover.is_some() {
                this.active_popover = None;
                cx.stop_propagation();
                cx.notify();
            }
        }))
    }
}

fn row_label(p: &Palette, text: &'static str) -> Div {
    div()
        .w(ui_rem(LABEL_W))
        .flex_none()
        .type_role(TypeRole::Body)
        .font_weight(FontWeight::MEDIUM)
        .text_color(rgb(p.text))
        .child(text)
}
