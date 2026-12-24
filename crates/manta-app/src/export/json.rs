//! Streaming JSON writer (array or JSON Lines), keys in column order.

use std::io::{self, Write};

use manta_core::driver::{ColumnInfo, Value};

use crate::document::bson_view::canonical_to_relaxed;

use super::options::JsonOptions;
use super::value_text::{exact_number_digits, hex, is_exact_number_type, unique_names};

/// Returns the index of the `document` column when `columns` matches the
/// Document engine `(_id, document)` or `(document)` shape.
pub(crate) fn document_column_index(columns: &[ColumnInfo]) -> Option<usize> {
    if columns.len() == 2 && columns[0].name == "_id" && columns[1].name == "document" {
        Some(1)
    } else if columns.len() == 1 && columns[0].name == "document" {
        Some(0)
    } else {
        None
    }
}

pub struct JsonWriter {
    opts: JsonOptions,
    keys: Vec<String>,
    exact: Vec<bool>,
    doc_col_idx: Option<usize>,
    wrote_row: bool,
}

impl JsonWriter {
    pub fn new(opts: JsonOptions) -> Self {
        Self {
            opts,
            keys: Vec::new(),
            exact: Vec::new(),
            doc_col_idx: None,
            wrote_row: false,
        }
    }

    pub fn begin(&mut self, w: &mut dyn Write, columns: &[ColumnInfo]) -> io::Result<()> {
        self.keys = unique_names(columns);
        self.exact = columns
            .iter()
            .map(|c| is_exact_number_type(&c.data_type))
            .collect();
        self.doc_col_idx = if self.opts.unwrap_document_column {
            document_column_index(columns)
        } else {
            None
        };
        self.wrote_row = false;
        if !self.opts.lines {
            w.write_all(b"[")?;
        }
        Ok(())
    }

    pub fn rows(&mut self, w: &mut dyn Write, rows: &[Vec<Value>]) -> io::Result<()> {
        for row in rows {
            if self.opts.lines {
                self.object(w, row)?;
                w.write_all(b"\n")?;
            } else {
                let sep = match (self.wrote_row, self.opts.pretty) {
                    (false, false) => "",
                    (true, false) => ",",
                    (false, true) => "\n  ",
                    (true, true) => ",\n  ",
                };
                w.write_all(sep.as_bytes())?;
                self.object(w, row)?;
            }
            self.wrote_row = true;
        }
        Ok(())
    }

    pub fn finish(&mut self, w: &mut dyn Write) -> io::Result<()> {
        if !self.opts.lines {
            let close = if self.opts.pretty && self.wrote_row {
                "\n]"
            } else {
                "]"
            };
            w.write_all(close.as_bytes())?;
        }
        w.flush()
    }

    /// Writes one compact object by hand so keys keep column order and
    /// exact numbers keep their digits. When `doc_col_idx` is set, writes
    /// the unwrapped document JSON directly (Relaxed unless `canonical_extjson`).
    fn object(&self, w: &mut dyn Write, row: &[Value]) -> io::Result<()> {
        if let Some(idx) = self.doc_col_idx
            && let Some(val) = row.get(idx)
        {
            let doc_json = match val {
                Value::Json(j) => j.clone(),
                Value::Text(s) => serde_json::from_str::<serde_json::Value>(s)
                    .unwrap_or_else(|_| serde_json::Value::String(s.clone())),
                other => json_value(other),
            };
            let out_json = if self.opts.canonical_extjson {
                doc_json
            } else {
                canonical_to_relaxed(&doc_json)
            };
            return serde_json::to_writer(&mut *w, &out_json).map_err(io::Error::other);
        }
        w.write_all(b"{")?;
        for (i, (key, v)) in self.keys.iter().zip(row).enumerate() {
            if i > 0 {
                w.write_all(b",")?;
            }
            serde_json::to_writer(&mut *w, key)?;
            w.write_all(b":")?;
            match v {
                Value::Text(t) if self.exact[i] && exact_number_digits(t).is_some() => {
                    w.write_all(t.as_bytes())?;
                }
                _ => serde_json::to_writer(&mut *w, &json_value(v))?,
            }
        }
        w.write_all(b"}")
    }
}

