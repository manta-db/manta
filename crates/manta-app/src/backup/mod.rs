//! GPUI-free database backup & restore engine for PostgreSQL, MySQL, MariaDB, SQLite, and DuckDB.

pub mod dialect;
pub mod duckdb;
pub mod run;
pub mod sqlite;
pub mod temp_secrets;
pub mod tools;

pub use dialect::{
    BackupDialect, BackupStrategy, InteractiveCliDialect, backup_dialect, interactive_cli_dialect,
};

use std::collections::VecDeque;
use std::fmt;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use chrono::Utc;
use manta_core::connection::EngineKind;

const MAX_LOG_LINES: usize = 100;

/// Supported output formats for database backups.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackupFormat {
    /// Uncompressed plain SQL script (`.sql`).
    SqlPlain,
    /// Gzip-compressed plain SQL script (`.sql.gz`).
    SqlGzip,
    /// PostgreSQL custom archive (`pg_dump -F c`, `.dump`).
    PgCustom,
    /// Native SQLite binary database copy (`VACUUM INTO`, `.db`).
    SqliteFile,
    /// Native DuckDB single-file binary database copy (`.duckdb`).
    DuckDbFile,
}

impl BackupFormat {
    /// True for single-file binary snapshots that copy the whole database file
    /// without SQL/table-level options (SQLite `.db`, DuckDB `.duckdb`).
    pub fn is_single_file_snapshot(self) -> bool {
        matches!(self, Self::SqliteFile | Self::DuckDbFile)
    }

    pub fn formats_for(engine: EngineKind) -> &'static [Self] {
        backup_dialect(engine)
            .as_supported()
            .map_or(&[Self::SqlPlain, Self::SqlGzip], |d| {
                d.supported_backup_formats()
            })
    }

    pub fn default_for(engine: EngineKind) -> Self {
        backup_dialect(engine)
            .as_supported()
            .map_or(Self::SqlGzip, |d| d.default_backup_format())
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::SqlPlain => "Plain SQL (.sql)",
            Self::SqlGzip => "Gzip SQL (.sql.gz)",
            Self::PgCustom => "Custom archive (.dump)",
            Self::SqliteFile => "SQLite file (.db)",
            Self::DuckDbFile => "DuckDB file (.duckdb)",
        }
    }

    pub fn extension(self) -> &'static str {
        match self {
            Self::SqlPlain => "sql",
            Self::SqlGzip => "sql.gz",
            Self::PgCustom => "dump",
            Self::SqliteFile => "db",
            Self::DuckDbFile => "duckdb",
        }
    }
}

/// Auto-detected format of a restore input file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RestoreFormat {
    SqlPlain,
    SqlGzip,
    PgArchive,
    SqliteFile,
    DuckDbFile,
}

impl RestoreFormat {
    pub fn label(self) -> &'static str {
        match self {
            Self::SqlPlain => "Plain SQL script",
            Self::SqlGzip => "Gzip SQL script",
            Self::PgArchive => "PostgreSQL archive (pg_restore)",
            Self::SqliteFile => "SQLite database file",
            Self::DuckDbFile => "DuckDB database file",
        }
    }
}

/// Probed metadata of a candidate restore file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestoreFileProbe {
    pub path: PathBuf,
    pub format: RestoreFormat,
    pub file_size: u64,
}

/// Options controlling a database backup operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupOptions {
    pub format: BackupFormat,
    pub include_schema: bool,
    pub include_data: bool,
    pub add_drop: bool,
    pub single_transaction: bool,
    pub include_routines: bool,
    /// Empty means full database; non-empty restricts the backup to these tables.
    pub tables: Vec<String>,
    pub custom_tool_path: Option<PathBuf>,
}

impl BackupOptions {
    pub fn default_for(engine: EngineKind) -> Self {
        Self {
            format: BackupFormat::default_for(engine),
            include_schema: true,
            include_data: true,
            add_drop: false,
            single_transaction: true,
            include_routines: false,
            tables: Vec::new(),
            custom_tool_path: None,
        }
    }
}

/// Options controlling a database restore operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestoreOptions {
    /// `--clean --if-exists` for `pg_restore`, or clean empty staging DB for SQLite `.sql` restore.
    pub clean_before_restore: bool,
    pub stop_on_error: bool,
    /// PostgreSQL only: `--single-transaction`, so a failed restore leaves the database untouched.
    pub single_transaction: bool,
    pub custom_tool_path: Option<PathBuf>,
}

impl Default for RestoreOptions {
    fn default() -> Self {
        Self {
            clean_before_restore: false,
            stop_on_error: true,
            single_transaction: true,
            custom_tool_path: None,
        }
    }
}

