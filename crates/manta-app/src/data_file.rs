//! GPUI-free Data Files mode: open CSV, TSV, JSON, JSONL, or XLSX files directly into a grid
//! without any database connection, filter rows, find & replace text, remove exact duplicate rows,
//! inspect per-column statistics, and save back to the original format (XLSX opens read-only).

use crate::i18n::tr;
use crate::trf;
use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::BufWriter;
use std::path::{Path, PathBuf};

use manta_core::driver::{ColumnInfo, QueryResult, Value};

use crate::chart::value_as_f64;
use crate::export::csv::CsvWriter;
use crate::export::json::JsonWriter;
use crate::export::options::{CsvOptions, Delimiter, JsonOptions};
use crate::import::detect::probe_file;
use crate::import::tabular::sample_file;
use crate::import::{CsvImportOptions, DataFormat, ImportFileKind, RawCell};

/// Maximum rows loaded directly into the no-connection Data Files grid.
pub const MAX_DATA_FILE_ROWS: usize = 100_000;

/// Per-column summary statistics computed over the loaded rows.
#[derive(Debug, Clone, PartialEq)]
pub struct ColumnStats {
    pub name: String,
    pub total_rows: usize,
    pub null_count: usize,
    pub distinct_count: usize,
    pub numeric_count: usize,
    pub min_num: Option<f64>,
    pub max_num: Option<f64>,
    pub sum_num: Option<f64>,
    pub avg_num: Option<f64>,
    pub top_values: Vec<(String, usize)>,
}

/// An opened standalone data file (no database connection required).
#[derive(Debug, Clone)]
pub struct DataFileDoc {
    pub path: PathBuf,
    pub file_name: String,
    pub format: DataFormat,
    pub delimiter: Delimiter,
    /// Excel `.xlsx` files open read-only; CSV/TSV/JSON/JSONL can be edited and saved.
    pub read_only: bool,
    pub dirty: bool,
    pub result: QueryResult,
}

fn raw_cell_to_value(cell: RawCell) -> Value {
    match cell {
        RawCell::Null => Value::Null,
        RawCell::Bool(b) => Value::Bool(b),
        RawCell::Int(i) => Value::Int(i),
        RawCell::Float(f) => Value::Float(f),
        RawCell::Text(s) => Value::Text(s),
        RawCell::Json(j) => Value::Json(j),
    }
}

fn cell_text(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::Bool(b) => b.to_string(),
        Value::Int(i) => i.to_string(),
        Value::Float(f) => f.to_string(),
        Value::Text(s) => s.clone(),
        Value::Json(j) => j.to_string(),
        Value::Bytes(b) => String::from_utf8_lossy(b).into_owned(),
    }
}

impl DataFileDoc {
    /// Opens a CSV, TSV, JSON, JSONL, or XLSX file from disk into a [`DataFileDoc`].
    pub fn open(path: &Path) -> Result<Self, String> {
        let probe = probe_file(path, false)?;
        let ImportFileKind::Data(format) = probe.kind else {
            return Err(tr("SQL files cannot be opened in Data Files mode — open them in a Query tab instead.").into());
        };
        let delimiter = if format == DataFormat::Tsv {
            Delimiter::Tab
        } else {
            probe.detected_delimiter
        };
        let csv_opts = CsvImportOptions {
            delimiter,
            has_header: true,
            null_empty: true,
            trim: false,
        };
        // Request one extra row to detect truncation cleanly.
        let mut sampled = sample_file(path, format, csv_opts, MAX_DATA_FILE_ROWS + 1)?;
        let truncated = sampled.rows.len() > MAX_DATA_FILE_ROWS;
        if truncated {
            sampled.rows.truncate(MAX_DATA_FILE_ROWS);
        }
        let columns: Vec<ColumnInfo> = sampled
            .columns
            .into_iter()
            .map(|name| ColumnInfo {
                name,
                data_type: String::new(),
                nullable: true,
                is_primary_key: false,
                default_value: None,
                is_auto_generated: false,
                origin: None,
                is_generated: false,
                on_update_expr: None,
                enum_values: Vec::new(),
            })
            .collect();
        let rows: Vec<Vec<Value>> = sampled
            .rows
            .into_iter()
            .map(|r| r.into_iter().map(raw_cell_to_value).collect())
            .collect();
        let read_only = format == DataFormat::Xlsx;
        Ok(Self {
            path: path.to_path_buf(),
            file_name: probe.file_name,
            format,
            delimiter,
            read_only,
            dirty: false,
            result: QueryResult {
                columns,
                rows,
                truncated,
                ..Default::default()
            },
        })
    }

