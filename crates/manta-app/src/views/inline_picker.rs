//! Anchored inline quick-pickers for grid cells (`Bool`, `Enum`, `Set`, `Date`, `Time`,
//! `Timestamp`). Emits [`InlinePickerEvent::Commit`] or [`InlinePickerEvent::Cancel`] for its
//! host (`TableView`).

use manta_app::i18n::{mark, tr};
use manta_app::trf;
use manta_app::ui::chrome::CornerExt as _;
use manta_app::ui::components::{InputSize, MantaInputExt as _, checkbox_sized, tooltip_sized};
use std::collections::HashSet;

use chrono::{Datelike as _, Duration, FixedOffset, Local, NaiveDate, NaiveTime, Utc};
use gpui_kit::assets::IconName;
use gpui_kit::base::actions::Cancel as PopoverCancel;
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Escape, Input, InputEvent, InputState};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::Icon;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use manta_app::rich_value::{
    ParsedTemporal, RichKind, TzMode, column_has_timezone, format_temporal, parse_temporal,
    temporal_now,
};
use manta_app::ui::chrome::{TypeStyleExt as _, ui_rem};
use manta_app::ui::button::ButtonSize;
use manta_app::ui::components::{ghost_button, icon_button, primary_button};
use manta_app::ui::shortcuts::CloseOverlay;
use manta_app::ui::theme_runtime::{mono_font, mono_font_size, palette, with_alpha};
use manta_app::ui::tokens::{Palette, TypeRole};
use manta_core::driver::{ColumnInfo, Value};

pub(crate) const ENUM_SEARCH_THRESHOLD: usize = 8;
const LIST_MAX_HEIGHT: f32 = 220.;
const BOOL_PICKER_WIDTH: f32 = 188.;
const OPTION_PICKER_WIDTH: f32 = 236.;
const DATE_PICKER_WIDTH: f32 = 268.;
const TIME_PICKER_WIDTH: f32 = 236.;
pub(crate) const WEEKDAYS: [&str; 7] = [
    mark("Mo"),
    mark("Tu"),
    mark("We"),
    mark("Th"),
    mark("Fr"),
    mark("Sa"),
    mark("Su"),
];
const MONTHS: [&str; 12] = [
    mark("January"),
    mark("February"),
    mark("March"),
    mark("April"),
    mark("May"),
    mark("June"),
    mark("July"),
    mark("August"),
    mark("September"),
    mark("October"),
    mark("November"),
    mark("December"),
];

/// Events emitted by [`InlinePicker`] for its host grid view.
#[derive(Debug, Clone, PartialEq)]
pub enum InlinePickerEvent {
    /// User chose or applied a new cell value to stage.
    Commit(Value),
    /// User dismissed the picker without staging a change.
    Cancel,
}

/// Returns `true` when `kind` has a dedicated inline quick-picker popover.
pub fn supports_inline_picker(kind: RichKind) -> bool {
    matches!(
        kind,
        RichKind::Bool
            | RichKind::Enum
            | RichKind::Set
            | RichKind::Date
            | RichKind::Time
            | RichKind::Timestamp
    )
}

/// Anchored inline quick-picker entity supporting `Bool`, `Enum`, `Set`, `Date`, `Time`,
/// and `Timestamp` cells.
pub struct InlinePicker {
    column: ColumnInfo,
    kind: RichKind,
    current: Value,
    nullable: bool,
    focus_handle: FocusHandle,
    search_input: Option<Entity<InputState>>,
    set_selected: HashSet<String>,
    selected_date: NaiveDate,
    view_year: i32,
    view_month: u32,
    time_input: Option<Entity<InputState>>,
    time_error: Option<String>,
    tz_mode: TzMode,
    has_tz: bool,
    had_explicit_offset: bool,
    preserved_offset: Option<FixedOffset>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<InlinePickerEvent> for InlinePicker {}

impl Focusable for InlinePicker {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        if let Some(search) = &self.search_input {
            search.focus_handle(cx)
        } else if self.kind == RichKind::Time
            && let Some(time_input) = &self.time_input
        {
            time_input.focus_handle(cx)
        } else {
            self.focus_handle.clone()
        }
    }
}

