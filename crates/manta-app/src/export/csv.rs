//! Streaming CSV writer (RFC 4180 quoting, `\n` line endings).

use std::io::{self, Write};

use manta_core::driver::{ColumnInfo, Value};

use crate::document::bson_view::canonical_to_relaxed;

use super::json::document_column_index;
use super::options::CsvOptions;
use super::value_text::hex;

/// Maximum number of leading documents buffered to discover top-level CSV columns
/// during a single-pass streaming export of a Document collection.
pub const DOCUMENT_CSV_SAMPLE_CAP: usize = 500;

pub struct CsvWriter {
    opts: CsvOptions,
    unwrap_document: bool,
    doc_col_idx: Option<usize>,
    discovered_cols: Option<Vec<String>>,
    buffered_docs: Vec<serde_json::Map<String, serde_json::Value>>,
}

impl CsvWriter {
    pub fn new(opts: CsvOptions) -> Self {
        Self {
            opts,
            unwrap_document: false,
            doc_col_idx: None,
            discovered_cols: None,
            buffered_docs: Vec::new(),
        }
    }

    /// Creates a CSV writer that flattens Document `(_id, document)` rows into top-level
    /// columns in a single streaming pass (discovering columns from up to the first 500 docs).
    pub fn new_for_documents(opts: CsvOptions) -> Self {
        Self {
            opts,
            unwrap_document: true,
            doc_col_idx: None,
            discovered_cols: None,
            buffered_docs: Vec::new(),
        }
    }

    pub fn begin(&mut self, w: &mut dyn Write, columns: &[ColumnInfo]) -> io::Result<()> {
        self.doc_col_idx = None;
        self.discovered_cols = None;
        self.buffered_docs.clear();
        if self.opts.bom {
            w.write_all(&[0xEF, 0xBB, 0xBF])?;
        }
        if self.unwrap_document
            && let Some(idx) = document_column_index(columns)
        {
            self.doc_col_idx = Some(idx);
            return Ok(());
        }
        if self.opts.header {
            self.line(w, columns.iter().map(|c| (c.name.clone(), false)))?;
        }
        Ok(())
    }

    pub fn rows(&mut self, w: &mut dyn Write, rows: &[Vec<Value>]) -> io::Result<()> {
        if let Some(idx) = self.doc_col_idx {
            for row in rows {
                let doc = extract_doc_map(row, idx);
                if self.discovered_cols.is_some() {
                    let cols = self.discovered_cols.as_deref().unwrap_or(&[]);
                    self.write_doc_row(w, cols, &doc)?;
                } else {
                    self.buffered_docs.push(doc);
                    if self.buffered_docs.len() >= DOCUMENT_CSV_SAMPLE_CAP {
                        self.flush_discovered(w)?;
                    }
                }
            }
            return Ok(());
        }
        for row in rows {
            self.line(w, row.iter().map(|v| (self.cell(v), self.quote_empty(v))))?;
        }
        Ok(())
    }

    pub fn finish(&mut self, w: &mut dyn Write) -> io::Result<()> {
        if self.doc_col_idx.is_some() && self.discovered_cols.is_none() {
            self.flush_discovered(w)?;
        }
        w.flush()
    }

    fn flush_discovered(&mut self, w: &mut dyn Write) -> io::Result<()> {
        let mut cols: Vec<String> = Vec::new();
        if self.buffered_docs.iter().any(|d| d.contains_key("_id")) {
            cols.push("_id".into());
        }
        for doc in &self.buffered_docs {
            for k in doc.keys() {
                if !cols.iter().any(|existing| existing == k) {
                    cols.push(k.clone());
                }
            }
        }
        if cols.is_empty() {
            cols.push("_id".into());
        }
        if self.opts.header {
            self.line(w, cols.iter().map(|c| (c.clone(), false)))?;
        }
        let buffered = std::mem::take(&mut self.buffered_docs);
        for doc in &buffered {
            self.write_doc_row(w, &cols, doc)?;
        }
        self.discovered_cols = Some(cols);
        Ok(())
    }

