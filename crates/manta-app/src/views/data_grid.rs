//! Grid rendering shared by the Table tab's data grid and the Query editor's results: column
//! sizing, header and body cells, and the frame that scrolls virtualized rows vertically and
//! the whole grid sideways, with scrollbar overlays.

use std::ops::Range;

use gpui_kit::component::scroll::Scrollbar;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use manta_app::grid::cell_preview;
use manta_app::ui::tokens::Palette;
use manta_core::driver::{QueryResult, Value};

pub const ROW_HEIGHT: f32 = 28.;
const MIN_COL_WIDTH: f32 = 70.;
const MAX_COL_WIDTH: f32 = 320.;
/// Approximate width of one character of grid text, for sizing columns.
const CHAR_WIDTH: f32 = 7.5;
/// Rows sampled when sizing columns.
const WIDTH_SAMPLE: usize = 50;

/// Column widths fitted to the header and a sample of the result's cells.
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
                .unwrap_or(0);
            // The header also holds the sort indicator.
            let chars = content.max(column.name.chars().count() + 2) as f32;
            px((chars * CHAR_WIDTH + 16.).clamp(MIN_COL_WIDTH, MAX_COL_WIDTH))
        })
        .collect()
}

/// Header cell of column `c` showing `name`; callers may append more children.
pub fn header_cell(p: &Palette, c: usize, width: Pixels, name: &str) -> Stateful<Div> {
    div()
        .id(("grid-th", c))
        .flex()
        .flex_none()
        .items_center()
        .gap_1()
        .w(width)
        .h_full()
        .px_2()
        .border_r_1()
        .border_color(rgb(p.border))
        .text_xs()
        .text_color(rgb(p.muted))
        .child(div().min_w_0().truncate().child(name.to_string()))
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

pub fn body_row(p: &Palette) -> Div {
    div()
        .flex()
        .h(px(ROW_HEIGHT))
        .text_sm()
        .border_b_1()
        .border_color(rgb(p.border))
}

/// An empty body cell; `id` must be unique within the grid.
pub fn body_cell(p: &Palette, id: usize, width: Pixels) -> Stateful<Div> {
    div()
        .id(("grid-cell", id))
        .flex()
        .flex_none()
        .items_center()
        .w(width)
        .h_full()
        .px_2()
        .border_r_1()
        .border_color(rgb(p.border))
}

/// One-line cell text; NULL is muted.
pub fn cell_value(p: &Palette, value: &Value) -> Div {
    div()
        .min_w_0()
        .truncate()
        .when(*value == Value::Null, |d| d.text_color(rgb(p.muted)))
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
                body_row(p)
                    .hover(|s| s.bg(rgb(p.hover)))
                    .children(row.iter().enumerate().map(|(c, value)| {
                        body_cell(p, r * columns + c, widths[c]).child(cell_value(p, value))
                    }))
                    .into_any_element(),
            )
        })
        .collect()
}

/// `header` above the virtualized `rows`. Both scroll sideways together; a sideways gesture
/// never scrolls the rows vertically, and the reverse.
pub fn frame(
    header: Div,
    rows: UniformList,
    widths: &[Pixels],
    list_scroll: &UniformListScrollHandle,
    h_scroll: &ScrollHandle,
) -> Div {
    let total_width: Pixels = widths.iter().copied().sum();
    let rows = rows.flex_1().track_scroll(list_scroll).map(|mut list| {
        list.style().restrict_scroll_to_axis = Some(true);
        list
    });
    div()
        .relative()
        .size_full()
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