/// Live progress and bounded log tail shared between the background worker and the UI.
#[derive(Clone, Default)]
pub struct BackupProgress {
    pub bytes_processed: Arc<AtomicU64>,
    pub log_lines: Arc<Mutex<VecDeque<String>>>,
}

impl BackupProgress {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add_bytes(&self, n: u64) {
        self.bytes_processed.fetch_add(n, Ordering::Relaxed);
    }

    pub fn bytes(&self) -> u64 {
        self.bytes_processed.load(Ordering::Relaxed)
    }

    /// Appends a log line after redacting any known secrets of length >= 6.
    pub fn push_log(&self, line: &str, redact: &[String]) {
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            return;
        }
        let clean = redact_secrets(trimmed, redact);
        let mut guard = self.log_lines.lock().unwrap_or_else(|e| e.into_inner());
        if guard.len() >= MAX_LOG_LINES {
            guard.pop_front();
        }
        guard.push_back(clean);
    }

    pub fn snapshot_logs(&self) -> Vec<String> {
        self.log_lines
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .cloned()
            .collect()
    }

    pub fn tail_text(&self, max_lines: usize) -> String {
        let guard = self.log_lines.lock().unwrap_or_else(|e| e.into_inner());
        let start = guard.len().saturating_sub(max_lines);
        guard.iter().skip(start).cloned().collect::<Vec<_>>().join("\n")
    }
}

pub fn redact_secrets(text: &str, secrets: &[String]) -> String {
    let mut out = text.to_string();
    for s in secrets {
        if s.len() >= 6 && out.contains(s.as_str()) {
            out = out.replace(s.as_str(), "<redacted>");
        }
    }
    out
}

/// Result summary of a completed backup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupSummary {
    pub output_path: PathBuf,
    pub bytes_written: u64,
    pub elapsed_ms: u64,
}

/// Result summary of a completed restore.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestoreSummary {
    pub input_path: PathBuf,
    pub bytes_read: u64,
    pub elapsed_ms: u64,
    pub pre_restore_backup: Option<PathBuf>,
}

/// Typed errors returned by backup & restore operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BackupError {
    ReadOnlyConnection,
    ToolNotFound { tool: String, hint: String },
    InvalidOptions(String),
    UnsupportedFormat(String),
    SqlCipherUnsupported,
    InMemoryUnsupported,
    Cancelled,
    ProcessFailed { exit_code: Option<i32>, stderr_tail: String },
    Io(String),
    SshOrAuth(String),
}

impl fmt::Display for BackupError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ReadOnlyConnection => {
                f.write_str("Cannot restore onto a read-only connection")
            }
            Self::ToolNotFound { tool, hint } => {
                write!(f, "Required CLI tool '{tool}' was not found. {hint}")
            }
            Self::InvalidOptions(msg) => f.write_str(msg),
            Self::UnsupportedFormat(msg) => f.write_str(msg),
            Self::SqlCipherUnsupported => f.write_str(
                "Backup & restore is not supported for SQLCipher-encrypted SQLite databases",
            ),
            Self::InMemoryUnsupported => {
                f.write_str("Backup & restore is not supported for in-memory databases")
            }
            Self::Cancelled => f.write_str("Operation cancelled"),
            Self::ProcessFailed {
                exit_code,
                stderr_tail,
            } => {
                let code = exit_code
                    .map(|c| format!("exit code {c}"))
                    .unwrap_or_else(|| "terminated by signal".to_string());
                if stderr_tail.trim().is_empty() {
                    write!(f, "Database tool failed ({code})")
                } else {
                    write!(f, "Database tool failed ({code}): {stderr_tail}")
                }
            }
            Self::Io(msg) => f.write_str(msg),
            Self::SshOrAuth(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for BackupError {}

/// Generates a clean default backup filename `<db>_YYYYMMDD_HHMMSS.<ext>`.
pub fn default_backup_filename(database: &str, format: BackupFormat) -> String {
    let mut base: String = database
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let base_trimmed = base.trim_matches('_');
    if base_trimmed.is_empty() {
        base = "backup".to_string();
    } else {
        base = base_trimmed.to_string();
    }
    let stamp = Utc::now().format("%Y%m%d_%H%M%S");
    format!("{base}_{stamp}.{}", format.extension())
}

/// Rewrites a chosen backup file path's extension when the user switches [`BackupFormat`].
pub fn rewrite_extension(path: &Path, format: BackupFormat) -> PathBuf {
    let raw = path.to_string_lossy();
    let lower = raw.to_ascii_lowercase();
    let stripped = [
        ".sql.gz", ".sql", ".dump", ".backup", ".tar", ".duckdb", ".sqlite3", ".sqlite", ".db",
    ]
    .iter()
    .find_map(|ext| {
        lower
            .ends_with(ext)
            .then(|| &raw[..raw.len() - ext.len()])
    })
    .unwrap_or(&raw);
    PathBuf::from(format!("{stripped}.{}", format.extension()))
}

/// Generates a unique temporary sibling path in the same directory as `target` for atomic
/// writes and staging.
pub(super) fn sibling_temp_path(target: &Path, tag: &str) -> PathBuf {
    let dir = target.parent().unwrap_or_else(|| Path::new("."));
    let stem = target
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "db".to_string());
    dir.join(format!(".{stem}.{tag}-{}.tmp", uuid::Uuid::new_v4()))
}

