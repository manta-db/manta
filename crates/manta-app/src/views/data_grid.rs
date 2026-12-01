//! Grid rendering shared by the Table tab's data grid and the Query editor's results: column
//! sizing, header and body cells, and the frame that scrolls virtualized rows vertically and
//! the whole grid sideways, with scrollbar overlays.
//!
//! Style (spec §5.2): `thead` header with name, muted type and a key icon on primary keys;
//! zebra rows; cells in the mono font with numbers right-aligned and NULL italic muted;
//! staged cells get the accent tint with an inset border; the selected row is `selected`.

use std::ops::Range;

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::component::scroll::{Scrollbar, ScrollbarMode};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use manta_app::grid::{
    CellKind, ColumnSpan, GRID_KEY_ICON_PX, cell_preview, cell_style_kind, column_width,
    header_name_budget, row_is_zebra, visible_columns,
};
use manta_app::rich_value::{DetectedImage, RichKind, detect_image_format};
use manta_app::ui::theme_runtime::{mono_font, palette, with_alpha};
use manta_app::ui::tokens::Palette;
use manta_core::driver::{ColumnInfo, QueryResult, Value};

pub const ROW_HEIGHT: f32 = 28.;
/// Grid text size (spec: mono 11.5px).
pub const MONO_SIZE: f32 = 11.5;
/// Size of the column type next to its name.
const TYPE_SIZE: f32 = 10.;
/// Rows sampled when sizing columns.
const WIDTH_SAMPLE: usize = 50;

/// Column widths fitted to the header (name, type and icons) and a sample of the cells.
pub fn column_widths(result: &QueryResult) -> Vec<Pixels> {
    result
        .columns
        .iter()
        .enumerate()
        .map(|(c, column)| {
            let widest = result
                .rows
                .iter()
                .take(WIDTH_SAMPLE)
                .filter_map(|row| row.get(c))
                .map(|v| cell_preview(v).chars().count())
                .max()
                .unwrap_or(0);
            px(column_width(&column.name, &column.data_type, widest))
        })
        .collect()
}

/// Header cell of column `c`, left-aligned: key icon when `pk`, the name, the type in muted
/// text, and the `sort` arrow at the end. When space is short the type is truncated first,
/// then the name (it gets a fixed budget, see [`header_name_budget`]); the icons never shrink.
pub fn header_cell(
    p: &Palette,
    c: usize,
    width: Pixels,
    column: &ColumnInfo,
    pk: bool,
    sort: Option<IconName>,
) -> Stateful<Div> {
    let has_type = !column.data_type.is_empty();
    let name_budget = header_name_budget(f32::from(width), pk, sort.is_some(), has_type);
    div()
        .id(("grid-th", c))
        .flex()
        .flex_none()
        .items_center()
        .gap_1p5()
        .w(width)
        .h_full()
        .px_2p5()
        .overflow_hidden()
        .border_r_1()
        .border_color(rgb(p.grid_line))
        .when(pk, |d| {
            d.child(
                Icon::new(IconName::Key)
                    .size(px(GRID_KEY_ICON_PX))
                    .flex_none()
                    .text_color(rgb(p.warning)),
            )
        })
        .child(
            div()
                .flex_none()
                .max_w(px(name_budget))
                .truncate()
                .font_weight(FontWeight::MEDIUM)
                .child(column.name.clone()),
        )
        .when(has_type, |d| {
            d.child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(px(TYPE_SIZE))
                    .text_color(rgb(p.muted))
                    .child(column.data_type.to_lowercase()),
            )
        })
        .when_some(sort, |d, arrow| {
            d.child(
                Icon::new(arrow)
                    .size_3()
                    .flex_none()
                    .text_color(rgb(p.accent)),
            )
        })
}

pub fn header_row(p: &Palette, cells: impl IntoIterator<Item = impl IntoElement>) -> Div {
    div()
        .flex()
        .flex_none()
        .h(px(ROW_HEIGHT))
        .bg(rgb(p.thead))
        .border_b_1()
        .border_color(rgb(p.border))
        .children(cells)
}

/// Visual state of a grid body row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowTone {
    Normal,
    Selected,
    Draft,
    Deleted,
}

/// Body row `index`: `selected` fill, else zebra on odd rows and `hover` under the pointer.
pub fn body_row(p: &Palette, index: usize, selected: bool) -> Div {
    body_row_with_tone(
        p,
        index,
        if selected {
            RowTone::Selected
        } else {
            RowTone::Normal
        },
    )
}

