//! The Export dialog: Format, Rows, the format's Options, a live Preview of the first rows,
//! and Cancel / Export…. Choices live in the GPUI-free [`ExportDialogModel`]; format and
//! options are saved to `ui.json` on every change. The owning tab shows it over its body and
//! acts on [`ExportDialogEvent`].
//!
//! Keyboard: focus starts on the Format control, Tab follows the visual order and stays in
//! the dialog, Enter exports (except in the table-name field, and on Cancel it cancels), Esc
//! cancels.

use manta_app::i18n::tr;
use manta_app::trf;
use manta_app::ui::chrome::CornerExt as _;
use manta_app::ui::components::{InputSize, MantaInputExt as _, tooltip_sized};
use std::rc::Rc;

use gpui_kit::assets::IconName;
use gpui_kit::base::{Checkbox, CheckboxState, FocusTrapElement as _, Radio};
use manta_app::ui::button::{ButtonSize, MantaButton};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Icon, ThemeStyled as _};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
use manta_app::export::dialog::{ExportDialogModel, ExportOrigin, RowsChoice, thousands};
use manta_app::export::writer::preview;
use manta_app::export::{Delimiter, ExportFormat, ExportSettings};
use manta_app::ui::chrome::{ModalKind, TypeStyleExt as _, modal_shell, modal_spec, ui_rem};
use manta_app::ui::components::{composite, ghost_button, kbd, primary_button};
use manta_app::ui::theme_runtime::{mono_font, mono_font_size, palette, save_ui_prefs};
use manta_app::ui::tokens::{Palette, TypeRole};
use manta_core::driver::{ColumnInfo, ObjectSchema, Value};

const LABEL_WIDTH: f32 = 96.;
/// Rows shown in the preview (the writer's `preview` takes at most this many).
const PREVIEW_ROWS: usize = 3;

pub enum ExportDialogEvent {
    Confirmed(ExportDialogModel),
    Cancelled,
}

impl EventEmitter<ExportDialogEvent> for ExportDialog {}

pub struct ExportDialog {
    model: ExportDialogModel,
    /// `<qualified object> · <connection> (<engine>)`.
    subtitle: String,
    columns: Vec<ColumnInfo>,
    /// The first loaded rows, for the preview.
    sample: Vec<Vec<Value>>,
    /// The source table's structure, which CREATE TABLE is built from; `None` disables
    /// that option.
    structure: Option<ObjectSchema>,
    /// The dialog panel; it traps Tab.
    focus: FocusHandle,
    /// One per format button; the selected one takes focus when the dialog opens.
    format_focus: [FocusHandle; FORMATS.len()],
    /// The Cancel button, where Enter cancels instead of exporting.
    cancel_focus: FocusHandle,
    table_input: Entity<InputState>,
    _subscriptions: Vec<Subscription>,
}

const FORMATS: [(ExportFormat, &str); 8] = [
    (ExportFormat::Csv, "CSV"),
    (ExportFormat::Json, "JSON"),
    (ExportFormat::SqlInsert, "SQL"),
    (ExportFormat::Xlsx, "XLSX"),
    (ExportFormat::Markdown, "Markdown"),
    (ExportFormat::Html, "HTML"),
    (ExportFormat::Xml, "XML"),
    (ExportFormat::Parquet, "Parquet"),
];

