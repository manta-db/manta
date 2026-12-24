//! Clipboard copy formatters (Cell, TSV, CSV, JSON, Markdown, IN list, SQL INSERT/UPDATE)
//! for Table and Query grids.

use manta_core::connection::EngineKind;
use manta_core::driver::{ColumnInfo, RowInsert, Value};
use manta_drivers::sql_util::{build_insert_sql_in, quote_ident, quote_qualified};

use crate::export::csv::CsvWriter;
use crate::export::json::JsonWriter;
use crate::export::options::{CsvOptions, JsonOptions, SqlOptions};
use crate::export::extra::XmlWriter;
use crate::export::sql::SqlWriter;
use crate::export::value_text::{hex, is_exact_number_type, sql_literal};
use crate::grid::split_object_ref;
use crate::row_ops::DraftRow;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CopyFormat {
    Tsv,
    Csv,
    Json,
    Markdown,
    Xml,
    InList,
    SqlInsert,
    SqlUpdate,
}

/// Formats a single cell for `Copy cell`: raw text, `"NULL"` for SQL NULL, `0x…` hex for bytes.
pub fn format_cell(value: &Value) -> String {
    match value {
        Value::Null => "NULL".into(),
        Value::Bool(b) => b.to_string(),
        Value::Int(i) => i.to_string(),
        Value::Float(f) => f.to_string(),
        Value::Text(t) => t.clone(),
        Value::Bytes(b) => hex(b),
        Value::Json(j) => j.to_string(),
    }
}

/// Formats a slice of values as a parenthesized SQL `IN (...)` literal list, quoting per
/// `engine` dialect and preserving order.
pub fn format_in_list(engine: EngineKind, values: &[&Value]) -> String {
    let parts: Vec<String> = values
        .iter()
        .map(|v| sql_literal(engine, v, false))
        .collect();
    format!("({})", parts.join(", "))
}

/// Formats one or more rows for clipboard copy (delegates to [`format_rows_with_col`] with
/// `focused_col: None`).
pub fn format_rows(
    format: CopyFormat,
    engine: EngineKind,
    object: &str,
    columns: &[ColumnInfo],
    rows: &[Vec<Value>],
) -> String {
    let refs: Vec<&[Value]> = rows.iter().map(Vec::as_slice).collect();
    format_rows_with_col(format, engine, object, columns, &refs, None)
}