/// Generates a non-colliding `.pre-restore-<timestamp>[-seq].bak` safety snapshot path next to
/// `db_path`.
pub(super) fn next_pre_restore_backup_path(db_path: &Path) -> PathBuf {
    let stamp = Utc::now().format("%Y%m%d_%H%M%S");
    let mut os = db_path.as_os_str().to_os_string();
    os.push(format!(".pre-restore-{stamp}.bak"));
    let candidate = PathBuf::from(os);
    if !candidate.exists() {
        return candidate;
    }
    for seq in 1u32..=999 {
        let mut os = db_path.as_os_str().to_os_string();
        os.push(format!(".pre-restore-{stamp}-{seq}.bak"));
        let next = PathBuf::from(os);
        if !next.exists() {
            return next;
        }
    }
    candidate
}

/// Streams `src_path` to `dst_path` in 64 KiB chunks with cancellation checks, live byte
/// progress reporting, and `sync_all()`. Removes `dst_path` on cancellation or error.
pub(super) fn copy_file_with_cancel(
    src_path: &Path,
    dst_path: &Path,
    progress: &BackupProgress,
    cancel: &Arc<AtomicBool>,
) -> Result<u64, BackupError> {
    use std::io::Write;

    let mut src = std::fs::File::open(src_path)
        .map_err(|e| BackupError::Io(format!("cannot open source file: {e}")))?;
    let mut dst = std::fs::File::create(dst_path)
        .map_err(|e| BackupError::Io(format!("cannot create staging file: {e}")))?;
    let mut buf = [0u8; 64 * 1024];
    let mut total: u64 = 0;
    loop {
        if cancel.load(Ordering::Relaxed) {
            drop(dst);
            let _ = std::fs::remove_file(dst_path);
            return Err(BackupError::Cancelled);
        }
        let n = src.read(&mut buf).map_err(|e| {
            let _ = std::fs::remove_file(dst_path);
            BackupError::Io(format!("read file failed: {e}"))
        })?;
        if n == 0 {
            break;
        }
        dst.write_all(&buf[..n]).map_err(|e| {
            let _ = std::fs::remove_file(dst_path);
            BackupError::Io(format!("write staging file failed: {e}"))
        })?;
        total += n as u64;
        progress.add_bytes(n as u64);
    }
    dst.sync_all().map_err(|e| {
        let _ = std::fs::remove_file(dst_path);
        BackupError::Io(format!("sync staging file failed: {e}"))
    })?;
    Ok(total)
}

/// Probes `path` to determine its [`RestoreFormat`] and verify compatibility with `engine`.
pub fn probe_restore_file(path: &Path, engine: EngineKind) -> Result<RestoreFileProbe, String> {
    let dialect = backup_dialect(engine)
        .as_supported()
        .ok_or_else(|| format!("Restore is not supported for {engine:?}"))?;
    let meta = std::fs::metadata(path).map_err(|e| format!("Cannot read file: {e}"))?;
    if !meta.is_file() {
        return Err("Selected path is not a regular file".into());
    }
    let file_size = meta.len();
    if file_size == 0 {
        return Err("Backup file is empty (0 bytes)".into());
    }

    let mut f = std::fs::File::open(path).map_err(|e| format!("Cannot open file: {e}"))?;
    let mut header = [0u8; 265];
    let n = f
        .read(&mut header)
        .map_err(|e| format!("Cannot read file header: {e}"))?;
    let format = dialect.probe_restore_file(&header[..n], path)?;
    Ok(RestoreFileProbe {
        path: path.to_path_buf(),
        format,
        file_size,
    })
}

