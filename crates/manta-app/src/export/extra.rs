//! Additional export writers: Markdown table, standalone HTML table, XML document, and
//! standard OOXML `.xlsx` workbook (using `zip`, zero new dependencies).

use std::io::{self, Cursor, Write};

use manta_core::driver::{ColumnInfo, Value};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

use super::value_text::{hex, unique_names};

fn plain_text(v: &Value, null_text: &str) -> String {
    match v {
        Value::Null => null_text.to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Int(i) => i.to_string(),
        Value::Float(f) => f.to_string(),
        Value::Text(s) => s.clone(),
        Value::Bytes(b) => hex(b),
        Value::Json(j) => j.to_string(),
    }
}

fn escape_xml(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        // Strip XML 1.0 illegal control characters (preserve TAB, LF, CR).
        if matches!(ch as u32, 0x00..=0x08 | 0x0B..=0x0C | 0x0E..=0x1F) {
            continue;
        }
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            other => out.push(other),
        }
    }
    out
}

fn escape_html(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            other => out.push(other),
        }
    }
    out
}

fn escape_markdown_cell(s: &str) -> String {
    s.replace('|', r"\|")
        .replace("\r\n", "<br>")
        .replace(['\n', '\r'], "<br>")
}

fn xml_tag_name(raw: &str, idx: usize) -> String {
    let mut out = String::with_capacity(raw.len());
    for (i, ch) in raw.chars().enumerate() {
        let ok = if i == 0 {
            ch.is_ascii_alphabetic() || ch == '_'
        } else {
            ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.')
        };
        if ok {
            out.push(ch);
        } else if i == 0 {
            out.push('_');
            if ch.is_ascii_digit() {
                out.push(ch);
            }
        } else {
            out.push('_');
        }
    }
    if out.is_empty() {
        format!("col_{}", idx + 1)
    } else {
        out
    }
}

/// Writes a GitHub-flavored Markdown table.
pub struct MarkdownWriter;

impl MarkdownWriter {
    pub fn begin(&mut self, w: &mut dyn Write, columns: &[ColumnInfo]) -> io::Result<()> {
        if columns.is_empty() {
            return Ok(());
        }
        w.write_all(b"| ")?;
        for (i, col) in columns.iter().enumerate() {
            if i > 0 {
                w.write_all(b" | ")?;
            }
            w.write_all(escape_markdown_cell(&col.name).as_bytes())?;
        }
        w.write_all(b" |\n| ")?;
        for i in 0..columns.len() {
            if i > 0 {
                w.write_all(b" | ")?;
            }
            w.write_all(b"---")?;
        }
        w.write_all(b" |\n")
    }

    pub fn rows(&mut self, w: &mut dyn Write, rows: &[Vec<Value>]) -> io::Result<()> {
        for row in rows {
            w.write_all(b"| ")?;
            for (i, val) in row.iter().enumerate() {
                if i > 0 {
                    w.write_all(b" | ")?;
                }
                let cell = escape_markdown_cell(&plain_text(val, ""));
                w.write_all(cell.as_bytes())?;
            }
            w.write_all(b" |\n")?;
        }
        Ok(())
    }

    pub fn finish(&mut self, _w: &mut dyn Write) -> io::Result<()> {
        Ok(())
    }
}

/// Writes a standalone UTF-8 HTML document containing a `<table>`.
pub struct HtmlWriter {
    title: String,
}

impl HtmlWriter {
    pub fn new(title: impl Into<String>) -> Self {
        Self {
            title: title.into(),
        }
    }

    pub fn begin(&mut self, w: &mut dyn Write, columns: &[ColumnInfo]) -> io::Result<()> {
        writeln!(
            w,
            "<!DOCTYPE html>\n<html lang=\"en\">\n<head>\n<meta charset=\"UTF-8\">\n<title>{}</title>\n<style>table{{border-collapse:collapse;font-family:system-ui,sans-serif;font-size:13px}}th,td{{border:1px solid #d0d7de;padding:6px 10px;text-align:left}}th{{background:#f6f8fa}}</style>\n</head>\n<body>\n<table>\n<thead><tr>",
            escape_html(&self.title)
        )?;
        for col in columns {
            write!(w, "<th>{}</th>", escape_html(&col.name))?;
        }
        writeln!(w, "</tr></thead>\n<tbody>")
    }

