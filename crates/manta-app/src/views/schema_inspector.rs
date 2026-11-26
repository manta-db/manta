//! Schema inspector: columns, indexes, foreign keys and a `CREATE TABLE` reconstructed from the
//! introspected metadata (no driver exposes the original DDL).

use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use manta_app::grid::reconstruct_ddl;
use manta_core::connection::EngineKind;
use manta_core::driver::ObjectSchema;

use crate::theme::{BORDER, SIDEBAR, TEXT_MUTED};

pub fn render(engine: EngineKind, object: &ObjectSchema) -> Stateful<Div> {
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
    let ddl = reconstruct_ddl(engine, object);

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
                .text_color(rgb(TEXT_MUTED))
                .child(format!("{} {}", object.kind, object.name)),
        )
        .child(section(
            "Columns",
            table(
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
            table(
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
            table(
                &[("Name", 240.), ("Columns", 200.), ("References", 300.)],
                foreign_keys,
            ),
        ))
        .child(
            section(
                "DDL",
                div()
                    .p_3()
                    .rounded_md()
                    .bg(rgb(SIDEBAR))
                    .border_1()
                    .border_color(rgb(BORDER))
                    .font_family("monospace")
                    .text_sm()
                    .children(
                        ddl.lines()
                            .map(|line| div().whitespace_nowrap().child(line.to_string())),
                    ),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(TEXT_MUTED))
                    .child("Reconstructed from metadata"),
            ),
        )
}

fn section(title: &'static str, body: impl IntoElement) -> Div {
    div()
        .flex()
        .flex_col()
        .gap_1p5()
        .child(div().text_sm().child(title))
        .child(body)
}

/// Fixed-width text table; an empty one says so.
fn table(headers: &[(&'static str, f32)], rows: Vec<Vec<String>>) -> Div {
    let row = |cells: Vec<String>| {
        div()
            .flex()
            .border_b_1()
            .border_color(rgb(BORDER))
            .children(cells.into_iter().zip(headers).map(|(text, (_, width))| {
                div()
                    .flex_none()
                    .w(px(*width))
                    .px_2()
                    .py_1()
                    .truncate()
                    .child(text)
            }))
    };
    let empty = rows.is_empty();
    div()
        .text_sm()
        .child(
            row(headers.iter().map(|(h, _)| h.to_string()).collect())
                .text_xs()
                .text_color(rgb(TEXT_MUTED)),
        )
        .children(rows.into_iter().map(row))
        .when(empty, |d| {
            d.child(
                div()
                    .px_2()
                    .py_1()
                    .text_color(rgb(TEXT_MUTED))
                    .child("None"),
            )
        })
}