/// Human-readable byte size formatting (`1.4 MiB`, `320 KiB`, `512 B`).
pub fn format_bytes(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= GIB {
        format!("{:.2} GiB", b / GIB)
    } else if b >= MIB {
        format!("{:.1} MiB", b / MIB)
    } else if b >= KIB {
        format!("{:.1} KiB", b / KIB)
    } else {
        format!("{bytes} B")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_backup_filename_sanitizes_and_uses_extension() {
        let f = default_backup_filename("my prod/db", BackupFormat::SqlGzip);
        assert!(f.starts_with("my_prod_db_"));
        assert!(f.ends_with(".sql.gz"));

        let empty = default_backup_filename("///", BackupFormat::PgCustom);
        assert!(empty.starts_with("backup_"));
        assert!(empty.ends_with(".dump"));
    }

    #[test]
    fn rewrite_extension_swaps_double_and_single_extensions() {
        assert_eq!(
            rewrite_extension(Path::new("/tmp/app.sql.gz"), BackupFormat::PgCustom),
            PathBuf::from("/tmp/app.dump")
        );
        assert_eq!(
            rewrite_extension(Path::new("/tmp/app.dump"), BackupFormat::SqlGzip),
            PathBuf::from("/tmp/app.sql.gz")
        );
        assert_eq!(
            rewrite_extension(Path::new("/tmp/app"), BackupFormat::SqliteFile),
            PathBuf::from("/tmp/app.db")
        );
        assert_eq!(
            rewrite_extension(Path::new("/tmp/app.duckdb"), BackupFormat::SqlGzip),
            PathBuf::from("/tmp/app.sql.gz")
        );
        assert_eq!(
            rewrite_extension(Path::new("/tmp/app"), BackupFormat::DuckDbFile),
            PathBuf::from("/tmp/app.duckdb")
        );
    }

    #[test]
    fn probe_restore_file_detects_magic_and_rejects_mismatches() {
        let dir = tempfile::tempdir().unwrap();

        let pgdmp = dir.path().join("x.dump");
        std::fs::write(&pgdmp, b"PGDMP\x01\x0e\x00rest").unwrap();
        assert_eq!(
            probe_restore_file(&pgdmp, EngineKind::Postgres).unwrap().format,
            RestoreFormat::PgArchive
        );
        assert!(probe_restore_file(&pgdmp, EngineKind::MySql).is_err());

        let sq = dir.path().join("x.db");
        std::fs::write(&sq, b"SQLite format 3\0payload").unwrap();
        assert_eq!(
            probe_restore_file(&sq, EngineKind::Sqlite).unwrap().format,
            RestoreFormat::SqliteFile
        );
        assert!(probe_restore_file(&sq, EngineKind::Postgres).is_err());
        assert!(probe_restore_file(&sq, EngineKind::DuckDb).is_err());

        let dk = dir.path().join("x.duckdb");
        let mut duck_bytes = vec![0u8; 32];
        duck_bytes[8..12].copy_from_slice(b"DUCK");
        std::fs::write(&dk, &duck_bytes).unwrap();
        assert_eq!(
            probe_restore_file(&dk, EngineKind::DuckDb).unwrap().format,
            RestoreFormat::DuckDbFile
        );
        assert!(probe_restore_file(&dk, EngineKind::Postgres).is_err());
        assert!(probe_restore_file(&dk, EngineKind::Sqlite).is_err());

        let bad_dk = dir.path().join("bad.duckdb");
        std::fs::write(&bad_dk, b"NOT DUCKDB DATA").unwrap();
        assert!(probe_restore_file(&bad_dk, EngineKind::DuckDb).is_err());

        let gz = dir.path().join("x.sql.gz");
        std::fs::write(&gz, [0x1f, 0x8b, 0x08, 0x00]).unwrap();
        assert_eq!(
            probe_restore_file(&gz, EngineKind::MySql).unwrap().format,
            RestoreFormat::SqlGzip
        );

        let tgz = dir.path().join("bad.tar.gz");
        std::fs::write(&tgz, [0x1f, 0x8b, 0x08, 0x00]).unwrap();
        assert!(probe_restore_file(&tgz, EngineKind::Postgres).is_err());

        let empty = dir.path().join("empty.sql");
        std::fs::write(&empty, b"").unwrap();
        assert!(probe_restore_file(&empty, EngineKind::Postgres).is_err());

        let plain = dir.path().join("ok.sql");
        std::fs::write(&plain, b"SELECT 1;\n").unwrap();
        assert_eq!(
            probe_restore_file(&plain, EngineKind::Postgres).unwrap().format,
            RestoreFormat::SqlPlain
        );
    }

    #[test]
    fn redact_secrets_ignores_short_strings_and_hides_real_passwords() {
        let secrets = vec!["ab".to_string(), "super-secret-pw".to_string()];
        assert_eq!(
            redact_secrets("auth failed for ab using super-secret-pw", &secrets),
            "auth failed for ab using <redacted>"
        );
    }
}