/// Body row `index` styled according to [`RowTone`].
pub fn body_row_with_tone(p: &Palette, index: usize, tone: RowTone) -> Div {
    let row = div()
        .group("grid-row")
        .relative()
        .flex()
        .h(px(ROW_HEIGHT))
        .border_b_1()
        .border_color(rgb(p.grid_line));
    match tone {
        RowTone::Normal => row
            .when(row_is_zebra(index), |d| d.bg(rgb(p.zebra)))
            .hover(|s| s.bg(rgb(p.hover))),
        RowTone::Selected => row.bg(rgb(p.selected)).child(
            div()
                .absolute()
                .left_0()
                .top_0()
                .bottom_0()
                .w(px(2.))
                .bg(rgb(p.accent)),
        ),
        RowTone::Draft => row.bg(with_alpha(p.success, 0.13)),
        RowTone::Deleted => row
            .bg(with_alpha(p.danger, 0.13))
            .text_color(rgb(p.muted))
            .line_through(),
    }
}

/// Foreign-key jump arrow pinned to a cell's right edge: muted at rest, full opacity on
/// row hover, accent on hover.
pub fn fk_arrow(p: &Palette, id: usize, tooltip: String) -> Stateful<Div> {
    let accent = p.accent;
    div()
        .id(("fk-arrow", id))
        .absolute()
        .right_1()
        .top_0()
        .bottom_0()
        .my_auto()
        .w(px(16.))
        .h(px(16.))
        .rounded(px(3.))
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .text_size(px(11.))
        .text_color(rgb(p.muted))
        .opacity(0.45)
        .group_hover("grid-row", |s| s.opacity(1.0))
        .hover(move |s| s.text_color(rgb(accent)).bg(with_alpha(accent, 0.14)))
        .tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
        .child("→")
}

/// Body cell holding `value` (numbers right-aligned; optional conditional highlight tint
/// beneath staged-edit tint and inset border; 2px focused cell outline on top). Add the
/// content with [`cell_value`], [`rich_cell_value`], or an editor; `id` must be unique
/// within the grid.
pub fn body_cell(
    p: &Palette,
    id: usize,
    width: Pixels,
    value: &Value,
    staged: bool,
    selected_cell: bool,
    highlight_bg: Option<(u32, f32)>,
) -> Stateful<Div> {
    let numeric = matches!(value, Value::Int(_) | Value::Float(_));
    div()
        .id(("grid-cell", id))
        .group("grid-cell")
        .relative()
        .flex()
        .flex_none()
        .items_center()
        .when(numeric, |d| d.justify_end())
        .w(width)
        .h_full()
        .px_2p5()
        .border_r_1()
        .border_color(rgb(p.grid_line))
        .when_some(highlight_bg, |d, (color, alpha)| {
            d.bg(with_alpha(color, alpha))
        })
        .when(cell_style_kind(value, staged) == CellKind::Staged, |d| {
            d.child(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full()
                    .bg(with_alpha(p.staged, p.staged_bg_alpha))
                    .border_1()
                    .border_color(with_alpha(p.staged, p.staged_border_alpha)),
            )
        })
        .when(selected_cell, |d| {
            d.child(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full()
                    .border_2()
                    .border_color(rgb(p.accent)),
            )
        })
}

/// One-line cell text. NULL is italic, and muted unless it is a staged edit (muted text
/// is not checked for contrast on the staged tint).
pub fn cell_value(p: &Palette, value: &Value, staged: bool) -> Div {
    div()
        .min_w_0()
        .truncate()
        .when(*value == Value::Null, |d| d.italic())
        .when(cell_style_kind(value, staged) == CellKind::Null, |d| {
            d.text_color(rgb(p.muted))
        })
        .child(cell_preview(value))
}

/// Formats a byte count cleanly for binary badges and inspector headers.
pub fn format_bytes_compact(len: usize) -> String {
    if len < 1024 {
        format!("{len} B")
    } else if len < 1024 * 1024 {
        format!("{:.1} KiB", len as f64 / 1024.0)
    } else {
        format!("{:.1} MiB", len as f64 / (1024.0 * 1024.0))
    }
}