    pub fn rows(&mut self, w: &mut dyn Write, rows: &[Vec<Value>]) -> io::Result<()> {
        for row in rows {
            w.write_all(b"<tr>")?;
            for val in row {
                let text = escape_html(&plain_text(val, ""));
                write!(w, "<td>{text}</td>")?;
            }
            w.write_all(b"</tr>\n")?;
        }
        Ok(())
    }

    pub fn finish(&mut self, w: &mut dyn Write) -> io::Result<()> {
        w.write_all(b"</tbody>\n</table>\n</body>\n</html>\n")
    }
}

/// Writes a UTF-8 XML document (`<rows><row><col>…</col></row></rows>`).
pub struct XmlWriter {
    tags: Vec<String>,
}

impl XmlWriter {
    pub fn new() -> Self {
        Self { tags: Vec::new() }
    }

    pub fn begin(&mut self, w: &mut dyn Write, columns: &[ColumnInfo]) -> io::Result<()> {
        let unique = unique_names(columns);
        self.tags = unique
            .iter()
            .enumerate()
            .map(|(i, n)| xml_tag_name(n, i))
            .collect();
        w.write_all(b"<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<rows>\n")
    }

    pub fn rows(&mut self, w: &mut dyn Write, rows: &[Vec<Value>]) -> io::Result<()> {
        for row in rows {
            w.write_all(b"  <row>\n")?;
            for (i, val) in row.iter().enumerate() {
                let fallback;
                let tag = match self.tags.get(i) {
                    Some(t) => t.as_str(),
                    None => {
                        fallback = format!("col_{}", i + 1);
                        fallback.as_str()
                    }
                };
                match val {
                    Value::Null => writeln!(w, "    <{tag} nil=\"true\"/>")?,
                    _ => writeln!(
                        w,
                        "    <{tag}>{}</{tag}>",
                        escape_xml(&plain_text(val, ""))
                    )?,
                }
            }
            w.write_all(b"  </row>\n")?;
        }
        Ok(())
    }

    pub fn finish(&mut self, w: &mut dyn Write) -> io::Result<()> {
        w.write_all(b"</rows>\n")
    }
}

impl Default for XmlWriter {
    fn default() -> Self {
        Self::new()
    }
}

/// Writes a standard OOXML `.xlsx` workbook (single sheet `Data`, inline strings + typed numbers
/// and booleans).
///
/// shortcut: buffers the worksheet XML in memory before zipping in `finish`; upgrade to
/// `ZipWriter::new_stream` if exporting multi-million-row `.xlsx` workbooks becomes common.
pub struct XlsxWriter {
    sheet_xml: Vec<u8>,
    row_index: u64,
}

impl XlsxWriter {
    pub fn new() -> Self {
        Self {
            sheet_xml: Vec::new(),
            row_index: 0,
        }
    }

