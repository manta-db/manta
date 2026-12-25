//! Streaming CSV/TSV, JSON array, and JSONL readers plus 200-row sampling.

use std::fs::File;
use std::io::{self, BufRead, BufReader, Read};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use super::detect::strip_bom;
use super::{CsvImportOptions, DataFormat, RawCell, SampledData};

/// One valid parsed data row from a tabular stream.
#[derive(Debug, Clone, PartialEq)]
pub struct ParsedRow {
    pub row_number: u64,
    pub cells: Vec<RawCell>,
    /// Original raw text fields (for failed-rows CSV export).
    pub raw_fields: Vec<String>,
}

/// A malformed row encountered while streaming (e.g. ragged CSV row or bad JSON object).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RowParseError {
    pub row_number: u64,
    pub raw_fields: Vec<String>,
    pub error: String,
}

/// `Read` adapter that tracks total bytes read into an `AtomicU64` and optionally strips a
/// leading UTF-8 BOM (`0xEF 0xBB 0xBF`) on the very first read.
pub struct CountingBomReader<R> {
    inner: R,
    bytes_read: Arc<AtomicU64>,
    checked_bom: bool,
    pending: [u8; 3],
    pending_pos: usize,
    pending_len: usize,
}

impl<R: Read> CountingBomReader<R> {
    pub fn new(inner: R, bytes_read: Arc<AtomicU64>) -> Self {
        Self {
            inner,
            bytes_read,
            checked_bom: false,
            pending: [0; 3],
            pending_pos: 0,
            pending_len: 0,
        }
    }
}

impl<R: Read> Read for CountingBomReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        if !self.checked_bom {
            self.checked_bom = true;
            let mut first = [0u8; 3];
            let mut got = 0usize;
            while got < 3 {
                let n = self.inner.read(&mut first[got..])?;
                if n == 0 {
                    break;
                }
                self.bytes_read.fetch_add(n as u64, Ordering::Relaxed);
                got += n;
            }
            if !(got == 3 && first == [0xEF, 0xBB, 0xBF]) {
                self.pending[..got].copy_from_slice(&first[..got]);
                self.pending_len = got;
            }
        }
        if self.pending_pos < self.pending_len {
            let avail = self.pending_len - self.pending_pos;
            let take = avail.min(buf.len());
            buf[..take].copy_from_slice(&self.pending[self.pending_pos..self.pending_pos + take]);
            self.pending_pos += take;
            return Ok(take);
        }
        let n = self.inner.read(buf)?;
        self.bytes_read.fetch_add(n as u64, Ordering::Relaxed);
        Ok(n)
    }
}

fn json_to_raw(v: &serde_json::Value) -> RawCell {
    match v {
        serde_json::Value::Null => RawCell::Null,
        serde_json::Value::Bool(b) => RawCell::Bool(*b),
        serde_json::Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                RawCell::Int(i)
            } else if let Some(f) = n.as_f64() {
                RawCell::Float(f)
            } else {
                RawCell::Text(n.to_string())
            }
        }
        serde_json::Value::String(s) => RawCell::Text(s.clone()),
        serde_json::Value::Array(_) | serde_json::Value::Object(_) => RawCell::Json(v.clone()),
    }
}

fn raw_cell_to_string(cell: &RawCell) -> String {
    match cell {
        RawCell::Null => String::new(),
        RawCell::Bool(b) => b.to_string(),
        RawCell::Int(i) => i.to_string(),
        RawCell::Float(f) => f.to_string(),
        RawCell::Text(s) => s.clone(),
        RawCell::Json(v) => v.to_string(),
    }
}

/// Samples up to `max_rows` data rows from `path` for preview, mapping, and type inference.
pub fn sample_file(
    path: &Path,
    format: DataFormat,
    csv_opts: CsvImportOptions,
    max_rows: usize,
) -> Result<SampledData, String> {
    let max_rows = max_rows.max(1);
    match format {
        DataFormat::Csv | DataFormat::Tsv => sample_delimited(path, csv_opts, max_rows),
        DataFormat::JsonArray => sample_json_array(path, max_rows),
        DataFormat::JsonLines => sample_jsonl(path, max_rows),
        DataFormat::Xlsx => {
            let sheet = super::xlsx::read_first_sheet(path)?;
            let rows = sheet.rows.into_iter().take(max_rows).collect();
            Ok(SampledData {
                columns: sheet.columns,
                rows,
                malformed_in_sample: Vec::new(),
            })
        }
    }
}

