//! Clipboard copy formatters (Cell, TSV, CSV, JSON, SQL INSERT) for Table and Query grids.

use manta_core::connection::EngineKind;
use manta_core::driver::{ColumnInfo, RowInsert, Value};
use manta_drivers::sql_util::{build_insert_sql_in, quote_qualified};

use crate::export::csv::CsvWriter;
use crate::export::json::JsonWriter;
use crate::export::options::{CsvOptions, JsonOptions, SqlOptions};
use crate::export::sql::SqlWriter;
use crate::export::value_text::hex;
use crate::grid::split_object_ref;
use crate::row_ops::DraftRow;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CopyFormat {
    Tsv,
    Csv,
    Json,
    SqlInsert,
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

/// Formats one or more rows for clipboard copy:
/// - `Tsv`: tab-separated; includes a header row when `rows.len() > 1`; tabs/newlines inside
///   values are normalized to spaces so spreadsheet paste keeps column alignment.
/// - `Csv`: RFC 4180 via [`CsvWriter`] (`header: rows.len() > 1`).
/// - `Json`: single object `{...}` when `rows.len() == 1`, JSON array `[{...}, ...]` when `> 1`.
/// - `SqlInsert`: via [`SqlWriter`] targeting `object` quoted for `engine`.
pub fn format_rows(
    format: CopyFormat,
    engine: EngineKind,
    object: &str,
    columns: &[ColumnInfo],
    rows: &[Vec<Value>],
) -> String {
    if rows.is_empty() {
        return String::new();
    }
    match format {
        CopyFormat::Tsv => format_tsv(columns, rows),
        CopyFormat::Csv => {
            let mut w = CsvWriter::new(CsvOptions {
                header: rows.len() > 1,
                ..Default::default()
            });
            let mut out = Vec::new();
            let _ = w.begin(&mut out, columns);
            let _ = w.rows(&mut out, rows);
            let _ = w.finish(&mut out);
            String::from_utf8(out)
                .unwrap_or_default()
                .trim_end_matches('\n')
                .to_string()
        }
        CopyFormat::Json => {
            let opts = if rows.len() == 1 {
                JsonOptions {
                    lines: true,
                    pretty: false,
                }
            } else {
                JsonOptions {
                    lines: false,
                    pretty: true,
                }
            };
            let mut w = JsonWriter::new(opts);
            let mut out = Vec::new();
            let _ = w.begin(&mut out, columns);
            let _ = w.rows(&mut out, rows);
            let _ = w.finish(&mut out);
            String::from_utf8(out)
                .unwrap_or_default()
                .trim_end_matches('\n')
                .to_string()
        }
        CopyFormat::SqlInsert => {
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
            let _ = w.rows(&mut out, rows);
            let _ = w.finish(&mut out);
            String::from_utf8(out)
                .unwrap_or_default()
                .trim_end_matches('\n')
                .to_string()
        }
    }
}

/// Formats a staged [`DraftRow`] for clipboard copy:
/// - `Tsv` / `Csv`: keeps every table column in positional order, writing unset `DEFAULT`
///   cells as empty so pasted columns stay aligned.
/// - `Json`: emits only explicitly set columns (`"{}"` when all columns are `DEFAULT`).
/// - `SqlInsert`: emits `INSERT INTO <target> DEFAULT VALUES;` / `() VALUES ();` when all
///   columns are `DEFAULT`, otherwise only the explicitly set columns.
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
        CopyFormat::Tsv | CopyFormat::Csv => {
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
    }
}

fn format_tsv(columns: &[ColumnInfo], rows: &[Vec<Value>]) -> String {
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
}