/// Formats one or more rows for clipboard copy:
/// - `Tsv`: tab-separated; includes a header row when `rows.len() > 1`; tabs/newlines inside
///   values are normalized to spaces so spreadsheet paste keeps column alignment.
/// - `Csv`: RFC 4180 via [`CsvWriter`] (`header: rows.len() > 1`).
/// - `Json`: single object `{...}` when `rows.len() == 1`, JSON array `[{...}, ...]` when `> 1`.
/// - `Markdown`: GFM table with header, `---` separator, escaped `\|` and `<br>` newlines, and
///   `NULL` for SQL NULL.
/// - `InList`: parenthesized SQL `IN (...)` list over `focused_col.unwrap_or(0)`.
/// - `SqlInsert`: via [`SqlWriter`] targeting `object` quoted for `engine`.
/// - `SqlUpdate`: one `UPDATE` statement per row using primary-key columns in `WHERE` (or a
///   placeholder comment when keyless) and skipping generated columns in `SET`.
pub fn format_rows_with_col(
    format: CopyFormat,
    engine: EngineKind,
    object: &str,
    columns: &[ColumnInfo],
    rows: &[&[Value]],
    focused_col: Option<usize>,
) -> String {
    if rows.is_empty() {
        return String::new();
    }
    match format {
        CopyFormat::Tsv => format_tsv(columns, rows),
        CopyFormat::Csv => {
            let owned = owned_rows(rows);
            let mut w = CsvWriter::new(CsvOptions {
                header: rows.len() > 1,
                ..Default::default()
            });
            let mut out = Vec::new();
            let _ = w.begin(&mut out, columns);
            let _ = w.rows(&mut out, &owned);
            let _ = w.finish(&mut out);
            String::from_utf8(out)
                .unwrap_or_default()
                .trim_end_matches('\n')
                .to_string()
        }
        CopyFormat::Json => {
            let owned = owned_rows(rows);
            let opts = if rows.len() == 1 {
                JsonOptions {
                    lines: true,
                    pretty: false,
                    ..Default::default()
                }
            } else {
                JsonOptions {
                    lines: false,
                    pretty: true,
                    ..Default::default()
                }
            };
            let mut w = JsonWriter::new(opts);
            let mut out = Vec::new();
            let _ = w.begin(&mut out, columns);
            let _ = w.rows(&mut out, &owned);
            let _ = w.finish(&mut out);
            String::from_utf8(out)
                .unwrap_or_default()
                .trim_end_matches('\n')
                .to_string()
        }
        CopyFormat::Markdown => format_markdown(columns, rows),
        CopyFormat::Xml => {
            let owned = owned_rows(rows);
            let mut w = XmlWriter::new();
            let mut out = Vec::new();
            let _ = w.begin(&mut out, columns);
            let _ = w.rows(&mut out, &owned);
            let _ = w.finish(&mut out);
            String::from_utf8(out)
                .unwrap_or_default()
                .trim_end_matches('\n')
                .to_string()
        }
        CopyFormat::InList => {
            let col_idx = focused_col.unwrap_or(0);
            let vals: Vec<&Value> = rows.iter().filter_map(|row| row.get(col_idx)).collect();
            if vals.is_empty() {
                return String::new();
            }
            format_in_list(engine, &vals)
        }
        CopyFormat::SqlInsert => {
            let owned = owned_rows(rows);
            let (schema, name) = split_object_ref(engine, object);
            let qualified = quote_qualified(engine, schema, name);
            let mut w = SqlWriter::new(
                engine,
                qualified,
                SqlOptions {
                    rows_per_insert: 100,
                    create_table: false,
                },
                None,
            );
            let mut out = Vec::new();
            let _ = w.begin(&mut out, columns);
            let _ = w.rows(&mut out, &owned);
            let _ = w.finish(&mut out);
            String::from_utf8(out)
                .unwrap_or_default()
                .trim_end_matches('\n')
                .to_string()
        }
        CopyFormat::SqlUpdate => format_sql_update(engine, object, columns, rows),
    }
}

/// Keeps the `col_idx` columns (in that order) of `columns` and of every row; out-of-range
/// indices are skipped.
pub fn project_columns(
    columns: &[ColumnInfo],
    rows: &[&[Value]],
    col_idx: &[usize],
) -> (Vec<ColumnInfo>, Vec<Vec<Value>>) {
    let cols = col_idx
        .iter()
        .filter_map(|&i| columns.get(i).cloned())
        .collect();
    let rows = rows
        .iter()
        .map(|r| {
            col_idx
                .iter()
                .filter_map(|&i| r.get(i).cloned())
                .collect()
        })
        .collect();
    (cols, rows)
}

/// The column an IN list takes from a range: the focus column when the range covers it,
/// otherwise the range's first column.
pub fn range_in_col(range_cols: &[usize], focused_col: Option<usize>) -> Option<usize> {
    focused_col
        .filter(|c| range_cols.contains(c))
        .or_else(|| range_cols.first().copied())
}

/// Formats a rectangular range selection: `range_cols` (data column indices in display order)
/// over `rows`. SQL INSERT/UPDATE keep full rows, IN list uses [`range_in_col`], every
/// other format is projected onto the range columns.
pub fn format_selection(
    format: CopyFormat,
    engine: EngineKind,
    object: &str,
    columns: &[ColumnInfo],
    rows: &[&[Value]],
    range_cols: &[usize],
    focused_col: Option<usize>,
) -> String {
    match format {
        CopyFormat::SqlInsert | CopyFormat::SqlUpdate => {
            format_rows_with_col(format, engine, object, columns, rows, focused_col)
        }
        CopyFormat::InList => {
            let col = range_in_col(range_cols, focused_col).or(focused_col);
            format_rows_with_col(format, engine, object, columns, rows, col)
        }
        _ => {
            let (pcols, prows) = project_columns(columns, rows, range_cols);
            let refs: Vec<&[Value]> = prows.iter().map(Vec::as_slice).collect();
            format_rows_with_col(format, engine, object, &pcols, &refs, None)
        }
    }
}

/// How a query result is shown: the grid, or the whole result as read-only text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ResultTextMode {
    #[default]
    Grid,
    Json,
    Csv,
    Xml,
}