impl InlinePicker {
    /// Creates an inline quick-picker initialized from `current` and `column` metadata.
    pub fn new(
        column: ColumnInfo,
        kind: RichKind,
        current: Value,
        nullable: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus_handle = cx.focus_handle();
        let mut subscriptions = Vec::new();

        let search_input = (kind == RichKind::Enum
            && column.enum_values.len() > ENUM_SEARCH_THRESHOLD)
            .then(|| {
                let input = cx.new(|cx| InputState::new(window, cx).placeholder(tr("Filter values…")));
                subscriptions.push(cx.subscribe(
                    &input,
                    |this: &mut Self, _, event: &InputEvent, cx| match event {
                        InputEvent::Change => cx.notify(),
                        InputEvent::PressEnter { .. } => this.commit_filtered_enum(cx),
                        _ => {}
                    },
                ));
                input
            });

        let set_selected = if kind == RichKind::Set {
            parse_set_values(&current)
        } else {
            HashSet::new()
        };

        let tz_mode = TzMode::Utc;
        let has_tz = column_has_timezone(&column.data_type);
        let parsed_temporal = value_as_option_string(&current)
            .as_deref()
            .and_then(|text| parse_temporal(kind, text));

        let today = today_for_mode(tz_mode);
        let (selected_date, initial_time_text, preserved_offset) = match parsed_temporal {
            Some(pt) => (pt.date, format_time_input(pt.time), pt.offset),
            None => (today, "00:00:00".to_string(), None),
        };
        let had_explicit_offset = preserved_offset.is_some();

        let time_input = matches!(kind, RichKind::Time | RichKind::Timestamp).then(|| {
            let input = cx.new(|cx| InputState::new(window, cx).placeholder("HH:MM:SS"));
            input.update(cx, |s, cx| s.set_value(initial_time_text, window, cx));
            subscriptions.push(cx.subscribe(
                &input,
                |this: &mut Self, _, event: &InputEvent, cx| match event {
                    InputEvent::Change => {
                        this.time_error = None;
                        cx.notify();
                    }
                    InputEvent::PressEnter { .. } => this.apply_temporal(cx),
                    _ => {}
                },
            ));
            input
        });

        cx.on_next_frame(window, |this, window, cx| {
            let handle = this.focus_handle(cx);
            handle.focus(window, cx);
        });

        Self {
            column,
            kind,
            current,
            nullable,
            focus_handle,
            search_input,
            set_selected,
            selected_date,
            view_year: selected_date.year(),
            view_month: selected_date.month(),
            time_input,
            time_error: None,
            tz_mode,
            has_tz,
            had_explicit_offset,
            preserved_offset,
            _subscriptions: subscriptions,
        }
    }

    fn cancel(&mut self, cx: &mut Context<Self>) {
        cx.emit(InlinePickerEvent::Cancel);
    }

    fn commit(&mut self, value: Value, cx: &mut Context<Self>) {
        cx.emit(InlinePickerEvent::Commit(value));
    }

    fn commit_null(&mut self, cx: &mut Context<Self>) {
        self.commit(Value::Null, cx);
    }

    fn commit_filtered_enum(&mut self, cx: &mut Context<Self>) {
        let query = self
            .search_input
            .as_ref()
            .map(|inp| inp.read(cx).value().to_string())
            .unwrap_or_default();
        let filtered = filter_enum_values(&self.column.enum_values, &query);
        if let Some(chosen) = pick_enum_enter_candidate(&filtered, &query) {
            self.commit(Value::Text(chosen), cx);
        }
    }

    fn apply_set(&mut self, cx: &mut Context<Self>) {
        let joined = format_set_values(&self.column.enum_values, &self.set_selected);
        self.commit(Value::Text(joined), cx);
    }

    fn step_calendar_month(&mut self, delta: i32, cx: &mut Context<Self>) {
        let (year, month) = step_month(self.view_year, self.view_month, delta);
        self.view_year = year;
        self.view_month = month;
        cx.notify();
    }

    fn select_calendar_date(
        &mut self,
        date: NaiveDate,
        commit_if_date: bool,
        cx: &mut Context<Self>,
    ) {
        self.selected_date = date;
        self.view_year = date.year();
        self.view_month = date.month();
        if commit_if_date && self.kind == RichKind::Date {
            self.apply_temporal(cx);
        } else {
            cx.notify();
        }
    }

    fn set_tz_mode(&mut self, mode: TzMode, cx: &mut Context<Self>) {
        if self.tz_mode != mode {
            self.tz_mode = mode;
            cx.notify();
        }
    }

    fn set_today(&mut self, cx: &mut Context<Self>) {
        let today = today_for_mode(self.tz_mode);
        self.selected_date = today;
        self.view_year = today.year();
        self.view_month = today.month();
        cx.notify();
    }

    fn set_now(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (date, time_text, next_offset) = apply_temporal_now(
            self.kind,
            self.has_tz,
            self.had_explicit_offset,
            self.tz_mode,
        );
        self.selected_date = date;
        self.view_year = date.year();
        self.view_month = date.month();
        self.preserved_offset = next_offset;
        self.time_error = None;
        if let Some(time_input) = &self.time_input {
            time_input.update(cx, |s, cx| s.set_value(time_text, window, cx));
        }
        cx.notify();
    }

    fn apply_temporal(&mut self, cx: &mut Context<Self>) {
        let time_text = self
            .time_input
            .as_ref()
            .map(|inp| inp.read(cx).value().to_string())
            .unwrap_or_default();
        match commit_temporal_value(
            self.kind,
            self.selected_date,
            &time_text,
            self.preserved_offset,
            self.has_tz,
            self.tz_mode,
        ) {
            Ok(value) => {
                self.time_error = None;
                self.commit(value, cx);
            }
            Err(err) => {
                self.time_error = Some(err);
                cx.notify();
            }
        }
    }

    fn container(&self, width: f32, cx: &mut Context<Self>) -> Div {
        div()
            .track_focus(&self.focus_handle)
            .w(ui_rem(width))
            .flex()
            .flex_col()
            .gap_1p5()
            .on_action(cx.listener(|this, _: &Escape, _, cx| {
                this.cancel(cx);
            }))
            .on_action(cx.listener(|this, _: &CloseOverlay, _, cx| {
                this.cancel(cx);
            }))
            .on_action(cx.listener(|this, _: &PopoverCancel, _, cx| {
                this.cancel(cx);
                cx.propagate();
            }))
    }

