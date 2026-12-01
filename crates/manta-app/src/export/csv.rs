//! Streaming CSV writer (RFC 4180 quoting, `\n` line endings).

use std::io::{self, Write};

use manta_core::driver::{ColumnInfo, Value};

use super::options::CsvOptions;
use super::value_text::hex;

pub struct CsvWriter {
    opts: CsvOptions,
}

impl CsvWriter {
    pub fn new(opts: CsvOptions) -> Self {
        Self { opts }
    }

    pub fn begin(&mut self, w: &mut dyn Write, columns: &[ColumnInfo]) -> io::Result<()> {
        if self.opts.bom {
            w.write_all(&[0xEF, 0xBB, 0xBF])?;
        }
        if self.opts.header {
            self.line(w, columns.iter().map(|c| (c.name.clone(), false)))?;
        }
        Ok(())
    }

    pub fn rows(&mut self, w: &mut dyn Write, rows: &[Vec<Value>]) -> io::Result<()> {
        for row in rows {
            self.line(w, row.iter().map(|v| (self.cell(v), self.quote_empty(v))))?;
        }
        Ok(())
    }

    pub fn finish(&mut self, w: &mut dyn Write) -> io::Result<()> {
        w.flush()
    }

    fn cell(&self, v: &Value) -> String {
        match v {
            Value::Null if self.opts.null_as_text => "NULL".into(),
            Value::Null => String::new(),
            Value::Bool(b) => b.to_string(),
            Value::Int(i) => i.to_string(),
            Value::Float(f) => f.to_string(),
            Value::Text(t) => t.clone(),
            Value::Bytes(b) => hex(b),
            Value::Json(j) => j.to_string(),
        }
    }

    /// Under NULL as Empty, an empty string is written `""` so it differs from NULL (as
    /// PostgreSQL's COPY CSV does).
    fn quote_empty(&self, v: &Value) -> bool {
        !self.opts.null_as_text && matches!(v, Value::Text(t) if t.is_empty())
    }

    /// Writes one line of `(cell, always quote)`.
    fn line(
        &self,
        w: &mut dyn Write,
        cells: impl Iterator<Item = (String, bool)>,
    ) -> io::Result<()> {
        let delim = self.opts.delimiter.byte();
        let mut first = true;
        for (cell, quote) in cells {
            if !first {
                w.write_all(&[delim])?;
            }
            first = false;
            let needs_quotes = quote
                || cell
                    .bytes()
                    .any(|b| b == delim || matches!(b, b'"' | b'\n' | b'\r'));
            if needs_quotes {
                write!(w, "\"{}\"", cell.replace('"', "\"\""))?;
            } else {
                w.write_all(cell.as_bytes())?;
            }
        }
        w.write_all(b"\n")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::export::options::*;
    use manta_core::driver::{ColumnInfo, Value};

    fn col(n: &str) -> ColumnInfo {
        ColumnInfo {
            name: n.into(),
            data_type: "text".into(),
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

    fn run(opts: CsvOptions, cols: &[&str], rows: &[Vec<Value>]) -> Vec<u8> {
        let cols: Vec<ColumnInfo> = cols.iter().map(|c| col(c)).collect();
        let mut w = CsvWriter::new(opts);
        let mut out = Vec::new();
        w.begin(&mut out, &cols).unwrap();
        w.rows(&mut out, rows).unwrap();
        w.finish(&mut out).unwrap();
        out
    }

    fn t(s: &str) -> Value {
        Value::Text(s.into())
    }

    fn s(b: Vec<u8>) -> String {
        String::from_utf8(b).unwrap()
    }

    #[test]
    fn csv_quotes_per_rfc4180() {
        let o = CsvOptions {
            header: false,
            ..Default::default()
        };
        let rows = vec![vec![
            t("a,b"),
            t("say \"hi\""),
            t("line1\nline2"),
            t("cr\r"),
            t("plain"),
        ]];
        assert_eq!(
            s(run(o, &["a", "b", "c", "d", "e"], &rows)),
            "\"a,b\",\"say \"\"hi\"\"\",\"line1\nline2\",\"cr\r\",plain\n"
        );
    }

    #[test]
    fn csv_semicolon_and_tab_quote_their_own_delimiter() {
        let semi = CsvOptions {
            header: false,
            delimiter: Delimiter::Semicolon,
            ..Default::default()
        };
        let rows = vec![vec![t("a;b"), t("a,b")]];
        assert_eq!(s(run(semi, &["x", "y"], &rows)), "\"a;b\";a,b\n");
        let tab = CsvOptions {
            header: false,
            delimiter: Delimiter::Tab,
            ..Default::default()
        };
        let rows = vec![vec![t("a\tb"), t("c")]];
        assert_eq!(s(run(tab, &["x", "y"], &rows)), "\"a\tb\"\tc\n");
    }

    #[test]
    fn csv_null_empty_or_text() {
        let rows = vec![vec![Value::Null, t("NULL")]];
        let o = CsvOptions {
            header: false,
            ..Default::default()
        };
        assert_eq!(s(run(o, &["a", "b"], &rows)), ",NULL\n");
        let o = CsvOptions {
            header: false,
            null_as_text: true,
            ..Default::default()
        };
        assert_eq!(s(run(o, &["a", "b"], &rows)), "NULL,NULL\n");
    }

    #[test]
    fn csv_empty_text_differs_from_null_as_empty() {
        let rows = vec![vec![Value::Null, t(""), t("x")]];
        let o = CsvOptions {
            header: false,
            ..Default::default()
        };
        assert_eq!(s(run(o, &["a", "b", "c"], &rows)), ",\"\",x\n");
        // With NULL written as `NULL` an empty field is already unambiguous.
        let o = CsvOptions {
            header: false,
            null_as_text: true,
            ..Default::default()
        };
        assert_eq!(s(run(o, &["a", "b", "c"], &rows)), "NULL,,x\n");
    }

    #[test]
    fn csv_value_text() {
        let o = CsvOptions {
            header: false,
            ..Default::default()
        };
        let rows = vec![vec![
            Value::Bool(true),
            Value::Int(-3),
            Value::Float(1.5),
            Value::Json(serde_json::json!({"a":1})),
            Value::Bytes(vec![0xde, 0xad]),
        ]];
        assert_eq!(
            s(run(o, &["a", "b", "c", "d", "e"], &rows)),
            "true,-3,1.5,\"{\"\"a\"\":1}\",0xdead\n"
        );
    }

    #[test]
    fn csv_bom_and_header() {
        let o = CsvOptions {
            bom: true,
            ..Default::default()
        };
        let out = run(o, &["a"], &[vec![t("x")]]);
        assert_eq!(&out[..3], &[0xEF, 0xBB, 0xBF]);
        assert_eq!(s(out[3..].to_vec()), "a\nx\n");
        let o = CsvOptions {
            header: false,
            ..Default::default()
        };
        assert_eq!(s(run(o, &["a"], &[vec![t("x")]])), "x\n");
    }

    #[test]
    fn empty_csv() {
        assert_eq!(s(run(CsvOptions::default(), &["a", "b"], &[])), "a,b\n");
        let o = CsvOptions {
            header: false,
            ..Default::default()
        };
        assert_eq!(s(run(o, &["a", "b"], &[])), "");
    }

    #[test]
    fn non_ascii_round_trips() {
        let o = CsvOptions {
            header: false,
            ..Default::default()
        };
        assert_eq!(
            s(run(o, &["a"], &[vec![t("Tiếng Việt ✓")]])),
            "Tiếng Việt ✓\n"
        );
    }
}
