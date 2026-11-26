//! Grid rendering shared by the Table tab's data grid and the Query editor's results: column
//! sizing, header and body cells, and the frame that scrolls virtualized rows vertically and
//! the whole grid sideways, with scrollbar overlays.
//!
//! Style (spec §5.2): `thead` header with name, muted type and a key icon on primary keys;
//! zebra rows; cells in the mono font with numbers right-aligned and NULL italic muted;
//! staged cells get the accent tint with an inset border; the selected row is `selected`.

use std::ops::Range;

use gpui_kit::assets::IconName;
use gpui_kit::component::scroll::Scrollbar;
use gpui_kit::component::{ActiveTheme as _, Icon};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use manta_app::grid::{CellKind, cell_preview, cell_style_kind, row_is_zebra};
use manta_app::ui::theme_runtime::{palette, with_alpha};
use manta_app::ui::tokens::Palette;
use manta_core::driver::{ColumnInfo, QueryResult, Value};

pub const ROW_HEIGHT: f32 = 28.;
/// Grid text size (spec: mono 11.5px).
pub const MONO_SIZE: f32 = 11.5;
/// Size of the column type next to its name.
const TYPE_SIZE: f32 = 10.;
const MIN_COL_WIDTH: f32 = 70.;
const MAX_COL_WIDTH: f32 = 320.;
/// Approximate advance of one mono character at [`MONO_SIZE`], for sizing columns.
const CHAR_WIDTH: f32 = 7.;
/// Approximate advance of one character of the column type.
const TYPE_CHAR_WIDTH: f32 = 6.;
/// Horizontal cell padding (both sides).
const CELL_PADDING: f32 = 20.;
/// Room in a header for the key icon, the sort arrow and the gaps around them.
const HEADER_ICONS: f32 = 34.;
/// Rows sampled when sizing columns.
const WIDTH_SAMPLE: usize = 50;

/// The mono family: JetBrains Mono when the embedded fonts registered, else the theme's
/// fallback (GPUI panics on a family it cannot find, so never name it directly).
pub fn mono_font(cx: &App) -> SharedString {
    cx.theme().mono_font_family.clone()
}

/// Column widths fitted to the header (name, type and icons) and a sample of the cells.
pub fn column_widths(result: &QueryResult) -> Vec<Pixels> {
    result
        .columns
        .iter()
        .enumerate()
        .map(|(c, column)| {
            let content = result
                .rows
                .iter()
                .take(WIDTH_SAMPLE)
                .filter_map(|row| row.get(c))
                .map(|v| cell_preview(v).chars().count())
                .max()
                .unwrap_or(0) as f32
                * CHAR_WIDTH;
            let header = column.name.chars().count() as f32 * CHAR_WIDTH
                + column.data_type.chars().count() as f32 * TYPE_CHAR_WIDTH
                + HEADER_ICONS;
            px((content.max(header) + CELL_PADDING).clamp(MIN_COL_WIDTH, MAX_COL_WIDTH))
        })
        .collect()
}

/// Header cell of column `c`: key icon when `pk`, the name, then the type in muted text.
/// Callers may append more children (the sort arrow).
pub fn header_cell(
    p: &Palette,
    c: usize,
    width: Pixels,
    column: &ColumnInfo,
    pk: bool,
) -> Stateful<Div> {
    div()
        .id(("grid-th", c))
        .flex()
        .flex_none()
        .items_center()
        .gap_1p5()
        .w(width)
        .h_full()
        .px_2p5()
        .border_r_1()
        .border_color(rgb(p.grid_line))
        .when(pk, |d| {
            d.child(
                Icon::new(IconName::Key)
                    .size(px(11.))
                    .flex_none()
                    .text_color(rgb(p.warning)),
            )
        })
        .child(
            div()
                .min_w_0()
                .truncate()
                .font_weight(FontWeight::MEDIUM)
                .child(column.name.clone()),
        )
        .when(!column.data_type.is_empty(), |d| {
            d.child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_size(px(TYPE_SIZE))
                    .text_color(rgb(p.muted))
                    .child(column.data_type.to_lowercase()),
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

/// Body row `index`: `selected` fill, else zebra on odd rows and `hover` under the pointer.
pub fn body_row(p: &Palette, index: usize, selected: bool) -> Div {
    let row = div()
        .flex()
        .h(px(ROW_HEIGHT))
        .border_b_1()
        .border_color(rgb(p.grid_line));
    if selected {
        row.bg(rgb(p.selected))
    } else {
        row.when(row_is_zebra(index), |d| d.bg(rgb(p.zebra)))
            .hover(|s| s.bg(rgb(p.hover)))
    }
}

/// Body cell holding `value` (numbers right-aligned; a staged edit tinted, with an inset
/// border). Add the content with [`cell_value`] or an editor; `id` must be unique within the
/// grid.
pub fn body_cell(
    p: &Palette,
    id: usize,
    width: Pixels,
    value: &Value,
    staged: bool,
) -> Stateful<Div> {
    let numeric = matches!(value, Value::Int(_) | Value::Float(_));
    div()
        .id(("grid-cell", id))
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
        .when(cell_style_kind(value, staged) == CellKind::Staged, |d| {
            d.bg(with_alpha(p.staged, p.staged_bg_alpha)).child(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full()
                    .border_1()
                    .border_color(with_alpha(p.staged, p.staged_border_alpha)),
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

/// Rows `range` of `result`, without any interaction.
pub fn read_only_rows(
    p: &Palette,
    result: &QueryResult,
    widths: &[Pixels],
    range: Range<usize>,
) -> Vec<AnyElement> {
    let columns = result.columns.len();
    range
        .filter_map(|r| {
            let row = result.rows.get(r)?;
            Some(
                body_row(p, r, false)
                    .children(row.iter().enumerate().map(|(c, value)| {
                        body_cell(p, r * columns + c, widths[c], value, false)
                            .child(cell_value(p, value, false))
                    }))
                    .into_any_element(),
            )
        })
        .collect()
}

/// `header` above the virtualized `rows`, in the mono font. Both scroll sideways together; a
/// sideways gesture never scrolls the rows vertically, and the reverse.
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
        .relative()
        .size_full()
        .font_family(mono_font(cx))
        .text_size(px(MONO_SIZE))
        .text_color(rgb(p.text))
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
        )
        .child(
            div()
                .absolute()
                .left_0()
                .right_0()
                .bottom_0()
                .h(Scrollbar::width())
                .child(Scrollbar::horizontal(h_scroll).viewport_from_layout()),
        )
}
