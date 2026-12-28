//! Format-dispatching writer and the sample preview.

use crate::i18n::tr;
use std::io::{self, Write};

use manta_core::driver::{ColumnInfo, Value};

use super::csv::CsvWriter;
use super::extra::{HtmlWriter, MarkdownWriter, ParquetWriter, XlsxWriter, XmlWriter};
use super::json::JsonWriter;
use super::sql::SqlWriter;

pub enum RowWriter {
    Csv(CsvWriter),
    Json(JsonWriter),
    Sql(SqlWriter),
    Xlsx(XlsxWriter),
    Markdown(MarkdownWriter),
    Html(HtmlWriter),
    Xml(XmlWriter),
    Parquet(ParquetWriter),
}

impl RowWriter {
    pub fn begin(&mut self, w: &mut dyn Write, columns: &[ColumnInfo]) -> io::Result<()> {
        match self {
            Self::Csv(x) => x.begin(w, columns),
            Self::Json(x) => x.begin(w, columns),
            Self::Sql(x) => x.begin(w, columns),
            Self::Xlsx(x) => x.begin(w, columns),
            Self::Markdown(x) => x.begin(w, columns),
            Self::Html(x) => x.begin(w, columns),
            Self::Xml(x) => x.begin(w, columns),
            Self::Parquet(x) => x.begin(w, columns),
        }
    }

    pub fn rows(&mut self, w: &mut dyn Write, rows: &[Vec<Value>]) -> io::Result<()> {
        match self {
            Self::Csv(x) => x.rows(w, rows),
            Self::Json(x) => x.rows(w, rows),
            Self::Sql(x) => x.rows(w, rows),
            Self::Xlsx(x) => x.rows(w, rows),
            Self::Markdown(x) => x.rows(w, rows),
            Self::Html(x) => x.rows(w, rows),
            Self::Xml(x) => x.rows(w, rows),
            Self::Parquet(x) => x.rows(w, rows),
        }
    }

    pub fn finish(&mut self, w: &mut dyn Write) -> io::Result<()> {
        match self {
            Self::Csv(x) => x.finish(w),
            Self::Json(x) => x.finish(w),
            Self::Sql(x) => x.finish(w),
            Self::Xlsx(x) => x.finish(w),
            Self::Markdown(x) => x.finish(w),
            Self::Html(x) => x.finish(w),
            Self::Xml(x) => x.finish(w),
            Self::Parquet(x) => x.finish(w),
        }
    }
}

/// Longest preview line, in characters; a longer one is cut and ends in `…`.
pub const PREVIEW_LINE_CHARS: usize = 300;

/// Renders the first 3 rows through `writer`, each line cut at PREVIEW_LINE_CHARS (a large
/// value would otherwise be laid out whole on every render). For binary `.xlsx` exports,
/// renders a human-readable tabular summary of the `Data` worksheet instead of raw ZIP bytes.
pub fn preview(mut writer: RowWriter, columns: &[ColumnInfo], rows: &[Vec<Value>]) -> String {
    if matches!(writer, RowWriter::Xlsx(_)) {
        let body = preview(RowWriter::Markdown(MarkdownWriter), columns, rows);
        return format!("{}\n{body}", tr("Excel workbook (.xlsx) · sheet \"Data\""));
    }
    if matches!(writer, RowWriter::Parquet(_)) {
        let body = preview(RowWriter::Markdown(MarkdownWriter), columns, rows);
        return format!("Apache Parquet (.parquet)\n{body}");
    }
    let mut out = Vec::new();
    let sample = &rows[..rows.len().min(3)];
    // Writing into a Vec cannot fail.
    let _ = writer
        .begin(&mut out, columns)
        .and_then(|_| writer.rows(&mut out, sample))
        .and_then(|_| writer.finish(&mut out));
    let text = String::from_utf8_lossy(&out);
    let mut capped = String::new();
    for line in text.split_inclusive('\n') {
        let (body, end) = line.strip_suffix('\n').map_or((line, ""), |b| (b, "\n"));
        match body.char_indices().nth(PREVIEW_LINE_CHARS) {
            Some((cut, _)) => {
                capped.push_str(&body[..cut]);
                capped.push('…');
            }
            None => capped.push_str(body),
        }
        capped.push_str(end);
    }
    capped
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::export::options::CsvOptions;

    #[test]
    fn preview_limits_rows() {
        let cols = vec![ColumnInfo {
            name: "id".into(),
            data_type: "int4".into(),
            nullable: true,
            is_primary_key: false,
            default_value: None,
            is_auto_generated: false,
            origin: None,
            is_generated: false,
            on_update_expr: None,
            enum_values: Vec::new(),
        }];
        let rows: Vec<Vec<Value>> = (1..=10).map(|i| vec![Value::Int(i)]).collect();
        let opts = CsvOptions {
            header: false,
            ..CsvOptions::default()
        };
        let out = preview(RowWriter::Csv(CsvWriter::new(opts)), &cols, &rows);
        assert_eq!(out.lines().count(), 3, "{out}");
    }
    #[test]
    fn preview_caps_long_lines() {
        let cols = vec![
            ColumnInfo {
                name: "id".into(),
                data_type: "int4".into(),
                nullable: true,
                is_primary_key: false,
                default_value: None,
                is_auto_generated: false,
                origin: None,
                is_generated: false,
                on_update_expr: None,
                enum_values: Vec::new(),
            },
            ColumnInfo {
                name: "blob".into(),
                data_type: "bytea".into(),
                nullable: true,
                is_primary_key: false,
                default_value: None,
                is_auto_generated: false,
                origin: None,
                is_generated: false,
                on_update_expr: None,
                enum_values: Vec::new(),
            },
        ];
        let rows = vec![
            vec![Value::Int(1), Value::Bytes(vec![0xab; 1_000_000])],
            vec![Value::Int(2), Value::Text("é".repeat(300))],
            vec![Value::Int(3), Value::Text("short".into())],
        ];
        let opts = CsvOptions {
            header: false,
            ..CsvOptions::default()
        };
        let out = preview(RowWriter::Csv(CsvWriter::new(opts)), &cols, &rows);
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(lines.len(), 3, "{out}");
        assert_eq!(lines[0].chars().count(), PREVIEW_LINE_CHARS + 1);
        assert!(lines[0].starts_with("1,0xabab"), "{}", lines[0]);
        assert!(lines[0].ends_with("ab…"), "{}", lines[0]);
        // Cut on a character boundary, counted in characters.
        assert_eq!(
            lines[1],
            format!("2,{}…", "é".repeat(PREVIEW_LINE_CHARS - 2))
        );
        assert_eq!(lines[2], "3,short");
        assert!(out.ends_with("3,short\n"));
        // A line of exactly the limit is kept whole.
        let exact = vec![vec![
            Value::Int(4),
            Value::Text("x".repeat(PREVIEW_LINE_CHARS - 2)),
        ]];
        let out = preview(RowWriter::Csv(CsvWriter::new(opts)), &cols, &exact);
        assert_eq!(out.trim_end().chars().count(), PREVIEW_LINE_CHARS);
        assert!(!out.contains('…'));
    }
}