fn sample_delimited(
    path: &Path,
    csv_opts: CsvImportOptions,
    max_rows: usize,
) -> Result<SampledData, String> {
    let f = File::open(path).map_err(|e| format!("Cannot open file: {e}"))?;
    let reader = CountingBomReader::new(f, Arc::new(AtomicU64::new(0)));
    let mut rdr = csv::ReaderBuilder::new()
        .delimiter(csv_opts.delimiter.byte())
        .has_headers(false)
        .flexible(true)
        .from_reader(reader);

    let mut records = rdr.records();
    let mut columns: Vec<String> = Vec::new();
    let mut rows: Vec<Vec<RawCell>> = Vec::new();
    let mut malformed = Vec::new();
    let mut row_num = 0u64;

    if csv_opts.has_header {
        let Some(first) = records.next() else {
            return Err("CSV file is empty".into());
        };
        let rec = first.map_err(|e| format!("Failed to read header row: {e}"))?;
        if rec.is_empty() {
            return Err("CSV header row is empty".into());
        }
        columns = rec
            .iter()
            .enumerate()
            .map(|(i, s)| {
                let s = if i == 0 { strip_bom(s) } else { s };
                let s = s.trim();
                if s.is_empty() {
                    format!("col_{}", i + 1)
                } else {
                    s.to_string()
                }
            })
            .collect();
    }

    for rec_res in records {
        if rows.len() + malformed.len() >= max_rows {
            break;
        }
        row_num += 1;
        match rec_res {
            Err(e) => malformed.push((row_num, e.to_string())),
            Ok(rec) => {
                if columns.is_empty() {
                    if rec.is_empty() || (rec.len() == 1 && rec[0].trim().is_empty()) {
                        row_num -= 1;
                        continue;
                    }
                    columns = (1..=rec.len()).map(|i| format!("col_{i}")).collect();
                }
                if rec.len() != columns.len() {
                    malformed.push((
                        row_num,
                        format!(
                            "Row {} has {} fields, expected {}",
                            row_num,
                            rec.len(),
                            columns.len()
                        ),
                    ));
                    continue;
                }
                let cells = rec
                    .iter()
                    .map(|s| {
                        let s = if csv_opts.trim { s.trim() } else { s };
                        if csv_opts.null_empty && s.is_empty() {
                            RawCell::Null
                        } else {
                            RawCell::Text(s.to_string())
                        }
                    })
                    .collect();
                rows.push(cells);
            }
        }
    }

    if columns.is_empty() {
        return Err("File contains no columns".into());
    }
    Ok(SampledData {
        columns,
        rows,
        malformed_in_sample: malformed,
    })
}

fn sample_json_array(path: &Path, max_rows: usize) -> Result<SampledData, String> {
    let f = File::open(path).map_err(|e| format!("Cannot open file: {e}"))?;
    let mut stream = JsonArrayObjectIter::new(BufReader::new(CountingBomReader::new(
        f,
        Arc::new(AtomicU64::new(0)),
    )))?;
    collect_json_sample(&mut stream, max_rows)
}

fn sample_jsonl(path: &Path, max_rows: usize) -> Result<SampledData, String> {
    let f = File::open(path).map_err(|e| format!("Cannot open file: {e}"))?;
    let mut stream = JsonLinesObjectIter::new(BufReader::new(CountingBomReader::new(
        f,
        Arc::new(AtomicU64::new(0)),
    )));
    collect_json_sample(&mut stream, max_rows)
}