    fn render_header(&self, p: &Palette) -> Div {
        div()
            .pb_1()
            .border_b_1()
            .border_color(rgb(p.border))
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .type_role(TypeRole::Body)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(p.text))
                    .child(self.column.name.clone()),
            )
            .child(
                div()
                    .flex_none()
                    .type_role(TypeRole::Micro)
                    .text_color(rgb(p.muted))
                    .child("Esc"),
            )
    }

    fn render_null_row(&self, id: &'static str, p: &Palette, cx: &mut Context<Self>) -> Div {
        let is_null = self.current == Value::Null;
        div().pt_1().border_t_1().border_color(rgb(p.border)).child(
            picker_row(id, is_null, p)
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    this.commit_null(cx);
                }))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1p5()
                        .child(
                            Icon::new(IconName::Ban)
                                .size_3()
                                .flex_none()
                                .text_color(rgb(p.muted)),
                        )
                        .child(
                            div()
                                .type_role(TypeRole::Body)
                                .italic()
                                .text_color(rgb(p.muted))
                                .child(tr("Set NULL")),
                        ),
                )
                .when(is_null, |d| {
                    d.child(
                        Icon::new(IconName::Check)
                            .size_3()
                            .flex_none()
                            .text_color(rgb(p.accent)),
                    )
                }),
        )
    }

    fn render_bool(&self, p: &Palette, mono: SharedString, cx: &mut Context<Self>) -> Div {
        let current_bool = parse_bool_value(&self.current);
        let true_row = self.render_bool_row(
            "inline-bool-true",
            "true",
            IconName::Check,
            p.success,
            true,
            current_bool == Some(true),
            p,
            mono.clone(),
            cx,
        );
        let false_row = self.render_bool_row(
            "inline-bool-false",
            "false",
            IconName::X,
            p.danger,
            false,
            current_bool == Some(false),
            p,
            mono,
            cx,
        );
        let null_row = self
            .nullable
            .then(|| self.render_null_row("inline-bool-null", p, cx));

        self.container(BOOL_PICKER_WIDTH, cx)
            .child(self.render_header(p))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_0p5()
                    .child(true_row)
                    .child(false_row),
            )
            .children(null_row)
    }

    #[allow(clippy::too_many_arguments)]
    fn render_bool_row(
        &self,
        id: &'static str,
        label: &'static str,
        icon: IconName,
        icon_color: u32,
        target: bool,
        active: bool,
        p: &Palette,
        mono: SharedString,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        picker_row(id, active, p)
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                let val = bool_commit_value(&this.column, &this.current, target);
                this.commit(val, cx);
            }))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .child(
                        Icon::new(icon)
                            .size_3p5()
                            .flex_none()
                            .text_color(rgb(icon_color)),
                    )
                    .child(
                        div()
                            .font_family(mono)
                            .text_size(px(mono_font_size(cx)))
                            .font_weight(if active {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::NORMAL
                            })
                            .text_color(rgb(p.text))
                            .child(label),
                    ),
            )
            .when(active, |d| {
                d.child(div().size(px(6.)).rounded_full().bg(rgb(p.accent)))
            })
    }

    fn render_enum(&self, p: &Palette, mono: SharedString, cx: &mut Context<Self>) -> Div {
        let query = self
            .search_input
            .as_ref()
            .map(|inp| inp.read(cx).value().to_string())
            .unwrap_or_default();
        let filtered = filter_enum_values(&self.column.enum_values, &query);
        let current_text = value_as_option_string(&self.current);

        let list = if self.column.enum_values.is_empty() {
            empty_list_note(p, tr("No enum values available"))
        } else if filtered.is_empty() {
            empty_list_note(p, tr("No matching values"))
        } else {
            div()
                .id("inline-enum-list")
                .max_h(px(LIST_MAX_HEIGHT))
                .overflow_y_scroll()
                .flex()
                .flex_col()
                .gap_0p5()
                .children(filtered.into_iter().enumerate().map(|(i, val)| {
                    let is_current = current_text.as_deref() == Some(val);
                    let chosen = val.to_string();
                    picker_row(("inline-enum-opt", i), is_current, p)
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.commit(Value::Text(chosen.clone()), cx);
                        }))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .font_family(mono.clone())
                                .text_size(px(mono_font_size(cx)))
                                .text_color(rgb(p.text))
                                .child(val.to_string()),
                        )
                        .when(is_current, |d| {
                            d.child(
                                Icon::new(IconName::Check)
                                    .size_3()
                                    .flex_none()
                                    .text_color(rgb(p.accent)),
                            )
                        })
                }))
                .into_any_element()
        };

        self.container(OPTION_PICKER_WIDTH, cx)
            .child(self.render_header(p))
            .when_some(self.search_input.as_ref(), |d, search| {
                d.child(
                    Input::new(search)
                        .manta_input(InputSize::Regular)
                        .cleanable(true)
                        .prefix(Icon::new(IconName::Search).size_3p5()),
                )
            })
            .child(list)
            .when(self.nullable, |d| {
                d.child(self.render_null_row("inline-enum-null", p, cx))
            })
    }

    fn render_set(&self, p: &Palette, mono: SharedString, cx: &mut Context<Self>) -> Div {
        let selected_count = self
            .column
            .enum_values
            .iter()
            .filter(|v| self.set_selected.contains(v.as_str()))
            .count();

        let list = if self.column.enum_values.is_empty() {
            empty_list_note(p, tr("No set members available"))
        } else {
            div()
                .id("inline-set-list")
                .max_h(px(LIST_MAX_HEIGHT))
                .overflow_y_scroll()
                .flex()
                .flex_col()
                .gap_0p5()
                .children(self.column.enum_values.iter().enumerate().map(|(i, val)| {
                    let is_checked = self.set_selected.contains(val.as_str());
                    let val_owned = val.clone();
                    div()
                        .px_1p5()
                        .py_1()
                        .corner_sm()
                        .hover(|s| s.bg(rgb(p.hover)))
                        .child(
                            checkbox_sized(Checkbox::new(("inline-set-cb", i)))
                                .w_full()
                                .font_family(mono.clone())
                                .checked(is_checked)
                                .label(val.clone())
                                .on_change(cx.listener(move |this, checked: &bool, _, cx| {
                                    if *checked {
                                        this.set_selected.insert(val_owned.clone());
                                    } else {
                                        this.set_selected.remove(&val_owned);
                                    }
                                    cx.notify();
                                })),
                        )
                }))
                .into_any_element()
        };

        self.container(OPTION_PICKER_WIDTH, cx)
            .child(self.render_header(p))
            .child(
                div()
                    .type_role(TypeRole::Secondary)
                    .text_color(rgb(p.muted))
                    .child(trf!("{n} selected", n = selected_count)),
            )
            .child(list)
            .child(
                div()
                    .pt_1p5()
                    .border_t_1()
                    .border_color(rgb(p.border))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_1p5()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .when(self.nullable, |d| {
                                d.child(
                                    ghost_button("inline-set-null", tr("Set NULL"), None)
                                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                            this.commit_null(cx);
                                        })),
                                )
                            }),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .child(
                                ghost_button("inline-set-cancel", tr("Cancel"), None)
                                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                        this.cancel(cx);
                                    })),
                            )
                            .child(
                                primary_button("inline-set-apply", tr("Apply"), None)
                                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                        this.apply_set(cx);
                                    })),
                            ),
                    ),
            )
    }

    fn render_temporal(&self, p: &Palette, mono: SharedString, cx: &mut Context<Self>) -> Div {
        let show_calendar = matches!(self.kind, RichKind::Date | RichKind::Timestamp);
        let show_time = matches!(self.kind, RichKind::Time | RichKind::Timestamp);
        let width = if show_calendar {
            DATE_PICKER_WIDTH
        } else {
            TIME_PICKER_WIDTH
        };
        let active_offset = if self.kind == RichKind::Date {
            None
        } else {
            resolve_commit_offset(self.preserved_offset, self.has_tz, self.tz_mode)
        };
        let today = today_for_mode(self.tz_mode);

        let tz_chip = |id: &'static str, label: &'static str, mode: TzMode| {
            let active = self.tz_mode == mode;
            div()
                .id(id)
                .px_1p5()
                .py_0p5()
                .corner_sm()
                .cursor_pointer()
                .type_role(TypeRole::Micro)
                .font_weight(if active {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::NORMAL
                })
                .when(active, |d| {
                    d.bg(with_alpha(p.accent, 0.16)).text_color(rgb(p.accent))
                })
                .when(!active, |d| {
                    d.text_color(rgb(p.muted)).hover(|s| s.bg(rgb(p.hover)))
                })
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.set_tz_mode(mode, cx);
                }))
                .child(label)
        };

        let tz_row = div()
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(
                        Icon::new(if show_calendar {
                            IconName::Calendar
                        } else {
                            IconName::Clock
                        })
                        .size_3()
                        .text_color(rgb(p.muted)),
                    )
                    .child(
                        div()
                            .type_role(TypeRole::Secondary)
                            .text_color(rgb(p.muted))
                            .child(match self.kind {
                                RichKind::Date => tr("Date"),
                                RichKind::Time => tr("Time"),
                                _ => tr("Timestamp"),
                            }),
                    )
                    .when_some(active_offset, |d, off| {
                        let off_label = off.to_string();
                        d.child(
                            div()
                                .id("inline-tz-offset")
                                .px_1()
                                .corner_sm()
                                .bg(with_alpha(p.muted, 0.14))
                                .font_family(mono.clone())
                                .type_role(TypeRole::Micro)
                                .text_color(rgb(p.muted))
                                .tooltip(|window, cx| {
                                    tooltip_sized(Tooltip::new(
                                        tr("Timezone offset preserved on Apply"),
                                    ))
                                    .build(window, cx)
                                })
                                .child(off_label),
                        )
                    }),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_0p5()
                    .p_0p5()
                    .corner_sm()
                    .bg(rgb(p.bg))
                    .border_1()
                    .border_color(rgb(p.border))
                    .child(tz_chip("inline-tz-utc", "UTC", TzMode::Utc))
                    .child(tz_chip("inline-tz-local", tr("Local"), TzMode::Local)),
            );

        let calendar_section = show_calendar.then(|| {
            let days = calendar_month_cells(self.view_year, self.view_month);
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_1()
                        .child(
                            icon_button("inline-cal-prev", IconName::ChevronLeft, tr("Previous month"))
                                .size(ButtonSize::IconSm)
                                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                    this.step_calendar_month(-1, cx);
                                })),
                        )
                        .child(
                            div()
                                .flex_1()
                                .text_center()
                                .type_role(TypeRole::Body)
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(p.text))
                                .child(month_year_label(self.view_year, self.view_month)),
                        )
                        .child(
                            icon_button("inline-cal-next", IconName::ChevronRight, tr("Next month"))
                                .size(ButtonSize::IconSm)
                                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                    this.step_calendar_month(1, cx);
                                })),
                        ),
                )
                .child(
                    div()
                        .grid()
                        .grid_cols(7)
                        .gap_0p5()
                        .children(WEEKDAYS.iter().map(|wd| {
                            div()
                                .h(ui_rem(20.))
                                .flex()
                                .items_center()
                                .justify_center()
                                .type_role(TypeRole::Micro)
                                .text_color(rgb(p.muted))
                                .child(tr(wd))
                        })),
                )
                .child(div().grid().grid_cols(7).gap_0p5().children(
                    days.into_iter().enumerate().map(|(idx, cell)| {
                        let is_selected = cell.date == self.selected_date;
                        let is_today = cell.date == today;
                        let day_num = cell.date.day().to_string();
                        let date = cell.date;
                        div()
                            .id(("inline-cal-day", idx))
                            .h(ui_rem(26.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .corner_sm()
                            .cursor_pointer()
                            .font_family(mono.clone())
                            .type_role(TypeRole::Secondary)
                            .when(is_selected, |d| {
                                d.bg(rgb(p.accent_fill))
                                    .text_color(rgb(p.on_accent))
                                    .font_weight(FontWeight::SEMIBOLD)
                            })
                            .when(!is_selected && is_today, |d| {
                                d.border_1()
                                    .border_color(rgb(p.accent))
                                    .text_color(rgb(if cell.in_current_month {
                                        p.accent
                                    } else {
                                        p.muted
                                    }))
                                    .hover(|s| s.bg(rgb(p.hover)))
                            })
                            .when(!is_selected && !is_today && cell.in_current_month, |d| {
                                d.text_color(rgb(p.text)).hover(|s| s.bg(rgb(p.hover)))
                            })
                            .when(!is_selected && !is_today && !cell.in_current_month, |d| {
                                d.text_color(with_alpha(p.muted, 0.5))
                                    .hover(|s| s.bg(rgb(p.hover)))
                            })
                            .on_click(cx.listener(move |this, ev: &ClickEvent, _, cx| {
                                this.select_calendar_date(date, ev.click_count() >= 2, cx);
                            }))
                            .child(day_num)
                    }),
                ))
        });

        let time_section = show_time.then(|| {
            let input_entity = self.time_input.as_ref().expect("time input exists");
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1p5()
                        .child(
                            div()
                                .flex_none()
                                .type_role(TypeRole::Secondary)
                                .text_color(rgb(p.muted))
                                .child(tr("Time")),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .font_family(mono.clone())
                                .child(Input::new(input_entity).manta_input(InputSize::Regular)),
                        ),
                )
                .when_some(self.time_error.clone(), |d, err| {
                    d.child(
                        div()
                            .type_role(TypeRole::Secondary)
                            .text_color(rgb(p.danger))
                            .child(err),
                    )
                })
        });

        let quick_row = div()
            .flex()
            .items_center()
            .justify_between()
            .gap_1()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .when(show_calendar, |d| {
                        d.child(
                            ghost_button("inline-temporal-today", tr("Today"), None)
                                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                    this.set_today(cx);
                                })),
                        )
                    })
                    .when(show_time, |d| {
                        d.child(
                            ghost_button("inline-temporal-now", tr("Now"), None)
                                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                    this.set_now(window, cx);
                                })),
                        )
                    }),
            )
            .when(self.nullable, |d| {
                d.child(
                    ghost_button("inline-temporal-null", tr("Set NULL"), None)
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.commit_null(cx);
                        })),
                )
            });

        let footer = div()
            .pt_1p5()
            .border_t_1()
            .border_color(rgb(p.border))
            .flex()
            .items_center()
            .justify_end()
            .gap_1()
            .child(
                ghost_button("inline-temporal-cancel", tr("Cancel"), None)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.cancel(cx);
                    })),
            )
            .child(
                primary_button("inline-temporal-apply", tr("Apply"), None)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.apply_temporal(cx);
                    })),
            );

        self.container(width, cx)
            .child(self.render_header(p))
            .child(tz_row)
            .children(calendar_section)
            .children(time_section)
            .child(quick_row)
            .child(footer)
    }

    fn render_fallback(&self, p: &Palette, cx: &mut Context<Self>) -> Div {
        self.container(OPTION_PICKER_WIDTH, cx)
            .child(self.render_header(p))
            .child(
                div()
                    .py_2()
                    .type_role(TypeRole::Secondary)
                    .text_color(rgb(p.muted))
                    .child(tr("No quick-picker available for this column type.")),
            )
            .when(self.nullable, |d| {
                d.child(self.render_null_row("inline-fallback-null", p, cx))
            })
    }
}