impl ExportDialog {
    pub fn new(
        model: ExportDialogModel,
        subtitle: String,
        columns: Vec<ColumnInfo>,
        rows: &[Vec<Value>],
        structure: Option<ObjectSchema>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let table_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("schema.table")
                .default_value(model.sql_table.clone())
        });
        let subscriptions = vec![cx.subscribe(
            &table_input,
            |this: &mut Self, input, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    this.model.sql_table = input.read(cx).value().to_string();
                    cx.notify();
                }
            },
        )];
        Self {
            model,
            subtitle,
            columns,
            sample: rows.iter().take(PREVIEW_ROWS).cloned().collect(),
            structure,
            focus: cx.focus_handle(),
            format_focus: std::array::from_fn(|_| cx.focus_handle()),
            cancel_focus: cx.focus_handle(),
            table_input,
            _subscriptions: subscriptions,
        }
    }

    /// Where focus starts: the selected format.
    pub fn first_focus(&self) -> FocusHandle {
        let i = FORMATS
            .iter()
            .position(|(f, _)| *f == self.model.settings.format)
            .unwrap_or(0);
        self.format_focus[i].clone()
    }

    fn set_settings(&mut self, change: impl FnOnce(&mut ExportSettings), cx: &mut Context<Self>) {
        change(&mut self.model.settings);
        let settings = self.model.settings;
        save_ui_prefs(cx, |p| p.export = settings);
        cx.notify();
    }

    fn confirm(&mut self, cx: &mut Context<Self>) {
        if self.model.can_export().is_ok() {
            cx.emit(ExportDialogEvent::Confirmed(self.model.clone()));
        }
    }

    fn cancel(&mut self, cx: &mut Context<Self>) {
        cx.emit(ExportDialogEvent::Cancelled);
    }

    /// Rows the export will write, when known (for `… N more rows`).
    fn rows_to_write(&self) -> Option<u64> {
        match (&self.model.origin, self.model.rows) {
            (ExportOrigin::Table { page_rows, .. }, RowsChoice::Loaded) => Some(*page_rows as u64),
            (ExportOrigin::Table { total, .. }, RowsChoice::All) => *total,
            (ExportOrigin::Query { shown_rows, .. }, RowsChoice::Loaded) => {
                Some(*shown_rows as u64)
            }
            (
                ExportOrigin::Query {
                    shown_rows,
                    truncated,
                    ..
                },
                RowsChoice::All,
            ) => (!truncated).then_some(*shown_rows as u64),
            (ExportOrigin::Keys { .. }, _) => None,
        }
    }

    /// Wrapped row of individually bordered chips so formats never split a single outer border.
    fn format_chips(&self, cx: &mut Context<Self>) -> Div {
        let p = palette(cx);
        let current = self.model.settings.format;
        let allow_sql = self.model.is_sql_engine();
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_1p5()
            .children(
                FORMATS
                    .iter()
                    .enumerate()
                    .filter(|(_, (value, _))| allow_sql || *value != ExportFormat::SqlInsert)
                    .map(|(i, &(value, label))| {
                        let handle = self.format_focus[i].clone();
                        let selected = value == current;
                        MantaButton::new(("export-format", i))
                            .label(label)
                            .outline()
                            .selected(selected)
                            .border_color(rgb(if selected { p.accent } else { p.border }))
                            .track_focus(&handle)
                            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                this.set_settings(|s| s.format = value, cx);
                                handle.focus(window, cx);
                            }))
                    }),
            )
    }

    /// A joined row of choices; the selected one is highlighted.
    fn segmented<T: Copy + PartialEq + 'static>(
        &self,
        id: &'static str,
        choices: &[(T, &'static str)],
        current: T,
        set: fn(&mut ExportSettings, T),
        focus: Option<&[FocusHandle]>,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = palette(cx);
        div()
            .flex()
            .flex_wrap()
            .flex_none()
            .corner_md()
            .border_1()
            .border_color(rgb(p.border))
            .overflow_hidden()
            .children(choices.iter().enumerate().map(|(i, &(value, label))| {
                let handle = focus.and_then(|f| f.get(i)).cloned();
                MantaButton::new((id, i))
                    .label(label)
                    .ghost()
                    .selected(value == current)
                    .when_some(handle.clone(), |b, handle| b.track_focus(&handle))
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        this.set_settings(|s| set(s, value), cx);
                        // A format click takes focus, so it never stays on an option the
                        // new format hides (where Enter and Esc would reach nothing).
                        if let Some(handle) = &handle {
                            handle.focus(window, cx);
                        }
                    }))
            }))
    }

    fn check(
        &self,
        id: &'static str,
        label: &'static str,
        checked: bool,
        set: fn(&mut ExportSettings, bool),
        cx: &mut Context<Self>,
    ) -> Choice {
        Choice::new(id, false, checked, label).on_change(cx.listener(
            move |this, checked: &bool, _, cx| {
                let checked = *checked;
                this.set_settings(|s| set(s, checked), cx)
            },
        ))
    }

    fn render_rows(&self, p: &Palette, cx: &mut Context<Self>) -> Option<Div> {
        let choices = self.model.rows_section()?;
        Some(
            div()
                .flex()
                .flex_col()
                .gap_1p5()
                .children(
                    choices
                        .into_iter()
                        .enumerate()
                        .map(|(i, (choice, label, hint))| {
                            div()
                                .flex()
                                .flex_col()
                                .child(
                                    Choice::new(
                                        ("export-rows", i),
                                        true,
                                        self.model.rows == choice,
                                        label,
                                    )
                                    .on_change(cx.listener(
                                        move |this, _: &bool, _, cx| {
                                            this.model.rows = choice;
                                            cx.notify();
                                        },
                                    )),
                                )
                                .when_some(hint, |d, hint| {
                                    d.child(
                                        div()
                                            .pl(px(24.))
                                            .type_role(TypeRole::Secondary)
                                            .text_color(rgb(p.muted))
                                            .child(hint),
                                    )
                                })
                        }),
                ),
        )
    }

    fn render_options(&self, p: &Palette, cx: &mut Context<Self>) -> Div {
        let s = self.model.settings;
        let options = div().flex().flex_col().gap_2();
        match s.format {
            ExportFormat::Csv => options
                .child(self.check(
                    "export-csv-header",
                    tr("Header row"),
                    s.csv.header,
                    |s, v| s.csv.header = v,
                    cx,
                ))
                .child(option_row(
                    tr("Delimiter"),
                    self.segmented(
                        "export-csv-delimiter",
                        &[
                            (Delimiter::Comma, tr("Comma")),
                            (Delimiter::Semicolon, tr("Semicolon")),
                            (Delimiter::Tab, tr("Tab")),
                        ],
                        s.csv.delimiter,
                        |s, v| s.csv.delimiter = v,
                        None,
                        cx,
                    ),
                    p,
                ))
                .child(option_row(
                    tr("NULL as"),
                    self.segmented(
                        "export-csv-null",
                        &[(false, tr("Empty")), (true, "NULL")],
                        s.csv.null_as_text,
                        |s, v| s.csv.null_as_text = v,
                        None,
                        cx,
                    ),
                    p,
                ))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1p5()
                        .child(self.check(
                            "export-csv-bom",
                            "UTF-8 BOM",
                            s.csv.bom,
                            |s, v| s.csv.bom = v,
                            cx,
                        ))
                        .child(
                            div()
                                .type_role(TypeRole::Secondary)
                                .text_color(rgb(p.muted))
                                .child(tr("(Excel on Windows)")),
                        ),
                )
                .when_some(self.model.csv_document_notice(), |d, notice| {
                    d.child(
                        div()
                            .px_2p5()
                            .py_1p5()
                            .corner_md()
                            .border_1()
                            .border_color(rgb(p.border))
                            .bg(rgb(p.panel))
                            .type_role(TypeRole::Secondary)
                            .text_color(rgb(p.muted))
                            .child(notice),
                    )
                }),
            ExportFormat::Json => options
                .child(option_row(
                    tr("Shape"),
                    self.segmented(
                        "export-json-shape",
                        &[(false, tr("Array of objects")), (true, "JSON Lines")],
                        s.json.lines,
                        |s, v| s.json.lines = v,
                        None,
                        cx,
                    ),
                    p,
                ))
                .child(self.check(
                    "export-json-pretty",
                    tr("Pretty print"),
                    s.json.pretty,
                    |s, v| s.json.pretty = v,
                    cx,
                ))
                .when(self.model.is_document_engine(), |d| {
                    d.child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .child(self.check(
                                "export-json-canonical",
                                tr("Canonical Extended JSON"),
                                s.json.canonical_extjson,
                                |s, v| s.json.canonical_extjson = v,
                                cx,
                            ))
                            .child(
                                div()
                                    .type_role(TypeRole::Secondary)
                                    .text_color(rgb(p.muted))
                                    .child(tr("(preserve $numberInt / $numberLong / $date)")),
                            ),
                    )
                }),
            ExportFormat::SqlInsert => options
                .child(option_row(
                    tr("Table name"),
                    div()
                        .w(px(220.))
                        .font_family(mono_font(cx))
                        .child(Input::new(&self.table_input).manta_input(InputSize::Regular)),
                    p,
                ))
                // Why Export… is off, where the keyboard user is.
                .when_some(self.model.can_export().err(), |d, reason| {
                    d.child(
                        div()
                            .type_role(TypeRole::Secondary)
                            .text_color(rgb(p.muted))
                            .child(reason),
                    )
                })
                .child(option_row(
                    tr("Rows per INSERT"),
                    self.segmented(
                        "export-sql-batch",
                        &[(1u16, "1"), (100, "100"), (1000, "1000")],
                        s.sql.rows_per_insert,
                        |s, v| s.sql.rows_per_insert = v,
                        None,
                        cx,
                    ),
                    p,
                ))
                .when(self.model.create_table_available(), |d| {
                    let known = self.structure.is_some();
                    d.child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .child(
                                self.check(
                                    "export-sql-create",
                                    tr("Start with CREATE TABLE"),
                                    s.sql.create_table && known,
                                    |s, v| s.sql.create_table = v,
                                    cx,
                                )
                                .disabled(!known),
                            )
                            .when(!known, |d| {
                                d.child(
                                    div()
                                        .type_role(TypeRole::Secondary)
                                        .text_color(rgb(p.muted))
                                        .child(tr("(table structure not loaded)")),
                                )
                            }),
                    )
                }),
            ExportFormat::Xlsx => options.child(
                div()
                    .type_role(TypeRole::Secondary)
                    .text_color(rgb(p.muted))
                    .child(tr("Single worksheet \"Data\" with header row and typed numbers/booleans.")),
            ),
            ExportFormat::Markdown => options.child(
                div()
                    .type_role(TypeRole::Secondary)
                    .text_color(rgb(p.muted))
                    .child(tr("GitHub-flavored Markdown table with escaped pipes and line breaks.")),
            ),
            ExportFormat::Html => options.child(
                div()
                    .type_role(TypeRole::Secondary)
                    .text_color(rgb(p.muted))
                    .child(tr("Standalone UTF-8 HTML document with clean table styling.")),
            ),
            ExportFormat::Xml => options.child(
                div()
                    .type_role(TypeRole::Secondary)
                    .text_color(rgb(p.muted))
                    .child(tr("UTF-8 XML document (<rows><row>…) with nil=\"true\" for NULLs.")),
            ),
            ExportFormat::Parquet => options.child(
                div()
                    .type_role(TypeRole::Secondary)
                    .text_color(rgb(p.muted))
                    .child(tr("Typed columnar Apache Parquet (.parquet) written via embedded DuckDB.")),
            ),
        }
    }

    fn render_preview(&self, p: &Palette, cx: &App) -> Stateful<Div> {
        let text = preview(
            self.model.writer(
                self.structure
                    .as_ref()
                    .map(|structure| self.model.create_table_ddl(structure)),
            ),
            &self.columns,
            &self.sample,
        );
        let more = match self.rows_to_write() {
            Some(n) => n
                .checked_sub(self.sample.len() as u64)
                .filter(|n| *n > 0)
                .map(|n| trf!("… {count} more rows", count = thousands(n))),
            None => Some(tr("… more rows").to_string()),
        };
        div()
            .id("export-preview")
            .max_h(px(120.))
            .overflow_scroll()
            .px_2p5()
            .py_2()
            .corner_md()
            .border_1()
            .border_color(rgb(p.border))
            .bg(rgb(p.bg))
            .font_family(mono_font(cx))
            .text_size(px(mono_font_size(cx)))
            .text_color(rgb(p.text))
            .children(
                text.lines()
                    // GPUI draws no tab stops; show a tab as an arrow and a space.
                    .map(|line| div().whitespace_nowrap().child(line.replace('\t', "→ "))),
            )
            .when_some(more, |d, more| {
                d.child(
                    div()
                        .whitespace_nowrap()
                        .text_color(rgb(p.muted))
                        .child(more),
                )
            })
    }
}