fn collect_json_sample(
    iter: &mut dyn Iterator<Item = Result<(u64, serde_json::Map<String, serde_json::Value>), RowParseError>>,
    max_rows: usize,
) -> Result<SampledData, String> {
    let mut columns: Vec<String> = Vec::new();
    let mut raw_objects: Vec<serde_json::Map<String, serde_json::Value>> = Vec::new();
    let mut malformed = Vec::new();

    for item in iter.take(max_rows) {
        match item {
            Ok((_row_num, map)) => {
                for key in map.keys() {
                    if !columns.iter().any(|c| c == key) {
                        columns.push(key.clone());
                    }
                }
                raw_objects.push(map);
            }
            Err(err) => malformed.push((err.row_number, err.error)),
        }
    }
    if columns.is_empty() {
        return Err("No JSON object rows found in file".into());
    }
    let rows = raw_objects
        .iter()
        .map(|map| {
            columns
                .iter()
                .map(|col| map.get(col).map(json_to_raw).unwrap_or(RawCell::Null))
                .collect()
        })
        .collect();
    Ok(SampledData {
        columns,
        rows,
        malformed_in_sample: malformed,
    })
}

/// Streaming byte-level iterator that reads elements of a top-level JSON array one object at a
/// time without loading the whole array into memory.
struct JsonArrayObjectIter<R: BufRead> {
    reader: R,
    row_number: u64,
    finished: bool,
    started: bool,
}

impl<R: BufRead> JsonArrayObjectIter<R> {
    fn new(mut reader: R) -> Result<Self, String> {
        skip_ws(&mut reader).map_err(|e| format!("Failed reading JSON: {e}"))?;
        let first = peek_byte(&mut reader).map_err(|e| format!("Failed reading JSON: {e}"))?;
        if first != Some(b'[') {
            return Err("Expected JSON array starting with '['".into());
        }
        consume_byte(&mut reader);
        Ok(Self {
            reader,
            row_number: 0,
            finished: false,
            started: false,
        })
    }
}

impl<R: BufRead> Iterator for JsonArrayObjectIter<R> {
    type Item = Result<(u64, serde_json::Map<String, serde_json::Value>), RowParseError>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.finished {
            return None;
        }
        if let Err(e) = skip_ws(&mut self.reader) {
            self.finished = true;
            self.row_number += 1;
            return Some(Err(RowParseError {
                row_number: self.row_number,
                raw_fields: Vec::new(),
                error: e.to_string(),
            }));
        }
        match peek_byte(&mut self.reader) {
            Ok(Some(b']')) | Ok(None) => {
                self.finished = true;
                return None;
            }
            Ok(Some(b',')) if self.started => {
                consume_byte(&mut self.reader);
                if let Err(e) = skip_ws(&mut self.reader) {
                    self.finished = true;
                    self.row_number += 1;
                    return Some(Err(RowParseError {
                        row_number: self.row_number,
                        raw_fields: Vec::new(),
                        error: e.to_string(),
                    }));
                }
            }
            Ok(Some(_)) => {}
            Err(e) => {
                self.finished = true;
                self.row_number += 1;
                return Some(Err(RowParseError {
                    row_number: self.row_number,
                    raw_fields: Vec::new(),
                    error: e.to_string(),
                }));
            }
        }
        self.started = true;
        self.row_number += 1;
        let row_num = self.row_number;

        match read_one_json_value(&mut self.reader) {
            Ok(raw_text) => match serde_json::from_str::<serde_json::Value>(&raw_text) {
                Ok(serde_json::Value::Object(map)) => Some(Ok((row_num, map))),
                Ok(_) => Some(Err(RowParseError {
                    row_number: row_num,
                    raw_fields: vec![raw_text],
                    error: format!("Row {row_num} is not a JSON object"),
                })),
                Err(e) => Some(Err(RowParseError {
                    row_number: row_num,
                    raw_fields: vec![raw_text],
                    error: format!("Row {row_num}: invalid JSON: {e}"),
                })),
            },
            Err(e) => {
                self.finished = true;
                Some(Err(RowParseError {
                    row_number: row_num,
                    raw_fields: Vec::new(),
                    error: format!("Row {row_num}: {e}"),
                }))
            }
        }
    }
}

struct JsonLinesObjectIter<R: BufRead> {
    reader: R,
    row_number: u64,
    buf: String,
}

impl<R: BufRead> JsonLinesObjectIter<R> {
    fn new(reader: R) -> Self {
        Self {
            reader,
            row_number: 0,
            buf: String::new(),
        }
    }
}