/// Whole result as text over `visible_order` columns. Json: pretty array of objects (also for
/// 1 row), JSON-typed values nested and indented. Csv: header always. Xml: [`XmlWriter`].
/// Grid → empty string.
pub fn render_result_text(
    mode: ResultTextMode,
    columns: &[ColumnInfo],
    rows: &[Vec<Value>],
    visible_order: &[usize],
) -> String {
    let refs: Vec<&[Value]> = rows.iter().map(Vec::as_slice).collect();
    let (cols, rows) = project_columns(columns, &refs, visible_order);
    let mut out = Vec::new();
    match mode {
        ResultTextMode::Grid => return String::new(),
        ResultTextMode::Csv => {
            let mut w = CsvWriter::new(CsvOptions {
                header: true,
                ..Default::default()
            });
            let _ = w.begin(&mut out, &cols);
            let _ = w.rows(&mut out, &rows);
            let _ = w.finish(&mut out);
        }
        ResultTextMode::Json => {
            // Compact output keeps column key order and exact digits; re-indent it whole so
            // nested JSON values read as a tree.
            let mut w = JsonWriter::new(JsonOptions {
                lines: false,
                pretty: false,
                ..Default::default()
            });
            let _ = w.begin(&mut out, &cols);
            let _ = w.rows(&mut out, &rows);
            let _ = w.finish(&mut out);
            return pretty_json(&String::from_utf8(out).unwrap_or_default());
        }
        ResultTextMode::Xml => {
            let mut w = XmlWriter::new();
            let _ = w.begin(&mut out, &cols);
            let _ = w.rows(&mut out, &rows);
            let _ = w.finish(&mut out);
        }
    }
    String::from_utf8(out).unwrap_or_default()
}

/// Indents compact JSON (two spaces per level); empty `{}` / `[]` stay on one line.
fn pretty_json(compact: &str) -> String {
    fn newline(out: &mut String, depth: usize) {
        out.push('\n');
        out.push_str(&"  ".repeat(depth));
    }
    let mut out = String::with_capacity(compact.len() * 2);
    let mut depth = 0usize;
    let mut chars = compact.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                out.push('"');
                while let Some(c) = chars.next() {
                    out.push(c);
                    match c {
                        '\\' => out.extend(chars.next()),
                        '"' => break,
                        _ => {}
                    }
                }
            }
            '{' | '[' => {
                out.push(c);
                let close = if c == '{' { '}' } else { ']' };
                if chars.peek() == Some(&close) {
                    out.extend(chars.next());
                } else {
                    depth += 1;
                    newline(&mut out, depth);
                }
            }
            '}' | ']' => {
                depth = depth.saturating_sub(1);
                newline(&mut out, depth);
                out.push(c);
            }
            ',' => {
                out.push(',');
                newline(&mut out, depth);
            }
            ':' => out.push_str(": "),
            c if c.is_whitespace() => {}
            c => out.push(c),
        }
    }
    out
}

fn owned_rows(rows: &[&[Value]]) -> Vec<Vec<Value>> {
    rows.iter().map(|r| r.to_vec()).collect()
}