fn json_value(v: &Value) -> serde_json::Value {
    use serde_json::Value as J;
    match v {
        Value::Null => J::Null,
        Value::Bool(b) => J::Bool(*b),
        Value::Int(i) => J::from(*i),
        Value::Float(f) => serde_json::Number::from_f64(*f)
            .map(J::Number)
            .unwrap_or_else(|| J::String(f.to_string())),
        Value::Text(t) => J::String(t.clone()),
        Value::Bytes(b) => J::String(hex(b)),
        Value::Json(j) => j.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use manta_core::driver::{ColumnInfo, Value};

    fn col(n: &str, ty: &str) -> ColumnInfo {
        ColumnInfo {
            name: n.into(),
            data_type: ty.into(),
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

    fn run(opts: JsonOptions, cols: &[ColumnInfo], rows: &[Vec<Value>]) -> String {
        let mut w = JsonWriter::new(opts);
        let mut out = Vec::new();
        w.begin(&mut out, cols).unwrap();
        w.rows(&mut out, rows).unwrap();
        w.finish(&mut out).unwrap();
        String::from_utf8(out).unwrap()
    }

    fn opts(lines: bool, pretty: bool) -> JsonOptions {
        JsonOptions {
            lines,
            pretty,
            ..Default::default()
        }
    }

    fn t(s: &str) -> Value {
        Value::Text(s.into())
    }

    fn two_rows() -> Vec<Vec<Value>> {
        vec![
            vec![Value::Int(1), Value::Null],
            vec![Value::Int(2), t("x")],
        ]
    }

    fn id_note() -> Vec<ColumnInfo> {
        vec![col("id", "int4"), col("note", "text")]
    }

    #[test]
    fn json_array_pretty() {
        let out = run(opts(false, true), &id_note(), &two_rows());
        assert_eq!(
            out,
            "[\n  {\"id\":1,\"note\":null},\n  {\"id\":2,\"note\":\"x\"}\n]"
        );
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(
            v,
            serde_json::json!([{"id":1,"note":null},{"id":2,"note":"x"}])
        );
    }

    #[test]
    fn json_array_compact() {
        let out = run(opts(false, false), &id_note(), &two_rows());
        assert_eq!(out, "[{\"id\":1,\"note\":null},{\"id\":2,\"note\":\"x\"}]");
        serde_json::from_str::<serde_json::Value>(&out).unwrap();
    }

    #[test]
    fn json_array_spans_batches() {
        let mut w = JsonWriter::new(opts(false, false));
        let mut out = Vec::new();
        w.begin(&mut out, &id_note()).unwrap();
        let rows = two_rows();
        w.rows(&mut out, &rows[..1]).unwrap();
        w.rows(&mut out, &rows[1..]).unwrap();
        w.finish(&mut out).unwrap();
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "[{\"id\":1,\"note\":null},{\"id\":2,\"note\":\"x\"}]"
        );
    }

    #[test]
    fn json_lines() {
        let out = run(opts(true, true), &id_note(), &two_rows());
        assert_eq!(out, "{\"id\":1,\"note\":null}\n{\"id\":2,\"note\":\"x\"}\n");
        for line in out.lines() {
            serde_json::from_str::<serde_json::Value>(line).unwrap();
        }
    }

    #[test]
    fn json_values() {
        let cols = vec![
            col("a", "bool"),
            col("b", "int8"),
            col("c", "float8"),
            col("d", "json"),
            col("e", "bytea"),
        ];
        let rows = vec![vec![
            Value::Bool(true),
            Value::Int(-3),
            Value::Float(f64::NAN),
            Value::Json(serde_json::json!({"a":[1]})),
            Value::Bytes(vec![0xde, 0xad]),
        ]];
        let out = run(opts(true, false), &cols, &rows);
        assert_eq!(
            out,
            "{\"a\":true,\"b\":-3,\"c\":\"NaN\",\"d\":{\"a\":[1]},\"e\":\"0xdead\"}\n"
        );
        let rows = vec![vec![
            Value::Bool(false),
            Value::Int(0),
            Value::Float(1.5),
            Value::Null,
            Value::Null,
        ]];
        let out = run(opts(true, false), &cols, &rows);
        assert_eq!(
            out,
            "{\"a\":false,\"b\":0,\"c\":1.5,\"d\":null,\"e\":null}\n"
        );
    }

    #[test]
    fn json_exact_numbers_verbatim() {
        let cols = vec![col("total", "numeric"), col("name", "text")];
        let out = run(opts(true, false), &cols, &[vec![t("129.90"), t("129.90")]]);
        assert_eq!(out, "{\"total\":129.90,\"name\":\"129.90\"}\n");
        let out = run(opts(true, false), &cols, &[vec![t("NaN"), t("x")]]);
        assert_eq!(out, "{\"total\":\"NaN\",\"name\":\"x\"}\n");
        let out = run(opts(true, false), &cols, &[vec![Value::Null, t("x")]]);
        assert_eq!(out, "{\"total\":null,\"name\":\"x\"}\n");
    }

    #[test]
    fn json_duplicate_column_names() {
        let cols = vec![col("id", "int4"), col("id", "int4"), col("id", "int4")];
        let rows = vec![vec![Value::Int(1), Value::Int(2), Value::Int(3)]];
        let out = run(opts(true, false), &cols, &rows);
        assert_eq!(out, "{\"id\":1,\"id_2\":2,\"id_3\":3}\n");
    }

    #[test]
    fn empty_json() {
        assert_eq!(run(opts(false, true), &id_note(), &[]), "[]");
        assert_eq!(run(opts(false, false), &id_note(), &[]), "[]");
        assert_eq!(run(opts(true, true), &id_note(), &[]), "");
    }

    #[test]
    fn json_escapes_control_chars() {
        let out = run(
            opts(true, false),
            &[col("a", "text")],
            &[vec![t("a\nb\u{1}")]],
        );
        assert_eq!(out, "{\"a\":\"a\\nb\\u0001\"}\n");
        let v: serde_json::Value = serde_json::from_str(out.trim_end()).unwrap();
        assert_eq!(v["a"], "a\nb\u{1}");
    }

    #[test]
    fn document_json_export_unwraps_document_column_and_respects_canonical_flag() {
        let cols = vec![col("_id", "bson"), col("document", "json")];
        let rows = vec![vec![
            Value::Json(serde_json::json!({"$oid": "507f1f77bcf86cd799439011"})),
            Value::Json(serde_json::json!({
                "_id": {"$oid": "507f1f77bcf86cd799439011"},
                "count": {"$numberInt": "7"},
                "ts": {"$date": {"$numberLong": "1705320000000"}}
            })),
        ]];
        let relaxed = run(
            JsonOptions {
                unwrap_document_column: true,
                canonical_extjson: false,
                ..Default::default()
            },
            &cols,
            &rows,
        );
        let parsed: serde_json::Value = serde_json::from_str(&relaxed).unwrap();
        assert_eq!(parsed[0]["count"], serde_json::json!(7));
        assert_eq!(
            parsed[0]["ts"],
            serde_json::json!({"$date": "2024-01-15T12:00:00Z"})
        );
        assert!(parsed[0].get("document").is_none());

        let canonical = run(
            JsonOptions {
                unwrap_document_column: true,
                canonical_extjson: true,
                ..Default::default()
            },
            &cols,
            &rows,
        );
        let parsed_c: serde_json::Value = serde_json::from_str(&canonical).unwrap();
        assert_eq!(parsed_c[0]["count"], serde_json::json!({"$numberInt": "7"}));

        let ndjson = run(
            JsonOptions {
                lines: true,
                unwrap_document_column: true,
                canonical_extjson: false,
                ..Default::default()
            },
            &cols,
            &rows,
        );
        let lines: Vec<&str> = ndjson.lines().collect();
        assert_eq!(lines.len(), 1);
        let parsed_line: serde_json::Value = serde_json::from_str(lines[0]).unwrap();
        assert_eq!(parsed_line["count"], serde_json::json!(7));
        assert!(parsed_line.get("document").is_none());
    }

    #[test]
    fn json_options_deserializes_legacy_ui_json_without_document_fields() {
        let legacy: JsonOptions =
            serde_json::from_str(r#"{"lines":true,"pretty":false}"#).unwrap();
        assert!(legacy.lines);
        assert!(!legacy.pretty);
        assert!(!legacy.unwrap_document_column);
        assert!(!legacy.canonical_extjson);
    }
}