/// A muted caption and its control on one line.
fn option_row(label: &'static str, control: impl IntoElement, p: &Palette) -> Div {
    div()
        .flex()
        .flex_wrap()
        .items_center()
        .gap_2p5()
        .child(
            div()
                .type_role(TypeRole::Body)
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgb(p.muted))
                .child(label),
        )
        .child(control)
}

/// One section: the label column and its content.
fn section(label: &'static str, content: impl IntoElement, p: &Palette) -> Div {
    div()
        .flex()
        .items_start()
        .gap(px(14.))
        .child(
            div()
                .flex_none()
                .w(ui_rem(LABEL_WIDTH))
                .pt_1()
                .type_role(TypeRole::Body)
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgb(p.text))
                .child(label),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .items_start()
                .flex_1()
                .min_w_0()
                .child(content),
        )
}

impl Render for ExportDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette(cx);
        let (size, policy, allow_esc) = modal_spec(ModalKind::Export, false, false);
        let can_export = self.model.can_export();
        let title = SharedString::from(self.model.title());
        let subtitle = SharedString::from(self.subtitle.clone());
        let format = self.format_chips(cx);
        let staged = self.model.staged_hint().map(|hint| {
            div()
                .flex()
                .items_center()
                .gap_2()
                .px_2p5()
                .py_1p5()
                .corner_md()
                .border_1()
                .border_color(rgb(composite(p.warning, 0.4, p.popover)))
                .bg(rgb(composite(p.warning, 0.12, p.popover)))
                .child(
                    Icon::new(IconName::TriangleAlert)
                        .size_3p5()
                        .text_color(rgb(p.warning)),
                )
                .child(hint)
        });

        let header_extra = div()
            .id("export-dialog-subtitle")
            .flex_1()
            .min_w_0()
            .type_role(TypeRole::Secondary)
            .text_color(rgb(p.muted))
            .truncate()
            .child(subtitle.clone())
            .tooltip(move |window, cx| {
                tooltip_sized(Tooltip::new(subtitle.clone())).build(window, cx)
            })
            .into_any_element();

        let body = div()
            .id("export-dialog-body")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap_3()
            .px(px(18.))
            .py_3()
            .type_role(TypeRole::Body)
            .child(section(tr("File format"), format, &p))
            .when_some(self.render_rows(&p, cx), |d, rows| {
                d.child(section(tr("Rows"), rows, &p))
            })
            .when_some(self.model.keys_section(), |d, (pattern, notes)| {
                let notes = notes.map(|note| div().text_color(rgb(p.muted)).child(note));
                let keys = div()
                    .flex()
                    .flex_col()
                    .gap_1p5()
                    .pt_1()
                    .child(div().font_family(mono_font(cx)).child(pattern))
                    .children(notes);
                d.child(section(tr("Pattern"), keys, &p))
            })
            .child(section(tr("Options"), self.render_options(&p, cx), &p))
            .children(staged)
            // No row of the keys is loaded.
            .when(self.model.keys_section().is_none(), |d| {
                d.child(self.render_preview(&p, cx))
            });

        let footer_left = div()
            .flex()
            .items_center()
            .gap_1()
            .type_role(TypeRole::Secondary)
            .text_color(rgb(p.muted))
            .child(kbd("Enter", cx))
            .child(format!("{} ·", tr("Export")))
            .child(kbd("Esc", cx))
            .child(tr("Cancel"))
            .into_any_element();

        let footer_right = div()
            .flex()
            .items_center()
            .gap_2()
            .child(
                ghost_button("export-dialog-cancel", tr("Cancel"), None)
                    .size(ButtonSize::Dialog)
                    .track_focus(&self.cancel_focus)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.cancel(cx))),
            )
            .child(
                primary_button("export-dialog-confirm", tr("Export…"), None)
                    .size(ButtonSize::Dialog)
                    .disabled(can_export.is_err())
                    .when_some(can_export.err(), |b, reason| b.tooltip(reason))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.confirm(cx))),
            );

        let weak = cx.entity().downgrade();
        modal_shell(
            "export-dialog",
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
        // Enter exports from any control but the table-name field (which keeps it) and
        // Cancel (where it cancels), before a focused button or checkbox would take it.
        .capture_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
            let ks = &event.keystroke;
            let in_table_input = this.table_input.focus_handle(cx).is_focused(window);
            if ks.key == "enter" && !ks.modifiers.modified() && !in_table_input {
                cx.stop_propagation();
                if this.cancel_focus.is_focused(window) {
                    this.cancel(cx);
                } else {
                    this.confirm(cx);
                }
            }
        }))
        .focus_trap("export-dialog-trap", &self.focus)
    }
}

