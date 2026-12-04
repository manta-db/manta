//! GPUI-free import logic: file detection, streaming CSV/TSV/JSON/JSONL readers, schema
//! inference, Excel reading, value coercion, SQL statement splitting, failed-row writing, dialog models, and
//! background runner.

pub mod coerce;
pub mod detect;
pub mod dialog;
pub mod failed_writer;
pub mod infer;
pub mod run;
pub mod sql_split;
pub mod tabular;
pub mod xlsx;

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::export::Delimiter;

/// High-level classification of a file selected for import.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImportFileKind {
    Data(DataFormat),
    Sql { gzip: bool },
}

/// Supported tabular data import formats.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DataFormat {
    Csv,
    Tsv,
    JsonArray,
    JsonLines,
    /// First worksheet of an Excel workbook; its first non-empty row is the header.
    Xlsx,
}

impl DataFormat {
    pub fn label(self) -> &'static str {
        match self {
            Self::Csv => "CSV",
            Self::Tsv => "TSV",
            Self::JsonArray => "JSON",
            Self::JsonLines => "JSONL",
            Self::Xlsx => "Excel",
        }
    }

    pub fn is_delimited(self) -> bool {
        matches!(self, Self::Csv | Self::Tsv)
    }
}

/// CSV/TSV parser options used both for sampling and streaming import.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct CsvImportOptions {
    pub delimiter: Delimiter,
    pub has_header: bool,
    pub null_empty: bool,
    pub trim: bool,
}

impl Default for CsvImportOptions {
    fn default() -> Self {
        Self {
            delimiter: Delimiter::Comma,
            has_header: true,
            null_empty: true,
            trim: false,
        }
    }
}

/// Persisted CSV defaults remembered in `ui.json` (delimiter is always auto-detected per file).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct CsvImportDefaults {
    pub has_header: bool,
    pub null_empty: bool,
    pub trim: bool,
}

impl Default for CsvImportDefaults {
    fn default() -> Self {
        Self {
            has_header: true,
            null_empty: true,
            trim: false,
        }
    }
}

impl CsvImportDefaults {
    pub fn with_delimiter(self, delimiter: Delimiter) -> CsvImportOptions {
        CsvImportOptions {
            delimiter,
            has_header: self.has_header,
            null_empty: self.null_empty,
            trim: self.trim,
        }
    }
}

/// Metadata discovered when inspecting a file chosen for import.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileProbe {
    pub path: PathBuf,
    pub file_name: String,
    pub file_size: u64,
    pub kind: ImportFileKind,
    pub detected_delimiter: Delimiter,
}

/// Raw parsed cell prior to target-column type coercion.
#[derive(Debug, Clone, PartialEq)]
pub enum RawCell {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Text(String),
    Json(serde_json::Value),
}

impl RawCell {
    /// Human-readable preview text for mapping samples and data previews.
    pub fn display_preview(&self, null_empty: bool) -> String {
        match self {
            Self::Null => "NULL".into(),
            Self::Bool(b) => b.to_string(),
            Self::Int(i) => i.to_string(),
            Self::Float(f) => f.to_string(),
            Self::Text(s) if s.is_empty() && null_empty => "NULL".into(),
            Self::Text(s) => s.clone(),
            Self::Json(v) => v.to_string(),
        }
    }

    pub fn is_empty_or_null(&self, null_empty: bool) -> bool {
        match self {
            Self::Null => true,
            Self::Text(s) => null_empty && s.is_empty(),
            _ => false,
        }
    }
}

/// First N rows read from a data file to drive mapping, type inference, and live preview.
#[derive(Debug, Clone, PartialEq)]
pub struct SampledData {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<RawCell>>,
    /// Any malformed rows observed during sampling: `(1-based row_number, message)`.
    pub malformed_in_sample: Vec<(u64, String)>,
}

/// Inferred column specification for New Table mode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InferredColumn {
    pub source_name: String,
    pub name: String,
    pub data_type: String,
    pub nullable: bool,
}