    /// Returns row indices matching `query` (case-insensitive substring match across any column,
    /// or `column:term` to scope to one column name).
    pub fn filtered_indices(&self, query: &str) -> Vec<usize> {
        let trimmed = query.trim();
        if trimmed.is_empty() {
            return (0..self.result.rows.len()).collect();
        }
        if let Some((col_spec, term)) = trimmed.split_once(':') {
            let term_l = term.trim().to_ascii_lowercase();
            if let Some(col_idx) = self
                .result
                .columns
                .iter()
                .position(|c| c.name.eq_ignore_ascii_case(col_spec.trim()))
            {
                return self
                    .result
                    .rows
                    .iter()
                    .enumerate()
                    .filter(|(_, row)| {
                        row.get(col_idx)
                            .is_some_and(|v| cell_text(v).to_ascii_lowercase().contains(&term_l))
                    })
                    .map(|(i, _)| i)
                    .collect();
            }
        }
        let needle = trimmed.to_ascii_lowercase();
        self.result
            .rows
            .iter()
            .enumerate()
            .filter(|(_, row)| {
                row.iter()
                    .any(|v| cell_text(v).to_ascii_lowercase().contains(&needle))
            })
            .map(|(i, _)| i)
            .collect()
    }

    /// Builds a [`QueryResult`] view containing only the rows in `indices` (for grid rendering).
    pub fn view_for_indices(&self, indices: &[usize]) -> QueryResult {
        QueryResult {
            columns: self.result.columns.clone(),
            rows: indices
                .iter()
                .filter_map(|&i| self.result.rows.get(i).cloned())
                .collect(),
            truncated: self.result.truncated,
            ..Default::default()
        }
    }

    /// Replaces occurrences of `find` with `replace` across all rows (or only `col` when `Some`).
    /// Returns how many cells were modified.
    pub fn find_and_replace(
        &mut self,
        find: &str,
        replace: &str,
        col: Option<usize>,
    ) -> Result<usize, String> {
        if self.read_only {
            return Err(tr("Excel files are read-only in Data Files mode.").into());
        }
        if find.is_empty() {
            return Ok(0);
        }
        let mut changed = 0usize;
        for row in &mut self.result.rows {
            for (ci, val) in row.iter_mut().enumerate() {
                if let Some(target) = col
                    && target != ci
                {
                    continue;
                }
                if matches!(val, Value::Null) {
                    continue;
                }
                let text = cell_text(val);
                if text.contains(find) {
                    let next = text.replace(find, replace);
                    *val = Value::Text(next);
                    changed += 1;
                }
            }
        }
        if changed > 0 {
            self.dirty = true;
        }
        Ok(changed)
    }

    /// Removes exact duplicate rows while preserving the first occurrence of each row.
    /// Returns how many duplicate rows were removed.
    pub fn deduplicate_rows(&mut self) -> Result<usize, String> {
        if self.read_only {
            return Err(tr("Excel files are read-only in Data Files mode.").into());
        }
        let before = self.result.rows.len();
        let mut seen: HashSet<Vec<String>> = HashSet::with_capacity(before);
        self.result.rows.retain(|row| {
            let key: Vec<String> = row
                .iter()
                .map(|v| match v {
                    Value::Null => "\0NULL".into(),
                    other => cell_text(other),
                })
                .collect();
            seen.insert(key)
        });
        let removed = before - self.result.rows.len();
        if removed > 0 {
            self.dirty = true;
        }
        Ok(removed)
    }