type ChangeHandler = Rc<dyn Fn(&bool, &mut Window, &mut App)>;

/// A check box or radio choice as the mockup draws it: a 14 px mark with a muted edge, the
/// accent when on. (The kit's Checkbox and Radio edge theirs in the theme's `input` colour,
/// `border`, about 1.2:1 on the popover.) Keyboard, focus and accessibility come from the
/// kit's unstyled primitives.
#[derive(IntoElement)]
struct Choice {
    id: ElementId,
    radio: bool,
    on: bool,
    disabled: bool,
    label: SharedString,
    on_change: Option<ChangeHandler>,
}

impl Choice {
    fn new(
        id: impl Into<ElementId>,
        radio: bool,
        on: bool,
        label: impl Into<SharedString>,
    ) -> Self {
        Self {
            id: id.into(),
            radio,
            on,
            disabled: false,
            label: label.into(),
            on_change: None,
        }
    }

    fn on_change(mut self, handler: impl Fn(&bool, &mut Window, &mut App) + 'static) -> Self {
        self.on_change = Some(Rc::new(handler));
        self
    }

    fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// The mark, the label and the focus ring, on either primitive.
    fn dress<E: Styled + ParentElement + InteractiveElement + FluentBuilder>(
        &self,
        element: E,
        focused: bool,
        window: &Window,
        cx: &App,
    ) -> E {
        let p = palette(cx);
        let mark = div()
            .flex_none()
            .size(px(14.))
            .flex()
            .items_center()
            .justify_center()
            .border(px(1.5));
        let mark = match (self.radio, self.on) {
            (true, on) => mark
                .rounded_full()
                .border_color(rgb(if on { p.accent } else { p.muted }))
                .when(on, |m| {
                    m.child(div().size(px(7.)).rounded_full().bg(rgb(p.accent)))
                }),
            (false, true) => mark
                .corner_sm()
                .border_color(rgb(p.accent_fill))
                .bg(rgb(p.accent_fill))
                .child(
                    Icon::new(IconName::Check)
                        .size(px(10.))
                        .text_color(rgb(p.on_accent)),
                ),
            (false, false) => mark.corner_sm().border_color(rgb(p.muted)),
        };
        element
            .flex()
            .items_center()
            .gap_2()
            .corner_sm()
            .when(focused, |e| e.focus_ring_style(window, cx))
            .when(self.disabled, |e| e.opacity(0.5))
            .child(mark)
            .child(self.label.clone())
            // A press does not move focus, as with the kit's own controls.
            .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
    }
}