/// Formats a staged [`DraftRow`] for clipboard copy:
/// - `Tsv` / `Csv` / `Markdown` / `InList`: keeps every table column in positional order,
///   writing unset `DEFAULT` cells as `Value::Null` (empty in TSV/CSV, `NULL` in Markdown/IN).
/// - `Json`: emits only explicitly set columns (`"{}"` when all columns are `DEFAULT`).
/// - `SqlInsert`: emits `INSERT INTO <target> DEFAULT VALUES;` / `() VALUES ();` when all
///   columns are `DEFAULT`, otherwise only the explicitly set columns.
/// - `SqlUpdate`: emits `UPDATE` over explicitly set columns (or a placeholder `SET`/`WHERE`
///   template when all columns are `DEFAULT`).
pub fn format_draft_row(
    format: CopyFormat,
    engine: EngineKind,
    object: &str,
    columns: &[ColumnInfo],
    draft: &DraftRow,
) -> String {
    let find_val = |col_name: &str| {
        draft
            .values
            .iter()
            .find(|(c, _)| c == col_name)
            .map(|(_, v)| v)
    };
    match format {
        CopyFormat::Tsv
        | CopyFormat::Csv
        | CopyFormat::Markdown
        | CopyFormat::Xml
        | CopyFormat::InList => {
            let row: Vec<Value> = columns
                .iter()
                .map(|c| find_val(&c.name).cloned().unwrap_or(Value::Null))
                .collect();
            format_rows(format, engine, object, columns, std::slice::from_ref(&row))
        }
        CopyFormat::Json => {
            let (set_cols, set_vals): (Vec<ColumnInfo>, Vec<Value>) = columns
                .iter()
                .filter_map(|c| Some((c.clone(), find_val(&c.name)?.clone())))
                .unzip();
            if set_cols.is_empty() {
                return "{}".into();
            }
            format_rows(
                CopyFormat::Json,
                engine,
                object,
                &set_cols,
                std::slice::from_ref(&set_vals),
            )
        }
        CopyFormat::SqlInsert => {
            let (set_cols, set_vals): (Vec<ColumnInfo>, Vec<Value>) = columns
                .iter()
                .filter_map(|c| Some((c.clone(), find_val(&c.name)?.clone())))
                .unzip();
            if set_cols.is_empty() {
                let (schema, name) = split_object_ref(engine, object);
                let sql = build_insert_sql_in(engine, schema, name, &RowInsert { values: vec![] });
                return format!("{sql};");
            }
            format_rows(
                CopyFormat::SqlInsert,
                engine,
                object,
                &set_cols,
                std::slice::from_ref(&set_vals),
            )
        }
        CopyFormat::SqlUpdate => {
            let (set_cols, set_vals): (Vec<ColumnInfo>, Vec<Value>) = columns
                .iter()
                .filter_map(|c| Some((c.clone(), find_val(&c.name)?.clone())))
                .unzip();
            if set_cols.is_empty() {
                let (schema, name) = split_object_ref(engine, object);
                let target = quote_qualified(engine, schema, name);
                return format!(
                    "UPDATE {target} SET /* add assignments */ WHERE /* add condition */;"
                );
            }
            format_rows(
                CopyFormat::SqlUpdate,
                engine,
                object,
                &set_cols,
                std::slice::from_ref(&set_vals),
            )
        }
    }
}

fn format_tsv(columns: &[ColumnInfo], rows: &[&[Value]]) -> String {
    let mut lines = Vec::with_capacity(rows.len() + usize::from(rows.len() > 1));
    if rows.len() > 1 {
        let header: Vec<String> = columns.iter().map(|c| sanitize_tsv(&c.name)).collect();
        lines.push(header.join("\t"));
    }
    for row in rows {
        let cells: Vec<String> = row.iter().map(tsv_cell).collect();
        lines.push(cells.join("\t"));
    }
    lines.join("\n")
}

fn format_markdown(columns: &[ColumnInfo], rows: &[&[Value]]) -> String {
    if columns.is_empty() {
        return String::new();
    }
    let mut lines = Vec::with_capacity(rows.len() + 2);
    let header: Vec<String> = columns.iter().map(|c| escape_markdown(&c.name)).collect();
    lines.push(format!("| {} |", header.join(" | ")));
    let sep: Vec<&str> = vec!["---"; columns.len()];
    lines.push(format!("| {} |", sep.join(" | ")));
    for row in rows {
        let cells: Vec<String> = (0..columns.len())
            .map(|i| {
                row.get(i)
                    .map(|v| escape_markdown(&format_cell(v)))
                    .unwrap_or_default()
            })
            .collect();
        lines.push(format!("| {} |", cells.join(" | ")));
    }
    lines.join("\n")
}

fn escape_markdown(s: &str) -> String {
    s.replace('|', "\\|")
        .replace("\r\n", "<br>")
        .replace(['\n', '\r'], "<br>")
}