impl Render for InlinePicker {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette(cx);
        let mono = mono_font(cx);

        match self.kind {
            RichKind::Bool => self.render_bool(&p, mono, cx),
            RichKind::Enum => self.render_enum(&p, mono, cx),
            RichKind::Set => self.render_set(&p, mono, cx),
            RichKind::Date | RichKind::Time | RichKind::Timestamp => {
                self.render_temporal(&p, mono, cx)
            }
            _ => self.render_fallback(&p, cx),
        }
    }
}

fn picker_row(id: impl Into<ElementId>, selected: bool, p: &Palette) -> Stateful<Div> {
    div()
        .id(id.into())
        .flex()
        .items_center()
        .justify_between()
        .gap_2()
        .px_2()
        .py_1()
        .corner_sm()
        .cursor_pointer()
        .when(selected, |d| d.bg(rgb(p.selected)))
        .hover(|s| s.bg(rgb(p.hover)))
}

fn empty_list_note(p: &Palette, message: &'static str) -> AnyElement {
    div()
        .py_3()
        .type_role(TypeRole::Secondary)
        .text_color(rgb(p.muted))
        .text_center()
        .child(message)
        .into_any_element()
}

// -----------------------------------------------------------------------------
// Pure Domain Helpers
// -----------------------------------------------------------------------------