impl<R: BufRead> Iterator for JsonLinesObjectIter<R> {
    type Item = Result<(u64, serde_json::Map<String, serde_json::Value>), RowParseError>;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            self.buf.clear();
            match self.reader.read_line(&mut self.buf) {
                Ok(0) => return None,
                Ok(_) => {
                    let trimmed = self.buf.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    self.row_number += 1;
                    let row_num = self.row_number;
                    match serde_json::from_str::<serde_json::Value>(trimmed) {
                        Ok(serde_json::Value::Object(map)) => return Some(Ok((row_num, map))),
                        Ok(_) => {
                            return Some(Err(RowParseError {
                                row_number: row_num,
                                raw_fields: vec![trimmed.to_string()],
                                error: format!("Row {row_num} is not a JSON object"),
                            }));
                        }
                        Err(e) => {
                            return Some(Err(RowParseError {
                                row_number: row_num,
                                raw_fields: vec![trimmed.to_string()],
                                error: format!("Row {row_num}: invalid JSON: {e}"),
                            }));
                        }
                    }
                }
                Err(e) => {
                    self.row_number += 1;
                    return Some(Err(RowParseError {
                        row_number: self.row_number,
                        raw_fields: Vec::new(),
                        error: e.to_string(),
                    }));
                }
            }
        }
    }
}

fn peek_byte<R: BufRead>(r: &mut R) -> io::Result<Option<u8>> {
    let buf = r.fill_buf()?;
    Ok(buf.first().copied())
}

fn consume_byte<R: BufRead>(r: &mut R) {
    r.consume(1);
}

fn skip_ws<R: BufRead>(r: &mut R) -> io::Result<()> {
    loop {
        let buf = r.fill_buf()?;
        let len = buf.len();
        if len == 0 {
            return Ok(());
        }
        let n = buf
            .iter()
            .take_while(|b| matches!(b, b' ' | b'\t' | b'\r' | b'\n'))
            .count();
        if n > 0 {
            r.consume(n);
        }
        if n < len {
            return Ok(());
        }
    }
}

/// Reads one balanced JSON value (object, array, string, or primitive) from `r`.
fn read_one_json_value<R: BufRead>(r: &mut R) -> io::Result<String> {
    let mut out = Vec::new();
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    let mut started = false;

    loop {
        let buf = r.fill_buf()?;
        if buf.is_empty() {
            break;
        }
        let mut consumed = 0usize;
        let mut done = false;
        for &b in buf {
            if !started {
                started = true;
                out.push(b);
                consumed += 1;
                match b {
                    b'{' | b'[' => depth = 1,
                    b'"' => in_string = true,
                    _ => {}
                }
                continue;
            }
            if in_string {
                out.push(b);
                consumed += 1;
                if escaped {
                    escaped = false;
                } else if b == b'\\' {
                    escaped = true;
                } else if b == b'"' {
                    in_string = false;
                    if depth == 0 {
                        done = true;
                        break;
                    }
                }
            } else if depth > 0 {
                out.push(b);
                consumed += 1;
                match b {
                    b'"' => in_string = true,
                    b'{' | b'[' => depth += 1,
                    b'}' | b']' => {
                        depth -= 1;
                        if depth == 0 {
                            done = true;
                            break;
                        }
                    }
                    _ => {}
                }
            } else {
                // Primitive (number, bool, null) ends before comma, `]`, or whitespace.
                if matches!(b, b',' | b']' | b' ' | b'\t' | b'\r' | b'\n') {
                    done = true;
                    break;
                }
                out.push(b);
                consumed += 1;
            }
        }
        r.consume(consumed);
        if done {
            break;
        }
    }

    if out.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "unexpected EOF while reading JSON element",
        ));
    }
    String::from_utf8(out).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

enum StreamKind {
    Csv {
        records: csv::StringRecordsIntoIter<CountingBomReader<File>>,
        opts: CsvImportOptions,
        expected_len: usize,
        row_number: u64,
        seen_data: bool,
    },
    JsonArray {
        iter: JsonArrayObjectIter<BufReader<CountingBomReader<File>>>,
        columns: Vec<String>,
    },
    JsonLines {
        iter: JsonLinesObjectIter<BufReader<CountingBomReader<File>>>,
        columns: Vec<String>,
    },
    RawJsonArray {
        iter: JsonArrayObjectIter<BufReader<CountingBomReader<File>>>,
    },
    RawJsonLines {
        iter: JsonLinesObjectIter<BufReader<CountingBomReader<File>>>,
    },
    /// An Excel sheet, read whole up front (the format has no row-by-row reader).
    Rows {
        rows: std::iter::Zip<std::ops::RangeFrom<u64>, std::vec::IntoIter<Vec<RawCell>>>,
    },
}