/// Renders type-aware visual cell content (enum/set pill, bool indicator, binary image/byte
/// badge), falling back to [`cell_value`] for scalar/text/JSON/array cells and `NULL`.
pub fn rich_cell_value(p: &Palette, kind: RichKind, value: &Value, staged: bool) -> Div {
    if *value == Value::Null {
        return cell_value(p, value, staged);
    }
    match kind {
        RichKind::Bool => {
            let parsed = match value {
                Value::Bool(b) => Some(*b),
                Value::Int(i) => Some(*i != 0),
                Value::Text(s) => match s.trim().to_ascii_lowercase().as_str() {
                    "true" | "t" | "1" | "yes" => Some(true),
                    "false" | "f" | "0" | "no" => Some(false),
                    _ => None,
                },
                _ => None,
            };
            match parsed {
                Some(b) => {
                    let dot_color = if b { p.success } else { p.muted };
                    div()
                        .min_w_0()
                        .flex()
                        .items_center()
                        .gap_1p5()
                        .child(
                            div()
                                .flex_none()
                                .w(px(6.))
                                .h(px(6.))
                                .rounded_full()
                                .when(b, |d| d.bg(rgb(dot_color)))
                                .when(!b, |d| d.border_1().border_color(rgb(dot_color))),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_color(rgb(if b { p.text } else { p.muted }))
                                .child(if b { "true" } else { "false" }),
                        )
                }
                None => cell_value(p, value, staged),
            }
        }
        RichKind::Enum | RichKind::Set => {
            let text = cell_preview(value);
            div().min_w_0().flex().items_center().child(
                div()
                    .max_w_full()
                    .truncate()
                    .px_1p5()
                    .py(px(1.))
                    .rounded(px(4.))
                    .bg(with_alpha(p.accent, 0.12))
                    .border_1()
                    .border_color(with_alpha(p.accent, 0.25))
                    .text_size(px(10.5))
                    .text_color(rgb(p.text))
                    .child(text),
            )
        }
        RichKind::Binary => {
            let (icon, label) = match value {
                Value::Bytes(bytes) => match detect_image_format(bytes) {
                    Some(fmt) => {
                        let tag = match fmt {
                            DetectedImage::Png => "PNG",
                            DetectedImage::Jpeg => "JPEG",
                            DetectedImage::Gif => "GIF",
                            DetectedImage::Webp => "WebP",
                        };
                        (
                            IconName::Image,
                            format!("{tag} · {}", format_bytes_compact(bytes.len())),
                        )
                    }
                    None => (IconName::Binary, format_bytes_compact(bytes.len())),
                },
                other => (IconName::Binary, cell_preview(other)),
            };
            div().min_w_0().flex().items_center().child(
                div()
                    .max_w_full()
                    .flex()
                    .items_center()
                    .gap_1()
                    .px_1p5()
                    .py(px(1.))
                    .rounded(px(4.))
                    .bg(with_alpha(p.muted, 0.14))
                    .border_1()
                    .border_color(rgb(p.border))
                    .text_size(px(10.5))
                    .text_color(rgb(p.muted))
                    .child(Icon::new(icon).size(px(11.)).flex_none())
                    .child(div().min_w_0().truncate().child(label)),
            )
        }
        _ => cell_value(p, value, staged),
    }
}

/// Subtle cell-level action trigger (inline quick-picker or cell inspector expand) pinned to
/// the cell's right edge, appearing on cell hover or when the cell has focus.
pub fn cell_trigger_button(
    p: &Palette,
    id: usize,
    icon: IconName,
    tooltip: &'static str,
    selected_cell: bool,
    has_fk_arrow: bool,
) -> Stateful<Div> {
    let accent = p.accent;
    let right_offset = if has_fk_arrow { px(20.) } else { px(4.) };
    div()
        .id(("cell-trigger", id))
        .absolute()
        .right(right_offset)
        .top_0()
        .bottom_0()
        .my_auto()
        .w(px(16.))
        .h(px(16.))
        .rounded(px(3.))
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .bg(with_alpha(p.panel, 0.9))
        .border_1()
        .border_color(rgb(p.border))
        .text_color(rgb(p.muted))
        .opacity(if selected_cell { 0.85 } else { 0.0 })
        .group_hover("grid-cell", |s| s.opacity(1.0))
        .hover(move |s| s.text_color(rgb(accent)).border_color(rgb(accent)))
        .tooltip(move |window, cx| Tooltip::new(tooltip).build(window, cx))
        .child(Icon::new(icon).size(px(10.5)))
}