fn format_sql_update(
    engine: EngineKind,
    object: &str,
    columns: &[ColumnInfo],
    rows: &[&[Value]],
) -> String {
    if columns.is_empty() {
        return String::new();
    }
    let (schema, name) = split_object_ref(engine, object);
    let target = quote_qualified(engine, schema, name);
    let exact: Vec<bool> = columns
        .iter()
        .map(|c| is_exact_number_type(&c.data_type))
        .collect();
    let has_non_pk_set = columns.iter().any(|c| !c.is_primary_key && !c.is_generated);

    let mut stmts = Vec::with_capacity(rows.len());
    for row in rows {
        let mut set_parts = Vec::new();
        let mut where_parts = Vec::new();
        for (i, col) in columns.iter().enumerate() {
            let Some(val) = row.get(i) else {
                continue;
            };
            let ident = quote_ident(engine, &col.name);
            let lit = sql_literal(engine, val, exact[i]);
            if col.is_primary_key {
                if matches!(val, Value::Null) {
                    where_parts.push(format!("{ident} IS NULL"));
                } else {
                    where_parts.push(format!("{ident} = {lit}"));
                }
            }
            if !col.is_generated && (!col.is_primary_key || !has_non_pk_set) {
                set_parts.push(format!("{ident} = {lit}"));
            }
        }
        if set_parts.is_empty() {
            continue;
        }
        let where_clause = if where_parts.is_empty() {
            "/* add condition */".to_string()
        } else {
            where_parts.join(" AND ")
        };
        stmts.push(format!(
            "UPDATE {target} SET {} WHERE {where_clause};",
            set_parts.join(", ")
        ));
    }
    stmts.join("\n")
}

fn tsv_cell(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::Bool(b) => b.to_string(),
        Value::Int(i) => i.to_string(),
        Value::Float(f) => f.to_string(),
        Value::Text(t) => sanitize_tsv(t),
        Value::Bytes(b) => hex(b),
        Value::Json(j) => sanitize_tsv(&j.to_string()),
    }
}