    /// Computes summary statistics for column `col_idx`.
    pub fn column_stats(&self, col_idx: usize) -> Option<ColumnStats> {
        let info = self.result.columns.get(col_idx)?;
        let total_rows = self.result.rows.len();
        let mut null_count = 0usize;
        let mut freq: HashMap<String, usize> = HashMap::new();
        let mut numeric_count = 0usize;
        let mut min_num = f64::INFINITY;
        let mut max_num = f64::NEG_INFINITY;
        let mut sum_num = 0.0_f64;

        for row in &self.result.rows {
            match row.get(col_idx) {
                None | Some(Value::Null) => null_count += 1,
                Some(v) => {
                    let text = cell_text(v);
                    *freq.entry(text).or_insert(0) += 1;
                    if let Some(n) = value_as_f64(v) {
                        numeric_count += 1;
                        min_num = min_num.min(n);
                        max_num = max_num.max(n);
                        sum_num += n;
                    }
                }
            }
        }

        let distinct_count = freq.len();
        let mut top_values: Vec<(String, usize)> = freq.into_iter().collect();
        top_values.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        top_values.truncate(3);

        Some(ColumnStats {
            name: info.name.clone(),
            total_rows,
            null_count,
            distinct_count,
            numeric_count,
            min_num: (numeric_count > 0).then_some(min_num),
            max_num: (numeric_count > 0).then_some(max_num),
            sum_num: (numeric_count > 0).then_some(sum_num),
            avg_num: (numeric_count > 0).then_some(sum_num / numeric_count as f64),
            top_values,
        })
    }

    /// Infers a writable [`DataFormat`] and [`Delimiter`] from a target save path extension.
    pub fn format_from_save_path(path: &Path) -> (DataFormat, Delimiter) {
        let ext = path
            .extension()
            .and_then(|s| s.to_str())
            .map(|s| s.to_ascii_lowercase());
        match ext.as_deref() {
            Some("tsv") => (DataFormat::Tsv, Delimiter::Tab),
            Some("jsonl" | "ndjson") => (DataFormat::JsonLines, Delimiter::Comma),
            Some("json") => (DataFormat::JsonArray, Delimiter::Comma),
            _ => (DataFormat::Csv, Delimiter::Comma),
        }
    }

    /// Atomically saves the document back to its original path and format.
    pub fn save(&mut self) -> Result<(), String> {
        if self.read_only {
            return Err(tr("Excel files are read-only and cannot be saved in place.").into());
        }
        if self.result.truncated {
            return Err(trf!("File exceeded the {max}-row editor cap; saving in place is blocked to prevent data loss.", max = MAX_DATA_FILE_ROWS));
        }
        let target = self.path.clone();
        Self::save_rows_to_path(&target, self.format, self.delimiter, &self.result)?;
        self.dirty = false;
        Ok(())
    }

    /// Saves all loaded rows to a new path, re-targeting this document and clearing `dirty` and
    /// `truncated` so subsequent saves work cleanly.
    pub fn save_as(&mut self, path: PathBuf) -> Result<(), String> {
        let (format, delimiter) = Self::format_from_save_path(&path);
        Self::save_rows_to_path(&path, format, delimiter, &self.result)?;
        self.file_name = path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("data.csv")
            .to_string();
        self.path = path;
        self.format = format;
        self.delimiter = delimiter;
        self.read_only = false;
        self.dirty = false;
        self.result.truncated = false;
        Ok(())
    }

