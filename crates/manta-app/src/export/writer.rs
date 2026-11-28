//! Format-dispatching writer and the sample preview.

use std::io::{self, Write};

use manta_core::driver::{ColumnInfo, Value};

use super::csv::CsvWriter;
use super::json::JsonWriter;
use super::sql::SqlWriter;

pub enum RowWriter {
    Csv(CsvWriter),
    Json(JsonWriter),
    Sql(SqlWriter),
}

impl RowWriter {
    pub fn begin(&mut self, w: &mut dyn Write, columns: &[ColumnInfo]) -> io::Result<()> {
        match self {
            Self::Csv(x) => x.begin(w, columns),
            Self::Json(x) => x.begin(w, columns),
            Self::Sql(x) => x.begin(w, columns),
        }
    }

    pub fn rows(&mut self, w: &mut dyn Write, rows: &[Vec<Value>]) -> io::Result<()> {
        match self {
            Self::Csv(x) => x.rows(w, rows),
            Self::Json(x) => x.rows(w, rows),
            Self::Sql(x) => x.rows(w, rows),
        }
    }

    pub fn finish(&mut self, w: &mut dyn Write) -> io::Result<()> {
        match self {
            Self::Csv(x) => x.finish(w),
            Self::Json(x) => x.finish(w),
            Self::Sql(x) => x.finish(w),
        }
    }
}

/// Renders the first 3 rows through `writer`.
pub fn preview(mut writer: RowWriter, columns: &[ColumnInfo], rows: &[Vec<Value>]) -> String {
    let mut out = Vec::new();
    let sample = &rows[..rows.len().min(3)];
    // Writing into a Vec cannot fail.
    let _ = writer
        .begin(&mut out, columns)
        .and_then(|_| writer.rows(&mut out, sample))
        .and_then(|_| writer.finish(&mut out));
    String::from_utf8_lossy(&out).into_owned()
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
        }];
        let rows: Vec<Vec<Value>> = (1..=10).map(|i| vec![Value::Int(i)]).collect();
        let opts = CsvOptions {
            header: false,
            ..CsvOptions::default()
        };
        let out = preview(RowWriter::Csv(CsvWriter::new(opts)), &cols, &rows);
        assert_eq!(out.lines().count(), 3, "{out}");
    }
}