    pub fn begin(&mut self, _w: &mut dyn Write, columns: &[ColumnInfo]) -> io::Result<()> {
        self.sheet_xml.clear();
        self.row_index = 1;
        self.sheet_xml.extend_from_slice(
            br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData>"#,
        );
        if !columns.is_empty() {
            write!(self.sheet_xml, r#"<row r="1">"#)?;
            for (c, col) in columns.iter().enumerate() {
                let cell_ref = excel_cell_ref(c, 1);
                write!(
                    self.sheet_xml,
                    r#"<c r="{cell_ref}" t="inlineStr"><is><t xml:space="preserve">{}</t></is></c>"#,
                    escape_xml(&col.name)
                )?;
            }
            self.sheet_xml.extend_from_slice(b"</row>");
            self.row_index = 2;
        }
        Ok(())
    }

    pub fn rows(&mut self, _w: &mut dyn Write, rows: &[Vec<Value>]) -> io::Result<()> {
        for row in rows {
            let r = self.row_index;
            self.row_index += 1;
            write!(self.sheet_xml, r#"<row r="{r}">"#)?;
            for (c, val) in row.iter().enumerate() {
                let cell_ref = excel_cell_ref(c, r);
                match val {
                    Value::Null => {}
                    Value::Int(i) => {
                        write!(self.sheet_xml, r#"<c r="{cell_ref}"><v>{i}</v></c>"#)?;
                    }
                    Value::Float(f) if f.is_finite() => {
                        write!(self.sheet_xml, r#"<c r="{cell_ref}"><v>{f}</v></c>"#)?;
                    }
                    Value::Bool(b) => {
                        let bit = if *b { 1 } else { 0 };
                        write!(
                            self.sheet_xml,
                            r#"<c r="{cell_ref}" t="b"><v>{bit}</v></c>"#
                        )?;
                    }
                    _ => {
                        let text = escape_xml(&plain_text(val, ""));
                        write!(
                            self.sheet_xml,
                            r#"<c r="{cell_ref}" t="inlineStr"><is><t xml:space="preserve">{text}</t></is></c>"#
                        )?;
                    }
                }
            }
            self.sheet_xml.extend_from_slice(b"</row>");
        }
        Ok(())
    }

    pub fn finish(&mut self, w: &mut dyn Write) -> io::Result<()> {
        self.sheet_xml
            .extend_from_slice(b"</sheetData></worksheet>");
        let mut cursor = Cursor::new(Vec::new());
        {
            let mut zip = ZipWriter::new(&mut cursor);
            let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);

            let entries: &[(&str, &[u8])] = &[
                (
                    "[Content_Types].xml",
                    br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
  <Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
  <Default Extension="xml" ContentType="application/xml"/>
  <Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/>
  <Override PartName="/xl/worksheets/sheet1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/>
</Types>"#,
                ),
                (
                    "_rels/.rels",
                    br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/>
</Relationships>"#,
                ),
                (
                    "xl/workbook.xml",
                    br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
  <sheets><sheet name="Data" sheetId="1" r:id="rId1"/></sheets>
</workbook>"#,
                ),
                (
                    "xl/_rels/workbook.xml.rels",
                    br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/>
</Relationships>"#,
                ),
                ("xl/worksheets/sheet1.xml", &self.sheet_xml),
            ];
            for (name, bytes) in entries {
                zip.start_file(*name, opts).map_err(io::Error::other)?;
                zip.write_all(bytes)?;
            }
            zip.finish().map_err(io::Error::other)?;
        }
        w.write_all(&cursor.into_inner())
    }
}

impl Default for XlsxWriter {
    fn default() -> Self {
        Self::new()
    }
}

/// Apache Parquet exporter powered by embedded DuckDB (`COPY ... (FORMAT PARQUET)`).
pub struct ParquetWriter {
    columns: Vec<ColumnInfo>,
    rows: Vec<Vec<Value>>,
}

impl ParquetWriter {
    pub fn new() -> Self {
        Self {
            columns: Vec::new(),
            rows: Vec::new(),
        }
    }

    pub fn begin(&mut self, _w: &mut dyn Write, columns: &[ColumnInfo]) -> io::Result<()> {
        self.columns = columns.to_vec();
        self.rows.clear();
        Ok(())
    }

    pub fn rows(&mut self, _w: &mut dyn Write, rows: &[Vec<Value>]) -> io::Result<()> {
        self.rows.extend_from_slice(rows);
        Ok(())
    }

    pub fn finish(&mut self, w: &mut dyn Write) -> io::Result<()> {
        let bytes = manta_drivers::duckdb::write_parquet_bytes(&self.columns, &self.rows)?;
        w.write_all(&bytes)
    }
}

impl Default for ParquetWriter {
    fn default() -> Self {
        Self::new()
    }
}

/// Zero-based column index + 1-based row index → Excel A1 reference (`0, 1` → `"A1"`, `26, 2` → `"AA2"`).
fn excel_cell_ref(mut col: usize, row: u64) -> String {
    let mut letters = Vec::new();
    loop {
        letters.push((b'A' + (col % 26) as u8) as char);
        if col < 26 {
            break;
        }
        col = col / 26 - 1;
    }
    let prefix: String = letters.into_iter().rev().collect();
    format!("{prefix}{row}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use calamine::{Data, Reader, Xlsx, open_workbook_from_rs};

    fn col(name: &str) -> ColumnInfo {
        ColumnInfo {
            name: name.into(),
            data_type: String::new(),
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
    fn markdown_html_xml_escape_special_characters() {
        let cols = vec![col("id"), col("1st name"), col("note")];
        let rows = vec![vec![
            Value::Int(1),
            Value::Text("A & B | <C>\nline2".into()),
            Value::Null,
        ]];

        let mut md = Vec::new();
        let mut mw = MarkdownWriter;
        mw.begin(&mut md, &cols).unwrap();
        mw.rows(&mut md, &rows).unwrap();
        mw.finish(&mut md).unwrap();
        let md_str = String::from_utf8(md).unwrap();
        assert!(md_str.contains(r"A & B \| <C><br>line2"), "{md_str}");

        let mut html = Vec::new();
        let mut hw = HtmlWriter::new("orders");
        hw.begin(&mut html, &cols).unwrap();
        hw.rows(&mut html, &rows).unwrap();
        hw.finish(&mut html).unwrap();
        let html_str = String::from_utf8(html).unwrap();
        assert!(html_str.contains("&amp; B | &lt;C&gt;"), "{html_str}");

        let mut xml = Vec::new();
        let mut xw = XmlWriter::new();
        xw.begin(&mut xml, &cols).unwrap();
        xw.rows(&mut xml, &rows).unwrap();
        xw.finish(&mut xml).unwrap();
        let xml_str = String::from_utf8(xml).unwrap();
        assert!(xml_str.contains("<_1st_name>A &amp; B | &lt;C&gt;\nline2</_1st_name>"), "{xml_str}");
        assert!(xml_str.contains("<note nil=\"true\"/>"), "{xml_str}");
    }

    #[test]
    fn xlsx_writer_round_trips_through_calamine() {
        let cols = vec![col("id"), col("name"), col("active"), col("score"), col("empty")];
        let rows = vec![vec![
            Value::Int(42),
            Value::Text("A & <B> \"quoted\"".into()),
            Value::Bool(true),
            Value::Float(3.5),
            Value::Null,
        ]];

        let mut buf = Vec::new();
        let mut xw = XlsxWriter::new();
        xw.begin(&mut buf, &cols).unwrap();
        xw.rows(&mut buf, &rows).unwrap();
        xw.finish(&mut buf).unwrap();

        let mut wb: Xlsx<_> = open_workbook_from_rs(Cursor::new(buf)).unwrap();
        let range = wb.worksheet_range("Data").unwrap();
        assert_eq!(range.height(), 2);
        assert_eq!(range.width(), 5);
        assert_eq!(range.get((0, 0)), Some(&Data::String("id".into())));
        assert_eq!(range.get((1, 0)), Some(&Data::Float(42.0)));
        assert_eq!(
            range.get((1, 1)),
            Some(&Data::String("A & <B> \"quoted\"".into()))
        );
        assert_eq!(range.get((1, 2)), Some(&Data::Bool(true)));
        assert_eq!(range.get((1, 3)), Some(&Data::Float(3.5)));
        assert_eq!(range.get((1, 4)), Some(&Data::Empty));
    }

    #[test]
    fn excel_cell_ref_handles_multi_letter_columns() {
        assert_eq!(excel_cell_ref(0, 1), "A1");
        assert_eq!(excel_cell_ref(25, 2), "Z2");
        assert_eq!(excel_cell_ref(26, 3), "AA3");
        assert_eq!(excel_cell_ref(27, 4), "AB4");
    }
}
