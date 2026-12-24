//! Export settings, remembered between exports in `ui.json`.

use serde::{Deserialize, Serialize};

/// Rows fetched per driver batch while exporting.
pub const EXPORT_BATCH: usize = 1000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExportFormat {
    #[default]
    Csv,
    Json,
    SqlInsert,
    Xlsx,
    Markdown,
    Html,
    Xml,
    Parquet,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Delimiter {
    #[default]
    Comma,
    Semicolon,
    Tab,
}

impl Delimiter {
    pub fn byte(self) -> u8 {
        match self {
            Delimiter::Comma => b',',
            Delimiter::Semicolon => b';',
            Delimiter::Tab => b'\t',
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct CsvOptions {
    pub header: bool,
    pub delimiter: Delimiter,
    pub null_as_text: bool,
    pub bom: bool,
}

impl Default for CsvOptions {
    fn default() -> Self {
        Self {
            header: true,
            delimiter: Delimiter::Comma,
            null_as_text: false,
            bom: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct JsonOptions {
    /// One object per line instead of an array.
    pub lines: bool,
    pub pretty: bool,
    /// When true and rows have the Document `(_id, document)` shape, emit the
    /// `document` JSON object directly instead of `{"_id": ..., "document": {...}}`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unwrap_document_column: bool,
    /// When true (and unwrapping document rows), preserve Canonical Extended JSON
    /// (`$numberInt`, `$numberLong`, `$date.$numberLong`); otherwise convert to
    /// Relaxed Extended JSON.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub canonical_extjson: bool,
}

impl Default for JsonOptions {
    fn default() -> Self {
        Self {
            lines: false,
            pretty: true,
            unwrap_document_column: false,
            canonical_extjson: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct SqlOptions {
    /// 1, 100 or 1000.
    pub rows_per_insert: u16,
    pub create_table: bool,
}

impl Default for SqlOptions {
    fn default() -> Self {
        Self {
            rows_per_insert: 100,
            create_table: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct ExportSettings {
    pub format: ExportFormat,
    pub csv: CsvOptions,
    pub json: JsonOptions,
    pub sql: SqlOptions,
}