pub(crate) fn value_as_option_string(value: &Value) -> Option<String> {
    match value {
        Value::Null => None,
        Value::Text(s) => Some(s.clone()),
        other => Some(other.to_string()),
    }
}

pub(crate) fn parse_bool_value(value: &Value) -> Option<bool> {
    match value {
        Value::Bool(b) => Some(*b),
        Value::Int(i) => Some(*i != 0),
        Value::Text(s) => match s.trim().to_ascii_lowercase().as_str() {
            "true" | "t" | "1" | "yes" => Some(true),
            "false" | "f" | "0" | "no" => Some(false),
            _ => None,
        },
        _ => None,
    }
}

pub(crate) fn bool_commit_value(column: &ColumnInfo, original: &Value, chosen: bool) -> Value {
    match original {
        Value::Bool(_) => Value::Bool(chosen),
        Value::Int(_) => Value::Int(i64::from(chosen)),
        _ => {
            let lower = column.data_type.trim().to_ascii_lowercase();
            if lower == "tinyint(1)" || lower.starts_with("tinyint(1) ") {
                Value::Int(i64::from(chosen))
            } else {
                Value::Bool(chosen)
            }
        }
    }
}

pub(crate) fn filter_enum_values<'a>(values: &'a [String], query: &str) -> Vec<&'a str> {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return values.iter().map(String::as_str).collect();
    }
    values
        .iter()
        .filter(|v| v.to_lowercase().contains(&q))
        .map(String::as_str)
        .collect()
}