/// Bounded-memory streaming iterator over data rows.
pub struct TabularStream {
    inner: StreamKind,
}

impl TabularStream {
    pub fn open(
        path: &Path,
        format: DataFormat,
        csv_opts: CsvImportOptions,
        expected_columns: Vec<String>,
        bytes_read: Arc<AtomicU64>,
    ) -> Result<Self, String> {
        if format == DataFormat::Xlsx {
            let sheet = super::xlsx::read_first_sheet(path)?;
            if sheet.columns != expected_columns {
                return Err("The sheet's columns changed since it was previewed".into());
            }
            let size = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
            bytes_read.fetch_add(size, Ordering::Relaxed);
            return Ok(Self {
                inner: StreamKind::Rows {
                    rows: (1..).zip(sheet.rows),
                },
            });
        }
        let f = File::open(path).map_err(|e| format!("Cannot open file: {e}"))?;
        let counting = CountingBomReader::new(f, bytes_read);
        let inner = match format {
            DataFormat::Csv | DataFormat::Tsv => {
                let rdr = csv::ReaderBuilder::new()
                    .delimiter(csv_opts.delimiter.byte())
                    .has_headers(false)
                    .flexible(true)
                    .from_reader(counting);
                let mut records = rdr.into_records();
                if csv_opts.has_header {
                    let _ = records.next();
                }
                StreamKind::Csv {
                    records,
                    opts: csv_opts,
                    expected_len: expected_columns.len(),
                    row_number: 0,
                    seen_data: csv_opts.has_header,
                }
            }
            DataFormat::JsonArray => StreamKind::JsonArray {
                iter: JsonArrayObjectIter::new(BufReader::new(counting))?,
                columns: expected_columns,
            },
            DataFormat::JsonLines => StreamKind::JsonLines {
                iter: JsonLinesObjectIter::new(BufReader::new(counting)),
                columns: expected_columns,
            },
            DataFormat::Xlsx => unreachable!("Excel sheets are read above"),
        };
        Ok(Self { inner })
    }

    /// Streams raw JSON objects from a JSON array or NDJSON file without projecting
    /// onto sampled keys — each yielded row has a single `RawCell::Json` cell.
    pub fn open_raw_json(
        path: &Path,
        format: DataFormat,
        bytes_read: Arc<AtomicU64>,
    ) -> Result<Self, String> {
        let f = File::open(path).map_err(|e| format!("Cannot open file: {e}"))?;
        let counting = CountingBomReader::new(f, bytes_read);
        let inner = match format {
            DataFormat::JsonArray => StreamKind::RawJsonArray {
                iter: JsonArrayObjectIter::new(BufReader::new(counting))?,
            },
            DataFormat::JsonLines => StreamKind::RawJsonLines {
                iter: JsonLinesObjectIter::new(BufReader::new(counting)),
            },
            _ => {
                return Err(format!(
                    "Raw document stream requires JSON or JSONL, got {}",
                    format.label()
                ));
            }
        };
        Ok(Self { inner })
    }
}

fn map_raw_json_row(
    row_number: u64,
    map: serde_json::Map<String, serde_json::Value>,
) -> ParsedRow {
    let val = serde_json::Value::Object(map);
    let raw = serde_json::to_string(&val).unwrap_or_default();
    ParsedRow {
        row_number,
        cells: vec![RawCell::Json(val)],
        raw_fields: vec![raw],
    }
}

fn map_json_row(
    row_number: u64,
    map: serde_json::Map<String, serde_json::Value>,
    columns: &[String],
) -> ParsedRow {
    let cells: Vec<RawCell> = columns
        .iter()
        .map(|col| map.get(col).map(json_to_raw).unwrap_or(RawCell::Null))
        .collect();
    let raw_fields = cells.iter().map(raw_cell_to_string).collect();
    ParsedRow {
        row_number,
        cells,
        raw_fields,
    }
}

impl Iterator for TabularStream {
    type Item = Result<ParsedRow, RowParseError>;

