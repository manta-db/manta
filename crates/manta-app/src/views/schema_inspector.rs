//! Schema inspector: columns, indexes, foreign keys and a `CREATE TABLE` reconstructed from the
//! introspected metadata (no driver exposes the original DDL). Tables share the data grid's
//! look (`thead` header, zebra rows, mono cells); the DDL is highlighted like the SQL editor.

use gpui_kit::component::highlighter::SyntaxHighlighter;
use gpui_kit::component::{ActiveTheme as _, Rope};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use manta_app::grid::{reconstruct_ddl, row_is_zebra};
use manta_app::ui::components::section_label;
use manta_app::ui::theme_runtime::{mono_font, palette};
use manta_app::ui::tokens::Palette;
use manta_core::connection::EngineKind;
use manta_core::driver::ObjectSchema;

use crate::views::data_grid::MONO_SIZE;

pub fn render(cx: &App, engine: EngineKind, object: &ObjectSchema) -> Stateful<Div> {
    let p = palette(cx);
    let yes = |b: bool| if b { "yes" } else { "" }.to_string();
    let columns = object
        .columns
        .iter()
        .map(|c| {
            vec![
                c.name.clone(),
                c.data_type.clone(),
                yes(c.nullable),
                c.default_value.clone().unwrap_or_default(),
                yes(c.is_primary_key),
            ]
        })
        .collect();
    let indexes = object
        .indexes
        .iter()
        .map(|i| {
            vec![
                i.name.clone(),
                i.columns.join(", "),
                yes(i.is_unique),
                yes(i.is_primary),
            ]
        })
        .collect();
    let foreign_keys = object
        .foreign_keys
        .iter()
        .map(|f| {
            vec![
                f.name.clone().unwrap_or_default(),
                f.columns.join(", "),
                format!(
                    "{} ({})",
                    f.referenced_table,
                    f.referenced_columns.join(", ")
                ),
            ]
        })
        .collect();
    let ddl = highlighted_sql(reconstruct_ddl(engine, object), cx);

    div()
        .id("schema-inspector")
        .size_full()
        .overflow_y_scroll()
        .px_4()
        .py_3()
        .flex()
        .flex_col()
        .gap_4()
        .child(
            div()
                .text_sm()
                .text_color(rgb(p.muted))
                .child(format!("{} {}", object.kind, object.name)),
        )
        .child(section(
            "Columns",
            Some(object.columns.len()),
            cx,
            table(
                p,
                mono_font(cx),
                &[
                    ("Name", 200.),
                    ("Type", 180.),
                    ("Nullable", 80.),
                    ("Default", 200.),
                    ("Primary key", 90.),
                ],
                columns,
            ),
        ))
        .child(section(
            "Indexes",
            Some(object.indexes.len()),
            cx,
            table(
                p,
                mono_font(cx),
                &[
                    ("Name", 240.),
                    ("Columns", 260.),
                    ("Unique", 70.),
                    ("Primary", 70.),
                ],
                indexes,
            ),
        ))
        .child(section(
            "Foreign keys",
            Some(object.foreign_keys.len()),
            cx,
            table(
                p,
                mono_font(cx),
                &[("Name", 240.), ("Columns", 200.), ("References", 300.)],
                foreign_keys,
            ),
        ))
        .child(
            section(
                "DDL",
                None,
                cx,
                div()
                    .id("schema-ddl")
                    .p_3()
                    .rounded(px(7.))
                    .bg(rgb(p.bg))
                    .border_1()
                    .border_color(rgb(p.border))
                    .overflow_x_scroll()
                    .font_family(mono_font(cx))
                    .text_size(px(MONO_SIZE))
                    .text_color(rgb(p.text))
                    .child(div().whitespace_nowrap().child(ddl)),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(p.muted))
                    .child("Reconstructed from metadata"),
            ),
        )
}

fn section(title: &str, count: Option<usize>, cx: &App, body: impl IntoElement) -> Div {
    div()
        .flex()
        .flex_col()
        .gap_1p5()
        .child(section_label(title, count, cx))
        .child(body)
}

/// `sql` with the SQL editor's syntax colours.
pub(crate) fn highlighted_sql(sql: String, cx: &App) -> StyledText {
    let mut highlighter = SyntaxHighlighter::new("sql");
    highlighter.update(None, &Rope::from(sql.as_str()), None);
    let styles = highlighter.styles(&(0..sql.len()), &*cx.theme().highlight_theme);
    StyledText::new(sql).with_highlights(styles)
}

/// Fixed-width table in the data grid's style; an empty one says so.
fn table(
    p: &Palette,
    mono: SharedString,
    headers: &[(&'static str, f32)],
    rows: Vec<Vec<String>>,
) -> Div {
    let row = |cells: Vec<String>| {
        div()
            .flex()
            .border_b_1()
            .border_color(rgb(p.grid_line))
            .children(cells.into_iter().zip(headers).map(|(text, (_, width))| {
                div()
                    .flex_none()
                    .w(px(*width))
                    .px_2p5()
                    .py_1()
                    .border_r_1()
                    .border_color(rgb(p.grid_line))
                    .truncate()
                    .child(text)
            }))
    };
    let empty = rows.is_empty();
    div()
        .flex()
        .flex_col()
        .min_w_0()
        .rounded(px(7.))
        .border_1()
        .border_color(rgb(p.border))
        .overflow_hidden()
        .text_color(rgb(p.text))
        .child(
            row(headers.iter().map(|(h, _)| h.to_string()).collect())
                .bg(rgb(p.thead))
                .border_color(rgb(p.border))
                .text_xs()
                .font_weight(FontWeight::MEDIUM),
        )
        .child(
            div().font_family(mono).text_size(px(MONO_SIZE)).children(
                rows.into_iter()
                    .enumerate()
                    .map(|(i, cells)| row(cells).when(row_is_zebra(i), |d| d.bg(rgb(p.zebra)))),
            ),
        )
        .when(empty, |d| {
            d.child(
                div()
                    .px_2p5()
                    .py_1()
                    .text_sm()
                    .text_color(rgb(p.muted))
                    .child("None"),
            )
        })
}