/// Columns worth building for the current sideways scroll of `h_scroll`. Bounded by the window
/// width rather than the grid's last measured width, so a resize never shows unbuilt columns.
pub fn columns_in_view(widths: &[Pixels], h_scroll: &ScrollHandle, window: &Window) -> ColumnSpan {
    let widths: Vec<f32> = widths.iter().map(|w| f32::from(*w)).collect();
    visible_columns(
        &widths,
        f32::from(-h_scroll.offset().x),
        f32::from(window.viewport_size().width),
    )
}

/// `row` holding `cells` (the columns of `span`) between spacers standing in for the columns
/// it skips, so it keeps the full grid width.
pub fn spanned_row(
    row: Div,
    span: &ColumnSpan,
    cells: impl IntoIterator<Item = impl IntoElement>,
) -> Div {
    row.child(div().flex_none().w(px(span.before)))
        .children(cells)
        .child(div().flex_none().w(px(span.after)))
}

/// Placeholder text for an unset column of a draft row (`DEFAULT`).
pub fn default_cell_value(p: &Palette) -> Div {
    div()
        .min_w_0()
        .truncate()
        .italic()
        .text_color(rgb(p.muted))
        .child("DEFAULT")
}

/// Rows `range` of `result`, without any interaction; only the columns in view of `h_scroll`
/// are built.
pub fn read_only_rows(
    p: &Palette,
    result: &QueryResult,
    widths: &[Pixels],
    range: Range<usize>,
    h_scroll: &ScrollHandle,
    window: &Window,
) -> Vec<AnyElement> {
    read_only_rows_with(p, result, widths, range, h_scroll, window, |_, _, cell| {
        cell.into_any_element()
    })
}

/// Rows `range` of `result`, passing each body cell through `decorate(row, col, cell)`.
pub fn read_only_rows_with(
    p: &Palette,
    result: &QueryResult,
    widths: &[Pixels],
    range: Range<usize>,
    h_scroll: &ScrollHandle,
    window: &Window,
    mut decorate: impl FnMut(usize, usize, Stateful<Div>) -> AnyElement,
) -> Vec<AnyElement> {
    let columns = result.columns.len();
    let span = columns_in_view(widths, h_scroll, window);
    range
        .filter_map(|r| {
            let row = result.rows.get(r)?;
            let cells = row
                .iter()
                .enumerate()
                .skip(span.range.start)
                .take(span.range.len())
                .map(|(c, value)| {
                    let cell = body_cell(p, r * columns + c, widths[c], value, false, false, None)
                        .child(cell_value(p, value, false));
                    decorate(r, c, cell)
                });
            Some(spanned_row(body_row(p, r, false), &span, cells).into_any_element())
        })
        .collect()
}

/// `header` above the virtualized `rows`, in the mono font. Both scroll sideways together; a
/// sideways gesture never scrolls the rows vertically, and the reverse. The horizontal
/// scrollbar sits in its own strip below the rows and stays visible whenever the columns
/// overflow, so wide tables show they can be scrolled.
pub fn frame(
    cx: &App,
    header: Div,
    rows: UniformList,
    widths: &[Pixels],
    list_scroll: &UniformListScrollHandle,
    h_scroll: &ScrollHandle,
) -> Div {
    let p = palette(cx);
    let total_width: Pixels = widths.iter().copied().sum();
    let rows = rows.flex_1().track_scroll(list_scroll).map(|mut list| {
        list.style().restrict_scroll_to_axis = Some(true);
        list
    });
    div()
        .size_full()
        .flex()
        .flex_col()
        .font_family(mono_font(cx))
        .text_size(px(MONO_SIZE))
        .text_color(rgb(p.text))
        .child(
            div()
                .relative()
                .flex_1()
                .min_h_0()
                .w_full()
                .child(
                    div()
                        .id("grid-scroll-x")
                        .size_full()
                        .overflow_x_scroll()
                        .restrict_scroll_to_axis()
                        .track_scroll(h_scroll)
                        .child(
                            div()
                                .h_full()
                                .min_w_full()
                                .w(total_width)
                                .flex()
                                .flex_col()
                                .child(header)
                                .child(rows),
                        ),
                )
                .child(
                    div()
                        .absolute()
                        .top(px(ROW_HEIGHT))
                        .right_0()
                        .bottom_0()
                        .w(Scrollbar::width())
                        .child(Scrollbar::vertical(list_scroll).viewport_from_layout()),
                ),
        )
        .child(
            div().flex_none().w_full().h(Scrollbar::width()).child(
                Scrollbar::horizontal(h_scroll)
                    .mode(ScrollbarMode::Always)
                    .viewport_from_layout(),
            ),
        )
}