fn sanitize_tsv(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                out.push(' ');
            }
            '\n' | '\t' => out.push(' '),
            other => out.push(other),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn col(name: &str, data_type: &str) -> ColumnInfo {
        ColumnInfo {
            name: name.into(),
            data_type: data_type.into(),
            nullable: true,
            is_primary_key: false,
            default_value: None,
            is_auto_generated: false,
            origin: None,
            is_generated: false,
            on_update_expr: None,
            enum_values: Vec::new(),
        }
    }

    #[test]
    fn project_columns_keeps_order() {
        let cols = vec![col("a", "int"), col("b", "int"), col("c", "int")];
        let r1 = vec![Value::Int(1), Value::Int(2), Value::Int(3)];
        let (pc, pr) = project_columns(&cols, &[&r1], &[2, 0]);
        assert_eq!(
            pc.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(),
            ["c", "a"]
        );
        assert_eq!(pr, vec![vec![Value::Int(3), Value::Int(1)]]);
    }

    #[test]
    fn format_selection_projects_except_sql_and_in() {
        let cols = vec![col("a", "int"), col("b", "int"), col("c", "int")];
        let r1 = vec![Value::Int(1), Value::Int(2), Value::Int(3)];
        let r2 = vec![Value::Int(4), Value::Int(5), Value::Int(6)];
        let rows: Vec<&[Value]> = vec![&r1, &r2];
        let e = EngineKind::Sqlite;
        let tsv = format_selection(CopyFormat::Tsv, e, "t", &cols, &rows, &[2, 0], None);
        assert_eq!(tsv, "c\ta\n3\t1\n6\t4");
        let ins = format_selection(CopyFormat::SqlInsert, e, "t", &cols, &rows, &[2], None);
        assert!(ins.contains("\"a\"") && ins.contains("\"c\""), "{ins}");
        let inl = format_selection(CopyFormat::InList, e, "t", &cols, &rows, &[1, 2], None);
        assert_eq!(inl, "(2, 5)");
        // Focus inside the range wins; focus outside falls back to the first range column.
        let foc = format_selection(CopyFormat::InList, e, "t", &cols, &rows, &[0, 1, 2], Some(2));
        assert_eq!(foc, "(3, 6)");
        let out = format_selection(CopyFormat::InList, e, "t", &cols, &rows, &[1, 2], Some(0));
        assert_eq!(out, "(2, 5)");
    }

    #[test]
    fn text_view_json_nests_and_respects_order() {
        let cols = vec![col("id", "int"), col("meta", "json")];
        let rows = vec![vec![Value::Int(1), Value::Json(serde_json::json!({"a": [1]}))]];
        let out = render_result_text(ResultTextMode::Json, &cols, &rows, &[1, 0]);
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v, serde_json::json!([{"meta": {"a": [1]}, "id": 1}]));
        assert!(out.find("\"meta\"").unwrap() < out.find("\"id\"").unwrap());
        assert!(out.contains('\n')); // pretty
    }

    #[test]
    fn text_view_json_pretty_prints_nested_values() {
        let cols = vec![col("meta", "json"), col("s", "text")];
        let rows = vec![vec![
            Value::Json(serde_json::json!({"a": {"b": [1, 2]}, "e": {}})),
            Value::Text("x{,\"]".into()),
        ]];
        let out = render_result_text(ResultTextMode::Json, &cols, &rows, &[0, 1]);
        let expected = "[\n  {\n    \"meta\": {\n      \"a\": {\n        \"b\": [\n          1,\n          2\n        ]\n      },\n      \"e\": {}\n    },\n    \"s\": \"x{,\\\"]\"\n  }\n]";
        assert_eq!(out, expected);
    }

    #[test]
    fn text_view_empty_result() {
        let cols = vec![col("id", "int")];
        assert_eq!(render_result_text(ResultTextMode::Json, &cols, &[], &[0]).trim(), "[]");
        assert_eq!(render_result_text(ResultTextMode::Csv, &cols, &[], &[0]).trim(), "id");
        let xml = render_result_text(ResultTextMode::Xml, &cols, &[], &[0]);
        assert!(xml.contains("<rows") && !xml.contains("<row>"), "{xml}");
        assert_eq!(render_result_text(ResultTextMode::Grid, &cols, &[], &[0]), "");
    }

    #[test]
    fn text_view_csv_hides_hidden_columns() {
        let cols = vec![col("a", "int"), col("b", "int")];
        let rows = vec![vec![Value::Int(1), Value::Int(2)]];
        assert_eq!(render_result_text(ResultTextMode::Csv, &cols, &rows, &[1]).trim(), "b\n2");
    }

    #[test]
    fn xml_copy_uses_export_shape() {
        let cols = vec![col("name", "text"), col("note", "text")];
        let r = vec![Value::Text("An".into()), Value::Null];
        let out = format_rows(CopyFormat::Xml, EngineKind::Sqlite, "t", &cols, &[r]);
        assert!(out.contains("<rows>") && out.contains("<name>An</name>"), "{out}");
        assert!(out.contains("<note nil=\"true\"/>"), "{out}");
    }

    #[test]
    fn format_cell_handles_text_int_null_bytes_json() {
        assert_eq!(format_cell(&Value::Text("hello".into())), "hello");
        assert_eq!(format_cell(&Value::Int(42)), "42");
        assert_eq!(format_cell(&Value::Float(1.5)), "1.5");
        assert_eq!(format_cell(&Value::Bool(true)), "true");
        assert_eq!(format_cell(&Value::Null), "NULL");
        assert_eq!(format_cell(&Value::Bytes(vec![0xde, 0xad])), "0xdead");
        assert_eq!(
            format_cell(&Value::Json(serde_json::json!({"a": 1}))),
            "{\"a\":1}"
        );
    }

    #[test]
    fn format_tsv_single_row_has_no_header_multi_row_has_header() {
        let cols = vec![col("id", "int4"), col("note", "text")];
        let r1 = vec![Value::Int(1), Value::Text("a\tb\nc".into())];
        let r2 = vec![Value::Int(2), Value::Null];

        let single = format_rows(
            CopyFormat::Tsv,
            EngineKind::Sqlite,
            "notes",
            &cols,
            std::slice::from_ref(&r1),
        );
        assert_eq!(single, "1\ta b c");

        let multi = format_rows(
            CopyFormat::Tsv,
            EngineKind::Sqlite,
            "notes",
            &cols,
            &[r1, r2],
        );
        assert_eq!(multi, "id\tnote\n1\ta b c\n2\t");
    }

    #[test]
    fn format_csv_quotes_commas_and_quotes() {
        let cols = vec![col("id", "int4"), col("note", "text")];
        let r1 = vec![Value::Int(1), Value::Text("a, \"b\"".into())];
        let r2 = vec![Value::Int(2), Value::Null];

        let single = format_rows(
            CopyFormat::Csv,
            EngineKind::Sqlite,
            "notes",
            &cols,
            std::slice::from_ref(&r1),
        );
        assert_eq!(single, "1,\"a, \"\"b\"\"\"");

        let multi = format_rows(
            CopyFormat::Csv,
            EngineKind::Sqlite,
            "notes",
            &cols,
            &[r1, r2],
        );
        assert_eq!(multi, "id,note\n1,\"a, \"\"b\"\"\"\n2,");
    }

    #[test]
    fn format_json_single_object_vs_array() {
        let cols = vec![col("id", "int4"), col("name", "text")];
        let r1 = vec![Value::Int(1), Value::Text("Ada".into())];
        let r2 = vec![Value::Int(2), Value::Null];

        let single = format_rows(
            CopyFormat::Json,
            EngineKind::Postgres,
            "users",
            &cols,
            std::slice::from_ref(&r1),
        );
        let parsed: serde_json::Value = serde_json::from_str(&single).unwrap();
        assert!(parsed.is_object(), "{single}");
        assert_eq!(parsed, serde_json::json!({"id": 1, "name": "Ada"}));

        let multi = format_rows(
            CopyFormat::Json,
            EngineKind::Postgres,
            "users",
            &cols,
            &[r1, r2],
        );
        let parsed: serde_json::Value = serde_json::from_str(&multi).unwrap();
        assert!(parsed.is_array(), "{multi}");
        assert_eq!(
            parsed,
            serde_json::json!([{"id": 1, "name": "Ada"}, {"id": 2, "name": null}])
        );
    }

    #[test]
    fn format_sql_insert_quotes_identifiers_per_engine() {
        let cols = vec![
            col("id", "int4"),
            col("code", "text"),
            col("total", "numeric(10,2)"),
        ];
        let rows = vec![vec![
            Value::Int(1),
            Value::Text("00123".into()),
            Value::Text("49.90".into()),
        ]];

        let pg = format_rows(
            CopyFormat::SqlInsert,
            EngineKind::Postgres,
            "public.orders",
            &cols,
            &rows,
        );
        assert!(
            pg.starts_with(
                "INSERT INTO \"public\".\"orders\" (\"id\", \"code\", \"total\") VALUES"
            ),
            "{pg}"
        );
        assert!(pg.contains("(1, '00123', 49.90)"), "{pg}");

        let my = format_rows(
            CopyFormat::SqlInsert,
            EngineKind::MySql,
            "orders",
            &cols,
            &rows,
        );
        assert!(
            my.starts_with("INSERT INTO `orders` (`id`, `code`, `total`) VALUES"),
            "{my}"
        );
        assert!(my.contains("(1, '00123', 49.90)"), "{my}");
    }

    #[test]
    fn format_draft_row_preserves_columns_for_tsv_csv_and_omits_defaults_for_json_sql() {
        use crate::row_ops::DraftRow;

        let cols = vec![
            col("id", "int4"),
            col("email", "text"),
            col("name", "text"),
            col("role", "text"),
        ];

        // Partially filled draft: only `name` is set.
        let partial = DraftRow {
            id: 1,
            values: vec![("name".into(), Value::Text("Ada".into()))],
        };
        assert_eq!(
            format_draft_row(
                CopyFormat::Tsv,
                EngineKind::Postgres,
                "public.users",
                &cols,
                &partial
            ),
            "\t\tAda\t"
        );
        assert_eq!(
            format_draft_row(
                CopyFormat::Csv,
                EngineKind::Postgres,
                "public.users",
                &cols,
                &partial
            ),
            ",,Ada,"
        );
        assert_eq!(
            format_draft_row(
                CopyFormat::Json,
                EngineKind::Postgres,
                "public.users",
                &cols,
                &partial
            ),
            r#"{"name":"Ada"}"#
        );
        assert_eq!(
            format_draft_row(
                CopyFormat::SqlInsert,
                EngineKind::Postgres,
                "public.users",
                &cols,
                &partial
            ),
            "INSERT INTO \"public\".\"users\" (\"name\") VALUES\n  ('Ada');"
        );

        // Completely empty draft (all DEFAULT).
        let empty = DraftRow {
            id: 2,
            values: vec![],
        };
        assert_eq!(
            format_draft_row(
                CopyFormat::Tsv,
                EngineKind::Postgres,
                "public.users",
                &cols,
                &empty
            ),
            "\t\t\t"
        );
        assert_eq!(
            format_draft_row(
                CopyFormat::Csv,
                EngineKind::Postgres,
                "public.users",
                &cols,
                &empty
            ),
            ",,,"
        );
        assert_eq!(
            format_draft_row(
                CopyFormat::Json,
                EngineKind::Postgres,
                "public.users",
                &cols,
                &empty
            ),
            "{}"
        );
        assert_eq!(
            format_draft_row(
                CopyFormat::SqlInsert,
                EngineKind::Postgres,
                "public.users",
                &cols,
                &empty
            ),
            "INSERT INTO \"public\".\"users\" DEFAULT VALUES;"
        );
        assert_eq!(
            format_draft_row(
                CopyFormat::SqlInsert,
                EngineKind::MySql,
                "users",
                &cols,
                &empty
            ),
            "INSERT INTO `users` () VALUES ();"
        );
    }

    #[test]
    fn format_markdown_escapes_pipes_and_newlines() {
        let cols = vec![col("id", "int4"), col("note", "text")];
        let r1 = vec![Value::Int(1), Value::Text("a|b\nc".into())];
        let r2 = vec![Value::Int(2), Value::Null];

        let md = format_rows(
            CopyFormat::Markdown,
            EngineKind::Postgres,
            "notes",
            &cols,
            &[r1, r2],
        );
        assert_eq!(
            md,
            "| id | note |\n| --- | --- |\n| 1 | a\\|b<br>c |\n| 2 | NULL |"
        );
    }

    #[test]
    fn format_in_list_quotes_per_dialect_and_preserves_order() {
        assert_eq!(
            format_in_list(
                EngineKind::Postgres,
                &[&Value::Text("a'b".into()), &Value::Null, &Value::Int(7)],
            ),
            "('a''b', NULL, 7)"
        );
        assert_eq!(
            format_in_list(
                EngineKind::MySql,
                &[&Value::Text("a\\b'c".into()), &Value::Bool(true)],
            ),
            "('a\\\\b''c', TRUE)"
        );
    }

    #[test]
    fn format_sql_update_uses_pk_skips_generated_and_falls_back_when_keyless() {
        let mut id = col("id", "int4");
        id.is_primary_key = true;
        let name = col("name", "text");
        let mut full_name = col("full_name", "text");
        full_name.is_generated = true;

        let cols = vec![id, name.clone(), full_name];
        let row = vec![
            Value::Int(1),
            Value::Text("Ada".into()),
            Value::Text("Ada Lovelace".into()),
        ];

        let keyed = format_rows(
            CopyFormat::SqlUpdate,
            EngineKind::Postgres,
            "public.users",
            &cols,
            std::slice::from_ref(&row),
        );
        assert_eq!(
            keyed,
            "UPDATE \"public\".\"users\" SET \"name\" = 'Ada' WHERE \"id\" = 1;"
        );

        let keyless_cols = vec![name];
        let keyless_row = vec![Value::Text("Ada".into())];
        let keyless = format_rows(
            CopyFormat::SqlUpdate,
            EngineKind::Postgres,
            "results",
            &keyless_cols,
            &[keyless_row],
        );
        assert_eq!(
            keyless,
            "UPDATE \"results\" SET \"name\" = 'Ada' WHERE /* add condition */;"
        );
    }

    #[test]
    fn format_rows_with_col_in_list_uses_focused_col_and_draft_formats_extended() {
        use crate::row_ops::DraftRow;

        let cols = vec![col("id", "int4"), col("name", "text")];
        let r1 = vec![Value::Int(1), Value::Text("Ada".into())];
        let r2 = vec![Value::Int(2), Value::Null];
        let refs: Vec<&[Value]> = vec![&r1, &r2];

        assert_eq!(
            format_rows_with_col(
                CopyFormat::InList,
                EngineKind::Postgres,
                "users",
                &cols,
                &refs,
                Some(1),
            ),
            "('Ada', NULL)"
        );

        let partial = DraftRow {
            id: 1,
            values: vec![("name".into(), Value::Text("Ada".into()))],
        };
        assert_eq!(
            format_draft_row(
                CopyFormat::Markdown,
                EngineKind::Postgres,
                "users",
                &cols,
                &partial,
            ),
            "| id | name |\n| --- | --- |\n| NULL | Ada |"
        );
        assert_eq!(
            format_draft_row(
                CopyFormat::SqlUpdate,
                EngineKind::Postgres,
                "public.users",
                &cols,
                &partial,
            ),
            "UPDATE \"public\".\"users\" SET \"name\" = 'Ada' WHERE /* add condition */;"
        );
        let empty = DraftRow {
            id: 2,
            values: vec![],
        };
        assert_eq!(
            format_draft_row(
                CopyFormat::SqlUpdate,
                EngineKind::MySql,
                "users",
                &cols,
                &empty,
            ),
            "UPDATE `users` SET /* add assignments */ WHERE /* add condition */;"
        );
    }
}