    /// Atomically writes `result` rows to `path` in `format`.
    pub fn save_rows_to_path(
        path: &Path,
        format: DataFormat,
        delimiter: Delimiter,
        result: &QueryResult,
    ) -> Result<(), String> {
        let tmp = path.with_extension("manta-tmp");
        let write_res = (|| -> Result<(), String> {
            let file = File::create(&tmp).map_err(|e| e.to_string())?;
            let mut w = BufWriter::new(file);
            match format {
                DataFormat::Csv | DataFormat::Tsv => {
                    let mut cw = CsvWriter::new(CsvOptions {
                        header: true,
                        delimiter,
                        null_as_text: false,
                        bom: false,
                    });
                    cw.begin(&mut w, &result.columns)
                        .and_then(|_| cw.rows(&mut w, &result.rows))
                        .and_then(|_| cw.finish(&mut w))
                        .map_err(|e| e.to_string())?;
                }
                DataFormat::JsonArray | DataFormat::JsonLines => {
                    let mut jw = JsonWriter::new(JsonOptions {
                        lines: format == DataFormat::JsonLines,
                        pretty: format == DataFormat::JsonArray,
                        ..Default::default()
                    });
                    jw.begin(&mut w, &result.columns)
                        .and_then(|_| jw.rows(&mut w, &result.rows))
                        .and_then(|_| jw.finish(&mut w))
                        .map_err(|e| e.to_string())?;
                }
                DataFormat::Xlsx => {
                    return Err(tr("Excel files are read-only; save as CSV, TSV, or JSON instead.").into());
                }
            }
            let file = w.into_inner().map_err(|e| e.to_string())?;
            file.sync_all().map_err(|e| e.to_string())?;
            Ok(())
        })();
        if let Err(e) = write_res {
            let _ = fs::remove_file(&tmp);
            return Err(e);
        }
        fs::rename(&tmp, path).map_err(|e| {
            let _ = fs::remove_file(&tmp);
            e.to_string()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn csv_open_filter_replace_dedup_stats_and_save_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sales.csv");
        fs::write(
            &path,
            "city,amount\nHanoi,100\nHanoi,100\nSaigon,250\nDanang,\n",
        )
        .unwrap();

        let mut doc = DataFileDoc::open(&path).unwrap();
        assert_eq!(doc.format, DataFormat::Csv);
        assert!(!doc.read_only);
        assert_eq!(doc.result.rows.len(), 4);

        // Filter (global and `col:term`).
        assert_eq!(doc.filtered_indices("saigon"), vec![2]);
        assert_eq!(doc.filtered_indices("city:hanoi"), vec![0, 1]);

        // Deduplicate removes one duplicate Hanoi row.
        assert_eq!(doc.deduplicate_rows().unwrap(), 1);
        assert_eq!(doc.result.rows.len(), 3);
        assert!(doc.dirty);

        // Find & replace renames Saigon -> HCMC.
        assert_eq!(doc.find_and_replace("Saigon", "HCMC", Some(0)).unwrap(), 1);

        // Column stats on `amount`.
        let stats = doc.column_stats(1).unwrap();
        assert_eq!(stats.total_rows, 3);
        assert_eq!(stats.null_count, 1);
        assert_eq!(stats.numeric_count, 2);
        assert_eq!(stats.min_num, Some(100.0));
        assert_eq!(stats.max_num, Some(250.0));
        assert_eq!(stats.sum_num, Some(350.0));
        assert_eq!(stats.avg_num, Some(175.0));

        // Save back atomically and re-open to verify persistence.
        doc.save().unwrap();
        assert!(!doc.dirty);
        let reopened = DataFileDoc::open(&path).unwrap();
        assert_eq!(reopened.result.rows.len(), 3);
        assert_eq!(reopened.filtered_indices("HCMC"), vec![1]);
    }

    #[test]
    fn jsonl_roundtrip_and_truncated_file_blocks_inplace_save() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("events.jsonl");
        fs::write(&path, "{\"k\":\"a\",\"v\":1}\n{\"k\":\"a\",\"v\":1}\n").unwrap();

        let mut doc = DataFileDoc::open(&path).unwrap();
        assert_eq!(doc.format, DataFormat::JsonLines);
        assert_eq!(doc.deduplicate_rows().unwrap(), 1);
        doc.save().unwrap();

        let content = fs::read_to_string(&path).unwrap();
        assert_eq!(content.lines().count(), 1);

        // Truncated document refuses in-place save so tail rows are never lost.
        doc.result.truncated = true;
        assert!(doc.save().is_err());
    }

    #[test]
    fn save_as_writes_full_rows_retargets_and_clears_truncated_and_dirty() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("big.csv");
        fs::write(&src, "city,n\nHanoi,1\nSaigon,2\n").unwrap();
        let mut doc = DataFileDoc::open(&src).unwrap();
        doc.result.truncated = true;
        doc.dirty = true;

        let out = dir.path().join("copy.json");
        doc.save_as(out.clone()).unwrap();
        assert_eq!(doc.path, out);
        assert_eq!(doc.format, DataFormat::JsonArray);
        assert!(!doc.dirty);
        assert!(!doc.result.truncated);
        assert!(!doc.read_only);

        let reopened = DataFileDoc::open(&out).unwrap();
        assert_eq!(reopened.result.rows.len(), 2);
    }

    #[test]
    fn save_filtered_copy_leaves_original_path_and_dirty_untouched() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src.csv");
        fs::write(&src, "city,n\nHanoi,1\nSaigon,2\n").unwrap();
        let mut doc = DataFileDoc::open(&src).unwrap();
        doc.dirty = true;
        let filtered = doc.view_for_indices(&doc.filtered_indices("hanoi"));
        let out = dir.path().join("filtered.csv");
        DataFileDoc::save_rows_to_path(&out, DataFormat::Csv, Delimiter::Comma, &filtered).unwrap();
        assert_eq!(doc.path, src);
        assert!(doc.dirty);
        let reopened = DataFileDoc::open(&out).unwrap();
        assert_eq!(reopened.result.rows.len(), 1);
    }
}
