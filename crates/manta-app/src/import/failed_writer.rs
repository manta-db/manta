//! Streaming temporary files for failed data rows (CSV + `_import_error`) and SQL error logs.

use std::fs::{File, OpenOptions};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

fn create_unique_temp(prefix: &str, ext: &str) -> std::io::Result<(PathBuf, File)> {
    let dir = std::env::temp_dir();
    let pid = std::process::id();
    for _ in 0..100 {
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = dir.join(format!("{prefix}-{pid}-{seq}.{ext}"));
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(f) => return Ok((path, f)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        "could not allocate unique temp file",
    ))
}

/// Streaming temp CSV file holding failed rows plus `_import_error`. Deleted on `Drop`.
pub struct FailedRowsFile {
    path: PathBuf,
    writer: Option<csv::Writer<BufWriter<File>>>,
    col_count: usize,
}

impl std::fmt::Debug for FailedRowsFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FailedRowsFile")
            .field("path", &self.path)
            .finish()
    }
}

impl FailedRowsFile {
    pub fn create(headers: &[String]) -> std::io::Result<Self> {
        let (path, file) = create_unique_temp("manta-import-failed", "csv")?;
        let mut writer = csv::WriterBuilder::new()
            .flexible(true)
            .from_writer(BufWriter::new(file));
        let mut header_row: Vec<&str> = headers.iter().map(String::as_str).collect();
        header_row.push("_import_error");
        writer.write_record(&header_row)?;
        Ok(Self {
            path,
            writer: Some(writer),
            col_count: headers.len(),
        })
    }

    pub fn write_row(&mut self, fields: &[String], error: &str) -> std::io::Result<()> {
        let Some(writer) = &mut self.writer else {
            return Ok(());
        };
        let mut row: Vec<&str> = fields.iter().map(String::as_str).collect();
        while row.len() < self.col_count {
            row.push("");
        }
        row.push(error);
        writer.write_record(&row)?;
        Ok(())
    }

    pub fn finish(&mut self) -> std::io::Result<()> {
        if let Some(mut w) = self.writer.take() {
            w.flush()?;
        }
        Ok(())
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn save_to(&self, dest: &Path) -> std::io::Result<()> {
        std::fs::copy(&self.path, dest)?;
        Ok(())
    }
}

impl Drop for FailedRowsFile {
    fn drop(&mut self) {
        self.writer.take();
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Streaming temp text log holding failed SQL statements. Deleted on `Drop`.
pub struct SqlErrorLogFile {
    path: PathBuf,
    writer: Option<BufWriter<File>>,
}

impl std::fmt::Debug for SqlErrorLogFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SqlErrorLogFile")
            .field("path", &self.path)
            .finish()
    }
}

impl SqlErrorLogFile {
    pub fn create() -> std::io::Result<Self> {
        let (path, file) = create_unique_temp("manta-import-sql-errors", "log")?;
        Ok(Self {
            path,
            writer: Some(BufWriter::new(file)),
        })
    }

    pub fn write_error(
        &mut self,
        index: u64,
        line: u64,
        snippet: &str,
        error: &str,
    ) -> std::io::Result<()> {
        if let Some(w) = &mut self.writer {
            writeln!(w, "Statement #{index} (line {line}): {error}")?;
            writeln!(w, "  SQL: {snippet}")?;
            writeln!(w)?;
        }
        Ok(())
    }

    pub fn finish(&mut self) -> std::io::Result<()> {
        if let Some(mut w) = self.writer.take() {
            w.flush()?;
        }
        Ok(())
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn save_to(&self, dest: &Path) -> std::io::Result<()> {
        std::fs::copy(&self.path, dest)?;
        Ok(())
    }
}

impl Drop for SqlErrorLogFile {
    fn drop(&mut self) {
        self.writer.take();
        let _ = std::fs::remove_file(&self.path);
    }
}