    fn next(&mut self) -> Option<Self::Item> {
        match &mut self.inner {
            StreamKind::Csv {
                records,
                opts,
                expected_len,
                row_number,
                seen_data,
            } => loop {
                let rec_res = records.next()?;
                if let Ok(rec) = &rec_res
                    && !*seen_data
                    && (rec.is_empty() || (rec.len() == 1 && rec[0].trim().is_empty()))
                {
                    continue;
                }
                *seen_data = true;
                *row_number += 1;
                let rn = *row_number;
                return match rec_res {
                    Err(e) => Some(Err(RowParseError {
                        row_number: rn,
                        raw_fields: Vec::new(),
                        error: format!("Row {rn}: {e}"),
                    })),
                    Ok(rec) => {
                        let raw_fields: Vec<String> = rec.iter().map(str::to_string).collect();
                        if rec.len() != *expected_len {
                            return Some(Err(RowParseError {
                                row_number: rn,
                                raw_fields,
                                error: format!(
                                    "Row {} has {} fields, expected {}",
                                    rn,
                                    rec.len(),
                                    *expected_len
                                ),
                            }));
                        }
                        let cells = raw_fields
                            .iter()
                            .map(|s| {
                                let s = if opts.trim { s.trim() } else { s.as_str() };
                                if opts.null_empty && s.is_empty() {
                                    RawCell::Null
                                } else {
                                    RawCell::Text(s.to_string())
                                }
                            })
                            .collect();
                        Some(Ok(ParsedRow {
                            row_number: rn,
                            cells,
                            raw_fields,
                        }))
                    }
                };
            },
            StreamKind::JsonArray { iter, columns } => iter
                .next()
                .map(|res| res.map(|(rn, map)| map_json_row(rn, map, columns))),
            StreamKind::JsonLines { iter, columns } => iter
                .next()
                .map(|res| res.map(|(rn, map)| map_json_row(rn, map, columns))),
            StreamKind::RawJsonArray { iter } => iter
                .next()
                .map(|res| res.map(|(rn, map)| map_raw_json_row(rn, map))),
            StreamKind::RawJsonLines { iter } => iter
                .next()
                .map(|res| res.map(|(rn, map)| map_raw_json_row(rn, map))),
            StreamKind::Rows { rows } => rows.next().map(|(row_number, cells)| {
                let raw_fields = cells.iter().map(raw_cell_to_string).collect();
                Ok(ParsedRow {
                    row_number,
                    cells,
                    raw_fields,
                })
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::Ordering;

    use tempfile::TempDir;

    use super::*;
    use crate::export::Delimiter;

    #[test]
    fn csv_ragged_rows_report_row_errors_instead_of_padding_or_dropping() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("ragged.csv");
        std::fs::write(&path, "a,b,c\n1,2,3\n4,5\n6,7,8,9\n10,11,12\n").unwrap();

        let opts = CsvImportOptions::default();
        let sample = sample_file(&path, DataFormat::Csv, opts, 200).unwrap();
        assert_eq!(sample.columns, vec!["a", "b", "c"]);
        assert_eq!(sample.rows.len(), 2);
        assert_eq!(sample.malformed_in_sample.len(), 2);

        let bytes = Arc::new(AtomicU64::new(0));
        let stream =
            TabularStream::open(&path, DataFormat::Csv, opts, sample.columns, bytes.clone())
                .unwrap();
        let items: Vec<_> = stream.collect();
        assert_eq!(items.len(), 4);
        assert!(items[0].is_ok());
        let err_short = items[1].as_ref().unwrap_err();
        assert_eq!(err_short.row_number, 2);
        assert!(err_short.error.contains("2 fields, expected 3"));
        let err_long = items[2].as_ref().unwrap_err();
        assert_eq!(err_long.row_number, 3);
        assert!(err_long.error.contains("4 fields, expected 3"));
        assert!(items[3].is_ok());
        assert!(bytes.load(Ordering::Relaxed) > 0);
    }

    #[test]
    fn csv_headerless_uses_first_row_width_and_col_names() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("nohdr.csv");
        std::fs::write(&path, "\u{feff}10;alice\n20;bob\n").unwrap();
        let opts = CsvImportOptions {
            delimiter: Delimiter::Semicolon,
            has_header: false,
            null_empty: true,
            trim: false,
        };
        let sample = sample_file(&path, DataFormat::Csv, opts, 200).unwrap();
        assert_eq!(sample.columns, vec!["col_1", "col_2"]);
        assert_eq!(sample.rows.len(), 2);
    }

    #[test]
    fn json_array_and_jsonl_stream_heterogeneous_keys_and_nested_values() {
        let dir = TempDir::new().unwrap();
        let arr_path = dir.path().join("arr.json");
        std::fs::write(
            &arr_path,
            r#"[
              {"id": 1, "name": "a", "meta": {"k": [1, 2]}},
              {"id": 2, "extra": true}
            ]"#,
        )
        .unwrap();
        let sample = sample_file(
            &arr_path,
            DataFormat::JsonArray,
            CsvImportOptions::default(),
            200,
        )
        .unwrap();
        assert_eq!(sample.columns, vec!["id", "name", "meta", "extra"]);
        assert_eq!(sample.rows.len(), 2);
        assert_eq!(sample.rows[1][1], RawCell::Null);
        assert!(matches!(sample.rows[0][2], RawCell::Json(_)));

        let bytes = Arc::new(AtomicU64::new(0));
        let rows: Vec<_> = TabularStream::open(
            &arr_path,
            DataFormat::JsonArray,
            CsvImportOptions::default(),
            sample.columns,
            bytes,
        )
        .unwrap()
        .collect();
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().all(|r| r.is_ok()));

        let jl_path = dir.path().join("lines.jsonl");
        std::fs::write(&jl_path, "{\"id\":1}\n\n[1,2,3]\n{\"id\":2}\n").unwrap();
        let s2 = sample_file(
            &jl_path,
            DataFormat::JsonLines,
            CsvImportOptions::default(),
            200,
        )
        .unwrap();
        assert_eq!(s2.columns, vec!["id"]);
        let bytes2 = Arc::new(AtomicU64::new(0));
        let items: Vec<_> = TabularStream::open(
            &jl_path,
            DataFormat::JsonLines,
            CsvImportOptions::default(),
            s2.columns,
            bytes2,
        )
        .unwrap()
        .collect();
        assert_eq!(items.len(), 3);
        assert!(items[0].is_ok());
        assert!(items[1].is_err());
        assert!(items[2].is_ok());
    }