fn pick_enum_enter_candidate(filtered: &[&str], query: &str) -> Option<String> {
    let q = query.trim();
    if !q.is_empty()
        && let Some(exact) = filtered.iter().find(|v| v.eq_ignore_ascii_case(q))
    {
        return Some((*exact).to_string());
    }
    filtered.first().map(|v| (*v).to_string())
}

pub(crate) fn parse_set_values(value: &Value) -> HashSet<String> {
    let Some(text) = value_as_option_string(value) else {
        return HashSet::new();
    };
    text.split(',')
        .filter(|item| !item.is_empty())
        .map(str::to_string)
        .collect()
}

pub(crate) fn format_set_values(enum_values: &[String], selected: &HashSet<String>) -> String {
    enum_values
        .iter()
        .filter(|v| selected.contains(v.as_str()))
        .cloned()
        .collect::<Vec<_>>()
        .join(",")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CalendarDay {
    pub(crate) date: NaiveDate,
    pub(crate) in_current_month: bool,
}

pub(crate) fn calendar_month_cells(year: i32, month: u32) -> Vec<CalendarDay> {
    let first = NaiveDate::from_ymd_opt(year, month, 1)
        .unwrap_or_else(|| NaiveDate::from_ymd_opt(1970, 1, 1).expect("valid epoch"));
    let leading = i64::from(first.weekday().num_days_from_monday());
    let grid_start = first - Duration::days(leading);
    (0..42)
        .map(|i| {
            let date = grid_start + Duration::days(i);
            CalendarDay {
                date,
                in_current_month: date.year() == first.year() && date.month() == first.month(),
            }
        })
        .collect()
}

pub(crate) fn step_month(year: i32, month: u32, delta: i32) -> (i32, u32) {
    let zero_month = month.clamp(1, 12) as i32 - 1;
    let total = year * 12 + zero_month + delta;
    let next_year = total.div_euclid(12);
    let next_month = (total.rem_euclid(12) + 1) as u32;
    (next_year, next_month)
}

pub(crate) fn month_year_label(year: i32, month: u32) -> String {
    NaiveDate::from_ymd_opt(year, month, 1)
        .map(|d| {
            let month = tr(MONTHS[d.month0() as usize]);
            trf!("{month} {year}", month = month, year = d.year())
        })
        .unwrap_or_else(|| format!("{year:04}-{month:02}"))
}

pub(crate) fn parse_time_input(raw: &str) -> Result<NaiveTime, String> {
    let s = raw.trim();
    if s.is_empty() {
        return Err(tr("Enter time as HH:MM:SS").into());
    }
    for fmt in ["%H:%M:%S%.f", "%H:%M"] {
        if let Ok(time) = NaiveTime::parse_from_str(s, fmt) {
            return Ok(time);
        }
    }
    Err(tr("Enter time as HH:MM:SS").into())
}

pub(crate) fn format_time_input(time: NaiveTime) -> String {
    let base = time.format("%H:%M:%S").to_string();
    let ns = chrono::Timelike::nanosecond(&time);
    if ns == 0 {
        return base;
    }
    let frac_full = format!("{ns:09}");
    let frac = frac_full.trim_end_matches('0');
    format!("{base}.{frac}")
}

fn mode_offset(mode: TzMode) -> FixedOffset {
    match mode {
        TzMode::Utc => FixedOffset::east_opt(0).expect("UTC offset"),
        TzMode::Local => *Local::now().offset(),
    }
}

pub(crate) fn today_for_mode(mode: TzMode) -> NaiveDate {
    match mode {
        TzMode::Utc => Utc::now().date_naive(),
        TzMode::Local => Local::now().date_naive(),
    }
}

pub(crate) fn resolve_commit_offset(
    preserved_offset: Option<FixedOffset>,
    has_tz: bool,
    mode: TzMode,
) -> Option<FixedOffset> {
    preserved_offset.or_else(|| has_tz.then(|| mode_offset(mode)))
}

pub(crate) fn apply_temporal_now(
    kind: RichKind,
    has_tz: bool,
    had_offset: bool,
    mode: TzMode,
) -> (NaiveDate, String, Option<FixedOffset>) {
    let now_text = temporal_now(kind, has_tz || had_offset, mode);
    match parse_temporal(kind, &now_text) {
        Some(pt) => (pt.date, format_time_input(pt.time), pt.offset),
        None => (
            today_for_mode(mode),
            "00:00:00".to_string(),
            (has_tz || had_offset).then(|| mode_offset(mode)),
        ),
    }
}

pub(crate) fn commit_temporal_value(
    kind: RichKind,
    date: NaiveDate,
    time_text: &str,
    preserved_offset: Option<FixedOffset>,
    has_tz: bool,
    mode: TzMode,
) -> Result<Value, String> {
    let parsed = match kind {
        RichKind::Date => ParsedTemporal {
            date,
            time: NaiveTime::MIN,
            offset: None,
        },
        RichKind::Time => {
            let time = parse_time_input(time_text)?;
            let epoch = NaiveDate::from_ymd_opt(1970, 1, 1).expect("valid epoch");
            ParsedTemporal {
                date: epoch,
                time,
                offset: resolve_commit_offset(preserved_offset, has_tz, mode),
            }
        }
        _ => {
            let time = parse_time_input(time_text)?;
            ParsedTemporal {
                date,
                time,
                offset: resolve_commit_offset(preserved_offset, has_tz, mode),
            }
        }
    };
    Ok(Value::Text(format_temporal(kind, &parsed)))
}

#[cfg(test)]
mod tests {
    use chrono::{FixedOffset, NaiveDate};
    use manta_app::rich_value::{RichKind, TzMode, parse_temporal};
    use manta_core::driver::{ColumnInfo, Value};

    use super::{
        apply_temporal_now, bool_commit_value, calendar_month_cells, commit_temporal_value,
        filter_enum_values, format_set_values, month_year_label, parse_bool_value,
        parse_set_values, pick_enum_enter_candidate, step_month, supports_inline_picker,
    };

    fn col(data_type: &str, enum_values: Vec<&str>) -> ColumnInfo {
        ColumnInfo {
            name: "c".into(),
            data_type: data_type.into(),
            nullable: true,
            is_primary_key: false,
            default_value: None,
            is_auto_generated: false,
            origin: None,
            is_generated: false,
            on_update_expr: None,
            enum_values: enum_values.into_iter().map(String::from).collect(),
        }
    }

    #[test]
    fn supports_inline_picker_matches_expected_rich_kinds() {
        for kind in [
            RichKind::Bool,
            RichKind::Enum,
            RichKind::Set,
            RichKind::Date,
            RichKind::Time,
            RichKind::Timestamp,
        ] {
            assert!(supports_inline_picker(kind), "{kind:?}");
        }
        for kind in [
            RichKind::Json,
            RichKind::Array,
            RichKind::Binary,
            RichKind::Number,
            RichKind::Text,
        ] {
            assert!(!supports_inline_picker(kind), "{kind:?}");
        }
    }

    #[test]
    fn bool_coercion_preserves_bool_and_mysql_tinyint_variants() {
        let pg_bool = col("boolean", vec![]);
        let my_tinyint = col("tinyint(1)", vec![]);
        let my_tinyint_unsigned = col("tinyint(1) unsigned", vec![]);

        assert_eq!(parse_bool_value(&Value::Bool(true)), Some(true));
        assert_eq!(parse_bool_value(&Value::Int(0)), Some(false));
        assert_eq!(parse_bool_value(&Value::Int(1)), Some(true));
        assert_eq!(parse_bool_value(&Value::Text("TRUE".into())), Some(true));
        assert_eq!(parse_bool_value(&Value::Null), None);

        assert_eq!(
            bool_commit_value(&pg_bool, &Value::Bool(false), true),
            Value::Bool(true)
        );
        assert_eq!(
            bool_commit_value(&pg_bool, &Value::Null, false),
            Value::Bool(false)
        );
        assert_eq!(
            bool_commit_value(&my_tinyint, &Value::Int(1), false),
            Value::Int(0)
        );
        assert_eq!(
            bool_commit_value(&my_tinyint, &Value::Null, true),
            Value::Int(1)
        );
        assert_eq!(
            bool_commit_value(&my_tinyint_unsigned, &Value::Null, false),
            Value::Int(0)
        );
    }

    #[test]
    fn enum_filtering_and_enter_candidate_selection() {
        let values = vec![
            "pending".into(),
            "paid".into(),
            "partially_paid".into(),
            "refunded".into(),
        ];
        assert_eq!(
            filter_enum_values(&values, ""),
            vec!["pending", "paid", "partially_paid", "refunded"]
        );
        assert_eq!(
            filter_enum_values(&values, "PAID"),
            vec!["paid", "partially_paid"]
        );
        assert_eq!(
            pick_enum_enter_candidate(&["partially_paid", "paid"], "paid"),
            Some("paid".into())
        );
        assert_eq!(
            pick_enum_enter_candidate(&["pending", "paid"], "pe"),
            Some("pending".into())
        );
        assert_eq!(pick_enum_enter_candidate(&[], "missing"), None);
    }

    #[test]
    fn set_parsing_and_canonical_formatting() {
        let members = vec!["read".into(), "write".into(), "admin".into()];
        let parsed = parse_set_values(&Value::Text("admin,read".into()));
        assert_eq!(parsed.len(), 2);
        assert!(parsed.contains("read"));
        assert!(parsed.contains("admin"));

        // Emits values in schema order joined by `,`.
        assert_eq!(format_set_values(&members, &parsed), "read,admin");

        let empty = parse_set_values(&Value::Text(String::new()));
        assert!(empty.is_empty());
        assert_eq!(format_set_values(&members, &empty), "");
        assert!(parse_set_values(&Value::Null).is_empty());
    }

    #[test]
    fn calendar_grid_and_month_stepping_align_monday_to_sunday() {
        // December 2026 starts on Tuesday -> leading Monday is Nov 30, 2026.
        let dec = calendar_month_cells(2026, 12);
        assert_eq!(dec.len(), 42);
        assert_eq!(dec[0].date, NaiveDate::from_ymd_opt(2026, 11, 30).unwrap());
        assert!(!dec[0].in_current_month);
        assert_eq!(dec[1].date, NaiveDate::from_ymd_opt(2026, 12, 1).unwrap());
        assert!(dec[1].in_current_month);
        assert_eq!(dec[31].date, NaiveDate::from_ymd_opt(2026, 12, 31).unwrap());
        assert!(dec[31].in_current_month);
        assert_eq!(dec[32].date, NaiveDate::from_ymd_opt(2027, 1, 1).unwrap());
        assert!(!dec[32].in_current_month);

        assert_eq!(step_month(2026, 1, -1), (2025, 12));
        assert_eq!(step_month(2026, 12, 1), (2027, 1));
        assert_eq!(month_year_label(2026, 12), "December 2026");
    }

    #[test]
    fn temporal_commit_preserves_fixed_offset_and_handles_null_tz_init() {
        let initial = parse_temporal(RichKind::Timestamp, "2026-12-01 16:16:19+07:00").unwrap();
        let edited_date = NaiveDate::from_ymd_opt(2026, 12, 15).unwrap();
        assert_eq!(
            commit_temporal_value(
                RichKind::Timestamp,
                edited_date,
                "09:30:00",
                initial.offset,
                true,
                TzMode::Utc,
            ),
            Ok(Value::Text("2026-12-15 09:30:00+07:00".into()))
        );

        // NULL initialization on timestamptz emits UTC (+00:00) by default.
        assert_eq!(
            commit_temporal_value(
                RichKind::Timestamp,
                edited_date,
                "12:00:00",
                None,
                true,
                TzMode::Utc,
            ),
            Ok(Value::Text("2026-12-15 12:00:00+00:00".into()))
        );

        // Naive timestamp stays offset-free.
        assert_eq!(
            commit_temporal_value(
                RichKind::Timestamp,
                edited_date,
                "12:00",
                None,
                false,
                TzMode::Utc,
            ),
            Ok(Value::Text("2026-12-15 12:00:00".into()))
        );

        // timetz preserves explicit offset.
        let timetz = parse_temporal(RichKind::Time, "08:09:10+05:30").unwrap();
        assert_eq!(
            commit_temporal_value(
                RichKind::Time,
                edited_date,
                "11:22:33",
                timetz.offset,
                true,
                TzMode::Utc,
            ),
            Ok(Value::Text("11:22:33+05:30".into()))
        );

        // Date formatting ignores time/offset.
        assert_eq!(
            commit_temporal_value(RichKind::Date, edited_date, "", None, false, TzMode::Utc),
            Ok(Value::Text("2026-12-15".into()))
        );

        // Invalid time returns clear error.
        assert!(
            commit_temporal_value(
                RichKind::Timestamp,
                edited_date,
                "99:99:99",
                None,
                false,
                TzMode::Utc,
            )
            .is_err()
        );

        // Now on offset-bearing type emits UTC +00:00 when TzMode::Utc is selected.
        let (_d, _t, now_off) = apply_temporal_now(RichKind::Timestamp, true, true, TzMode::Utc);
        assert_eq!(now_off, FixedOffset::east_opt(0));
    }
}
