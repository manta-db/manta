//! Reads the first worksheet of an Excel `.xlsx` workbook for import.

use crate::i18n::tr;
use crate::trf;
use std::path::Path;

use calamine::{Data, Reader, Xlsx, open_workbook};

use super::RawCell;

/// Header names and data rows of a worksheet.
#[derive(Debug, Clone, PartialEq)]
pub struct Sheet {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<RawCell>>,
}

/// Reads the first worksheet. Its first non-empty row names the columns (blank names become
/// `col_N`); fully empty rows are skipped and every row is padded to the header's width.
pub fn read_first_sheet(path: &Path) -> Result<Sheet, String> {
    let mut book: Xlsx<_> =
        open_workbook(path).map_err(|e| trf!("Cannot open Excel file: {err}", err = e))?;
    let range = book
        .worksheet_range_at(0)
        .ok_or(tr("The workbook has no worksheets"))?
        .map_err(|e| trf!("Cannot read the first worksheet: {err}", err = e))?;
    let mut rows = range
        .rows()
        .filter(|row| row.iter().any(|c| !matches!(c, Data::Empty)));
    let header = rows.next().ok_or(tr("The first worksheet is empty"))?;
    // Trailing blank header cells are only formatting, not columns.
    let width = header
        .iter()
        .rposition(|c| !cell_text(c).trim().is_empty())
        .map_or(0, |i| i + 1);
    let columns: Vec<String> = header[..width]
        .iter()
        .enumerate()
        .map(|(i, c)| match cell_text(c).trim() {
            "" => format!("col_{}", i + 1),
            name => name.to_string(),
        })
        .collect();
    let rows = rows
        .map(|row| {
            (0..width)
                .map(|i| row.get(i).map_or(RawCell::Null, to_raw))
                .collect()
        })
        .collect();
    Ok(Sheet { columns, rows })
}

fn to_raw(cell: &Data) -> RawCell {
    match cell {
        Data::Empty => RawCell::Null,
        Data::Int(i) => RawCell::Int(*i),
        // Excel stores whole numbers as floats; keep them integers for INTEGER columns.
        Data::Float(f) if f.fract() == 0.0 && f.abs() < 9.0e15 => RawCell::Int(*f as i64),
        Data::Float(f) => RawCell::Float(*f),
        Data::Bool(b) => RawCell::Bool(*b),
        Data::String(_)
        | Data::DateTime(_)
        | Data::DateTimeIso(_)
        | Data::DurationIso(_)
        | Data::Error(_) => RawCell::Text(cell_text(cell)),
    }
}