    #[test]
    fn headerless_csv_leading_whitespace_lines_match_between_sample_and_stream() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("leading_ws.csv");
        std::fs::write(&path, "   \n10,alice\n20,bob\n").unwrap();
        let opts = CsvImportOptions {
            delimiter: Delimiter::Comma,
            has_header: false,
            null_empty: true,
            trim: false,
        };
        let sample = sample_file(&path, DataFormat::Csv, opts, 200).unwrap();
        assert_eq!(sample.columns, vec!["col_1", "col_2"]);
        let bytes = Arc::new(AtomicU64::new(0));
        let rows: Vec<_> = TabularStream::open(&path, DataFormat::Csv, opts, sample.columns, bytes)
            .unwrap()
            .collect();
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().all(|r| r.is_ok()), "got {rows:?}");
    }

    #[test]
    fn raw_json_stream_preserves_heterogeneous_keys_and_extjson() {
        let dir = TempDir::new().unwrap();
        let ndjson_path = dir.path().join("docs.ndjson");
        std::fs::write(
            &ndjson_path,
            "{\"_id\":{\"$oid\":\"507f1f77bcf86cd799439011\"},\"a\":1}\n\
             {\"b\":{\"nested\":[1,2]},\"extra_late_key\":true}\n",
        )
        .unwrap();
        let bytes = Arc::new(AtomicU64::new(0));
        let rows: Vec<_> = TabularStream::open_raw_json(
            &ndjson_path,
            DataFormat::JsonLines,
            bytes.clone(),
        )
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].cells.len(), 1);
        assert_eq!(
            rows[0].cells[0],
            RawCell::Json(serde_json::json!({"_id":{"$oid":"507f1f77bcf86cd799439011"},"a":1}))
        );
        assert_eq!(
            rows[1].cells[0],
            RawCell::Json(serde_json::json!({"b":{"nested":[1,2]},"extra_late_key":true}))
        );
        assert!(bytes.load(Ordering::Relaxed) > 0);
    }
}