impl RenderOnce for Choice {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let focus = window
            .use_keyed_state(self.id.clone(), cx, |_, cx| cx.focus_handle())
            .read(cx)
            .clone();
        let focused = focus.is_focused(window);
        let on_change = self.on_change.clone();
        if self.radio {
            let radio = Radio::new(self.id.clone())
                .checked(self.on)
                .disabled(self.disabled)
                .track_focus(&focus)
                .accessibility_label(self.label.clone())
                .when_some(on_change, |r, f| {
                    r.on_change(move |_, _, window, cx| f(&true, window, cx))
                });
            self.dress(radio, focused, window, cx).into_any_element()
        } else {
            let check = Checkbox::new(self.id.clone())
                .checked(self.on)
                .disabled(self.disabled)
                .track_focus(&focus)
                .accessibility_label(self.label.clone())
                .when_some(on_change, |c, f| {
                    c.on_change(move |state, _, window, cx| {
                        f(&(state == CheckboxState::Checked), window, cx)
                    })
                });
            self.dress(check, focused, window, cx).into_any_element()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::FORMATS;
    use manta_app::export::options::ExportFormat;

    #[::core::prelude::v1::test]
    fn parquet_format_index_is_within_format_focus_bounds() {
        let idx = FORMATS
            .iter()
            .position(|(f, _)| *f == ExportFormat::Parquet)
            .expect("Parquet present in FORMATS");
        assert_eq!(idx, 7);
        assert!(idx < FORMATS.len());
    }
}