/// A cell as text; dates become ISO 8601 (`2024-03-01` or `2024-03-01 09:30:00`).
fn cell_text(cell: &Data) -> String {
    match cell {
        Data::DateTime(dt) if dt.is_datetime() => match dt.as_datetime() {
            Some(t) if t.time() == chrono::NaiveTime::MIN => t.date().to_string(),
            Some(t) => t.format("%Y-%m-%d %H:%M:%S").to_string(),
            None => dt.as_f64().to_string(),
        },
        Data::DateTime(dt) => dt.as_f64().to_string(),
        Data::Error(e) => format!("#{e:?}"),
        Data::Empty => String::new(),
        other => other.to_string(),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::io::Write;

    use super::*;

    /// Writes a minimal `.xlsx` whose first sheet holds `sheet_xml`'s `<sheetData>` rows.
    pub(crate) fn write_xlsx(path: &Path, sheet_data: &str) {
        let parts = [
            (
                "[Content_Types].xml",
                r#"<?xml version="1.0" encoding="UTF-8"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/><Override PartName="/xl/worksheets/sheet1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/><Override PartName="/xl/styles.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.styles+xml"/></Types>"#.to_string(),
            ),
            (
                "_rels/.rels",
                r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#.to_string(),
            ),
            (
                "xl/workbook.xml",
                r#"<?xml version="1.0" encoding="UTF-8"?><workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Orders" sheetId="1" r:id="rId1"/></sheets></workbook>"#.to_string(),
            ),
            (
                "xl/_rels/workbook.xml.rels",
                r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/><Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="styles.xml"/></Relationships>"#.to_string(),
            ),
            (
                // Style 1 is the built-in date format 14 (m/d/yyyy).
                "xl/styles.xml",
                r#"<?xml version="1.0" encoding="UTF-8"?><styleSheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><cellXfs count="2"><xf numFmtId="0"/><xf numFmtId="14" applyNumberFormat="1"/></cellXfs></styleSheet>"#.to_string(),
            ),
            (
                "xl/worksheets/sheet1.xml",
                format!(
                    r#"<?xml version="1.0" encoding="UTF-8"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData>{sheet_data}</sheetData></worksheet>"#
                ),
            ),
        ];
        let mut zip = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        for (name, body) in parts {
            zip.start_file(name, opts).unwrap();
            zip.write_all(body.as_bytes()).unwrap();
        }
        zip.finish().unwrap();
    }

    fn s(r: &str, text: &str) -> String {
        format!(r#"<c r="{r}" t="inlineStr"><is><t>{text}</t></is></c>"#)
    }

    #[test]
    fn reads_header_numbers_dates_and_blanks() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("orders.xlsx");
        let rows = [
            // A blank leading row is skipped; the header has a blank name and a trailing blank.
            r#"<row r="1"></row>"#.to_string(),
            format!(
                r#"<row r="2">{}{}<c r="C2"/>{}<c r="E2" t="inlineStr"><is><t> </t></is></c></row>"#,
                s("A2", "id"),
                s("B2", "customer"),
                s("D2", "placed")
            ),
            format!(
                r#"<row r="3"><c r="A3"><v>1</v></c>{}<c r="C3"><v>2.5</v></c><c r="D3" s="1"><v>45352</v></c></row>"#,
                s("B3", "Alice")
            ),
            r#"<row r="4"><c r="A4"><v>2</v></c><c r="C4" t="b"><v>1</v></c></row>"#.to_string(),
        ];
        write_xlsx(&path, &rows.concat());

        let sheet = read_first_sheet(&path).unwrap();
        assert_eq!(sheet.columns, ["id", "customer", "col_3", "placed"]);
        assert_eq!(
            sheet.rows,
            vec![
                vec![
                    RawCell::Int(1),
                    RawCell::Text("Alice".into()),
                    RawCell::Float(2.5),
                    RawCell::Text("2024-03-01".into()),
                ],
                vec![
                    RawCell::Int(2),
                    RawCell::Null,
                    RawCell::Bool(true),
                    RawCell::Null
                ],
            ]
        );
    }

    #[test]
    fn sample_and_stream_agree_and_report_progress() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicU64, Ordering};

        use crate::import::tabular::{TabularStream, sample_file};
        use crate::import::{CsvImportOptions, DataFormat};

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.xlsx");
        let body: String = std::iter::once(format!(r#"<row r="1">{}</row>"#, s("A1", "n")))
            .chain((2..=4).map(|r| format!(r#"<row r="{r}"><c r="A{r}"><v>{r}</v></c></row>"#)))
            .collect();
        write_xlsx(&path, &body);

        let opts = CsvImportOptions::default();
        let sample = sample_file(&path, DataFormat::Xlsx, opts, 2).unwrap();
        assert_eq!(sample.columns, ["n"]);
        assert_eq!(sample.rows.len(), 2);

        let bytes = Arc::new(AtomicU64::new(0));
        let rows: Vec<_> =
            TabularStream::open(&path, DataFormat::Xlsx, opts, sample.columns, bytes.clone())
                .unwrap()
                .map(Result::unwrap)
                .collect();
        assert_eq!(
            rows.iter().map(|r| r.row_number).collect::<Vec<_>>(),
            [1, 2, 3]
        );
        assert_eq!(rows[2].cells, [RawCell::Int(4)]);
        assert_eq!(rows[2].raw_fields, ["4"]);
        assert_eq!(
            bytes.load(Ordering::Relaxed),
            std::fs::metadata(&path).unwrap().len()
        );

        let renamed = TabularStream::open(&path, DataFormat::Xlsx, opts, vec!["x".into()], bytes);
        assert!(renamed.is_err());
    }

    #[test]
    fn empty_or_broken_workbooks_explain_why() {
        let dir = tempfile::tempdir().unwrap();
        let empty = dir.path().join("empty.xlsx");
        write_xlsx(&empty, "");
        assert_eq!(
            read_first_sheet(&empty).unwrap_err(),
            "The first worksheet is empty"
        );

        let broken = dir.path().join("broken.xlsx");
        std::fs::write(&broken, b"PK not really").unwrap();
        assert!(
            read_first_sheet(&broken)
                .unwrap_err()
                .starts_with("Cannot open Excel file")
        );
    }
}
