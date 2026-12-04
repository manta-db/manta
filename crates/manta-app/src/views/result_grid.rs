//! A read-only, virtualized grid of one [`QueryResult`]: the body of a Result tab opened by
//! `manta query --open-tab`, and the `--preview` table on an approval card.

use std::ops::Range;

use gpui_kit::*;
use manta_app::ui::chrome::empty_state;
use manta_app::ui::theme_runtime::palette;
use manta_core::driver::QueryResult;

use crate::views::data_grid::{self, WheelGlide, column_widths};

pub struct ResultGrid {
    result: QueryResult,
    widths: Vec<Pixels>,
    list_scroll: UniformListScrollHandle,
    wheel: WheelGlide,
    h_scroll: ScrollHandle,
}

impl ResultGrid {
    pub fn new(result: QueryResult) -> Self {
        Self {
            widths: column_widths(&result),
            result,
            list_scroll: UniformListScrollHandle::new(),
            wheel: WheelGlide::default(),
            h_scroll: ScrollHandle::new(),
        }
    }
}

impl Render for ResultGrid {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette(cx);
        if self.result.columns.is_empty() {
            return empty_state(p, "No columns").into_any_element();
        }
        let header = data_grid::header_row(
            p,
            self.result.columns.iter().enumerate().map(|(c, column)| {
                data_grid::header_cell(p, c, self.widths[c], column, column.is_primary_key, None)
            }),
        );
        let rows = uniform_list(
            "result-rows",
            self.result.rows.len(),
            cx.processor(|this, range: Range<usize>, window, _cx| {
                data_grid::read_only_rows(
                    p,
                    &this.result,
                    &this.widths,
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
            &self.widths,
            &self.list_scroll,
            &self.h_scroll,
            &self.wheel,
            data_grid::RowNumberGutter::simple(self.result.rows.len()),
            None,
        )
        .into_any_element()
    }
}