    fn write_doc_row(
        &self,
        w: &mut dyn Write,
        cols: &[String],
        doc: &serde_json::Map<String, serde_json::Value>,
    ) -> io::Result<()> {
        let vals: Vec<Value> = cols
            .iter()
            .map(|c| match doc.get(c) {
                None | Some(serde_json::Value::Null) => Value::Null,
                Some(v) => bson_json_to_csv_value(v),
            })
            .collect();
        self.line(w, vals.iter().map(|v| (self.cell(v), self.quote_empty(v))))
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

fn extract_doc_map(row: &[Value], idx: usize) -> serde_json::Map<String, serde_json::Value> {
    match row.get(idx) {
        Some(Value::Json(serde_json::Value::Object(m))) => m.clone(),
        Some(Value::Text(s)) => serde_json::from_str::<serde_json::Value>(s)
            .ok()
            .and_then(|v| v.as_object().cloned())
            .unwrap_or_default(),
        _ => serde_json::Map::new(),
    }
}

fn bson_json_to_csv_value(v: &serde_json::Value) -> Value {
    let relaxed = canonical_to_relaxed(v);
    match relaxed {
        serde_json::Value::Null => Value::Null,
        serde_json::Value::Bool(b) => Value::Bool(b),
        serde_json::Value::Number(n) => Value::Text(n.to_string()),
        serde_json::Value::String(s) => Value::Text(s),
        serde_json::Value::Object(ref map) if map.len() == 1 => {
            if let Some(oid) = map.get("$oid").and_then(|x| x.as_str()) {
                return Value::Text(oid.to_string());
            }
            if let Some(dt) = map.get("$date").and_then(|x| x.as_str()) {
                return Value::Text(dt.to_string());
            }
            if let Some(dec) = map.get("$numberDecimal").and_then(|x| x.as_str()) {
                return Value::Text(dec.to_string());
            }
            Value::Json(relaxed)
        }
        other => Value::Json(other),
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

    #[test]
    fn document_csv_export_flattens_top_level_fields_in_single_pass() {
        let cols = vec![col("_id"), col("document")];
        let rows = vec![
            vec![
                Value::Json(serde_json::json!({"$oid": "507f1f77bcf86cd799439011"})),
                Value::Json(serde_json::json!({
                    "_id": {"$oid": "507f1f77bcf86cd799439011"},
                    "name": "Alice",
                    "age": {"$numberInt": "30"},
                    "meta": {"role": "admin"}
                })),
            ],
            vec![
                Value::Json(serde_json::json!({"$oid": "507f1f77bcf86cd799439012"})),
                Value::Json(serde_json::json!({
                    "_id": {"$oid": "507f1f77bcf86cd799439012"},
                    "name": "Bob",
                    "active": true
                })),
            ],
        ];
        let mut w = CsvWriter::new_for_documents(CsvOptions::default());
        let mut out = Vec::new();
        w.begin(&mut out, &cols).unwrap();
        w.rows(&mut out, &rows).unwrap();
        w.finish(&mut out).unwrap();
        let text = s(out);
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines[0], "_id,name,age,meta,active");
        assert_eq!(
            lines[1],
            "507f1f77bcf86cd799439011,Alice,30,\"{\"\"role\"\":\"\"admin\"\"}\","
        );
        assert_eq!(lines[2], "507f1f77bcf86cd799439012,Bob,,,true");
    }

    #[test]
    fn document_csv_export_streams_past_500_doc_discovery_cap() {
        let cols = vec![col("_id"), col("document")];
        let mut rows = Vec::with_capacity(505);
        for i in 0..505 {
            let doc = if i < 500 {
                serde_json::json!({"_id": i, "name": format!("u{i}")})
            } else {
                // Key appearing only after 500-doc cap is ignored; known columns still stream.
                serde_json::json!({"_id": i, "name": format!("u{i}"), "late_key": "ignored"})
            };
            rows.push(vec![Value::Int(i), Value::Json(doc)]);
        }
        let mut w = CsvWriter::new_for_documents(CsvOptions::default());
        let mut out = Vec::new();
        w.begin(&mut out, &cols).unwrap();
        w.rows(&mut out, &rows[..250]).unwrap();
        w.rows(&mut out, &rows[250..]).unwrap();
        w.finish(&mut out).unwrap();
        let text = s(out);
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 506); // header + 505 rows
        assert_eq!(lines[0], "_id,name");
        assert_eq!(lines[505], "504,u504");
    }
}
