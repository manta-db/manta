//! GPUI-free database backup & restore engine for PostgreSQL, MySQL, MariaDB, SQLite, DuckDB,
//! MongoDB, Redis, Valkey, KeyDB and Dragonfly.

pub mod dialect;
pub mod duckdb;
pub mod run;
pub mod sqlite;
pub mod temp_secrets;
pub mod tools;

use crate::i18n::tr;
use crate::trf;
pub use dialect::{
    BackupDialect, BackupStrategy, InteractiveCliDialect, backup_dialect, interactive_cli_dialect,
};

use std::collections::{BTreeSet, VecDeque};
use std::fmt;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use chrono::Utc;
use flate2::read::GzDecoder;
use manta_core::connection::EngineKind;
use serde::{Deserialize, Serialize};

use crate::grid::thousands;
use crate::keyvalue::backup::check_header;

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
    /// Uncompressed MongoDB archive (`mongodump --archive`, `.archive`).
    MongoArchive,
    /// Gzip-compressed MongoDB archive (`mongodump --archive --gzip`, `.archive.gz`).
    MongoArchiveGzip,
    /// Every key of one database, see [`crate::keyvalue::backup`] (`.mkv.gz`).
    KeyValueDump,
}

impl BackupFormat {
    /// True for formats that hold the whole database, without SQL/table-level options
    /// (SQLite `.db`, DuckDB `.duckdb`, key-value `.mkv.gz`).
    pub fn is_single_file_snapshot(self) -> bool {
        matches!(self, Self::SqliteFile | Self::DuckDbFile | Self::KeyValueDump)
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
            Self::SqlPlain => tr("Plain SQL (.sql)"),
            Self::SqlGzip => tr("Gzip SQL (.sql.gz)"),
            Self::PgCustom => tr("Custom archive (.dump)"),
            Self::SqliteFile => tr("SQLite file (.db)"),
            Self::DuckDbFile => tr("DuckDB file (.duckdb)"),
            Self::MongoArchive => tr("MongoDB archive (.archive)"),
            Self::MongoArchiveGzip => tr("Gzip MongoDB archive (.archive.gz)"),
            Self::KeyValueDump => tr("Key-value backup (.mkv.gz)"),
        }
    }

    pub fn extension(self) -> &'static str {
        match self {
            Self::SqlPlain => "sql",
            Self::SqlGzip => "sql.gz",
            Self::PgCustom => "dump",
            Self::SqliteFile => "db",
            Self::DuckDbFile => "duckdb",
            Self::MongoArchive => "archive",
            Self::MongoArchiveGzip => "archive.gz",
            Self::KeyValueDump => "mkv.gz",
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
    MongoArchive,
    MongoArchiveGzip,
    KeyValueDump,
}

impl RestoreFormat {
    pub fn label(self) -> &'static str {
        match self {
            Self::SqlPlain => tr("Plain SQL script"),
            Self::SqlGzip => tr("Gzip SQL script"),
            Self::PgArchive => tr("PostgreSQL archive (pg_restore)"),
            Self::SqliteFile => tr("SQLite database file"),
            Self::DuckDbFile => tr("DuckDB database file"),
            Self::MongoArchive => tr("MongoDB archive (mongorestore)"),
            Self::MongoArchiveGzip => tr("Gzip MongoDB archive (mongorestore)"),
            Self::KeyValueDump => tr("Key-value backup"),
        }
    }
}

/// Probed metadata of a candidate restore file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestoreFileProbe {
    pub path: PathBuf,
    pub format: RestoreFormat,
    pub file_size: u64,
    /// Distinct database names discovered inside the backup archive prelude (MongoDB archives).
    pub source_databases: Vec<String>,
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
    /// Empty means full database; non-empty restricts the backup to these tables/collections.
    pub tables: Vec<String>,
    /// Optional explicit exclusion list (populated as `available \ selected` when multiple
    /// specific collections are chosen for `mongodump --excludeCollection`).
    pub exclude_tables: Vec<String>,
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
            exclude_tables: Vec::new(),
            custom_tool_path: None,
        }
    }
}

/// Options controlling a database restore operation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RestoreOptions {
    /// `--clean --if-exists` for `pg_restore`, `--drop` for `mongorestore`, or clean empty staging
    /// DB for SQLite `.sql` restore.
    pub clean_before_restore: bool,
    pub stop_on_error: bool,
    /// PostgreSQL only: `--single-transaction`, so a failed restore leaves the database untouched.
    pub single_transaction: bool,
    /// Explicit source database name to restore from a MongoDB archive (used for `--nsInclude` /
    /// `--nsFrom` / `--nsTo` cross-DB remapping).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_database: Option<String>,
    /// Key-value databases only: replace the keys that exist. Otherwise they are skipped.
    pub replace_existing: bool,
    pub custom_tool_path: Option<PathBuf>,
}

impl Default for RestoreOptions {
    fn default() -> Self {
        Self {
            clean_before_restore: false,
            stop_on_error: true,
            single_transaction: true,
            source_database: None,
            replace_existing: false,
            custom_tool_path: None,
        }
    }
}

/// Live progress and bounded log tail shared between the background worker and the UI.
#[derive(Clone, Default)]
pub struct BackupProgress {
    pub bytes_processed: Arc<AtomicU64>,
    /// Key-value databases only.
    pub keys_processed: Arc<AtomicU64>,
    /// 0 while the number is not known.
    pub keys_total: Arc<AtomicU64>,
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

    /// `1,200 of 5,000 keys`, if keys are counted.
    pub fn keys_text(&self) -> Option<String> {
        let keys = self.keys_processed.load(Ordering::Relaxed);
        match self.keys_total.load(Ordering::Relaxed) {
            0 if keys == 0 => None,
            // Keys can expire or be deleted after a backup has read them.
            total if total < keys => Some(trf!("{count} keys", count = thousands(keys))),
            total => Some(trf!("{count} of {total} keys", count = thousands(keys), total = thousands(total))),
        }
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
    /// Key-value databases only.
    pub keys: Option<u64>,
    /// What a restore of the file needs.
    pub notice: Option<String>,
}

/// Result summary of a completed restore.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestoreSummary {
    pub input_path: PathBuf,
    pub bytes_read: u64,
    pub elapsed_ms: u64,
    pub pre_restore_backup: Option<PathBuf>,
    /// Key-value databases only: what happened to the keys of the file.
    pub keys: Option<String>,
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
    /// A restore that ended early, or that some keys failed in. `message` says how many keys the
    /// database got.
    Incomplete { cancelled: bool, message: String },
    ProcessFailed { exit_code: Option<i32>, stderr_tail: String },
    Io(String),
    SshOrAuth(String),
}

impl fmt::Display for BackupError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ReadOnlyConnection => {
                f.write_str(tr("Cannot restore onto a read-only connection"))
            }
            Self::ToolNotFound { tool, hint } => {
                f.write_str(&trf!(
                    "Required CLI tool '{tool}' was not found. {hint}",
                    tool = tool,
                    hint = hint,
                ))
            }
            Self::InvalidOptions(msg) => f.write_str(msg),
            Self::UnsupportedFormat(msg) => f.write_str(msg),
            Self::SqlCipherUnsupported => f.write_str(
                tr("Backup & restore is not supported for SQLCipher-encrypted SQLite databases"),
            ),
            Self::InMemoryUnsupported => {
                f.write_str(tr("Backup & restore is not supported for in-memory databases"))
            }
            Self::Cancelled => f.write_str(tr("Operation cancelled")),
            Self::Incomplete { message, .. } => f.write_str(message),
            Self::ProcessFailed {
                exit_code,
                stderr_tail,
            } => {
                let code = exit_code
                    .map(|c| trf!("exit code {code}", code = c))
                    .unwrap_or_else(|| tr("terminated by signal").to_string());
                if stderr_tail.trim().is_empty() {
                    f.write_str(&trf!("Database tool failed ({code})", code = code))
                } else {
                    f.write_str(&trf!(
                        "Database tool failed ({code}): {output}",
                        code = code,
                        output = stderr_tail,
                    ))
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
        ".sql.gz",
        ".archive.gz",
        ".mkv.gz",
        ".archive",
        ".sql",
        ".dump",
        ".backup",
        ".tar",
        ".duckdb",
        ".sqlite3",
        ".sqlite",
        ".db",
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
        .map_err(|e| BackupError::Io(trf!("cannot open source file: {err}", err = e)))?;
    let mut dst = std::fs::File::create(dst_path)
        .map_err(|e| BackupError::Io(trf!("cannot create staging file: {err}", err = e)))?;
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
            BackupError::Io(trf!("read file failed: {err}", err = e))
        })?;
        if n == 0 {
            break;
        }
        dst.write_all(&buf[..n]).map_err(|e| {
            let _ = std::fs::remove_file(dst_path);
            BackupError::Io(trf!("write staging file failed: {err}", err = e))
        })?;
        total += n as u64;
        progress.add_bytes(n as u64);
    }
    dst.sync_all().map_err(|e| {
        let _ = std::fs::remove_file(dst_path);
        BackupError::Io(trf!("sync staging file failed: {err}", err = e))
    })?;
    Ok(total)
}

/// MongoDB archive 4-byte magic values:
/// - `0x6de29981` LE (`[0x81, 0x99, 0xe2, 0x6d]`)
/// - `0x8199e26d` LE (`[0x6d, 0xe2, 0x99, 0x81]`, emitted by `mongodump --archive` on LE hosts)
pub(crate) fn is_mongo_archive_magic(header: &[u8]) -> bool {
    if header.len() < 4 {
        return false;
    }
    let magic = u32::from_le_bytes([header[0], header[1], header[2], header[3]]);
    magic == 0x6de2_9981 || magic == 0x8199_e26d
}

/// Parses a MongoDB `--archive` prelude stream (already gunzipped if `.archive.gz`) and returns
/// the sorted, deduplicated list of source database names found in collection metadata documents.
pub fn parse_mongo_archive_source_dbs(reader: &mut dyn Read) -> Result<Vec<String>, String> {
    const MAX_PRELUDE_DOC_BYTES: usize = 16 * 1024 * 1024;
    const MAX_PRELUDE_DOCS: usize = 100_000;

    let mut magic = [0u8; 4];
    reader
        .read_exact(&mut magic)
        .map_err(|e| trf!("Cannot read MongoDB archive magic header: {err}", err = e))?;
    if !is_mongo_archive_magic(&magic) {
        return Err(tr("File does not have a valid MongoDB archive magic header").into());
    }

    let mut dbs = BTreeSet::new();
    for doc_idx in 0..MAX_PRELUDE_DOCS {
        let mut size_buf = [0u8; 4];
        match read_exact_or_eof(reader, &mut size_buf)? {
            false => break, // clean EOF between prelude docs
            true => {}
        }
        // `mongodump --archive` terminates the prelude with 0xFFFFFFFF (-1i32).
        if size_buf == [0xFF, 0xFF, 0xFF, 0xFF] {
            break;
        }
        let doc_size = i32::from_le_bytes(size_buf);
        if doc_size < 5 || (doc_size as usize) > MAX_PRELUDE_DOC_BYTES {
            return Err(trf!("Invalid BSON document size ({size}) in MongoDB archive prelude", size = doc_size));
        }
        let mut buf = vec![0u8; doc_size as usize];
        buf[..4].copy_from_slice(&size_buf);
        reader
            .read_exact(&mut buf[4..])
            .map_err(|e| trf!("Truncated BSON document in MongoDB archive prelude: {err}", err = e))?;
        if *buf.last().unwrap_or(&1) != 0 {
            return Err(tr("Malformed BSON document in MongoDB archive prelude (missing NUL terminator)").into());
        }
        // Document 0 is the archive Header; subsequent documents are CollectionMetadata docs.
        if doc_idx > 0
            && let Some(db_name) = extract_bson_string_field(&buf, "db")?
            && !db_name.is_empty()
        {
            dbs.insert(db_name);
        }
    }

    Ok(dbs.into_iter().collect())
}

fn read_exact_or_eof(reader: &mut dyn Read, buf: &mut [u8]) -> Result<bool, String> {
    let mut filled = 0;
    while filled < buf.len() {
        let n = reader
            .read(&mut buf[filled..])
            .map_err(|e| trf!("Cannot read MongoDB archive prelude: {err}", err = e))?;
        if n == 0 {
            if filled == 0 {
                return Ok(false);
            }
            return Err(tr("Unexpected EOF while reading MongoDB archive prelude").into());
        }
        filled += n;
    }
    Ok(true)
}

fn extract_bson_string_field(doc: &[u8], target_key: &str) -> Result<Option<String>, String> {
    let end = doc.len().saturating_sub(1); // exclude trailing 0x00
    let mut pos = 4usize; // skip 4-byte doc size
    while pos < end {
        let elem_type = doc[pos];
        pos += 1;
        let key_end = doc[pos..end]
            .iter()
            .position(|&b| b == 0)
            .ok_or_else(|| tr("Unterminated BSON field name in archive prelude").to_string())?;
        let key = std::str::from_utf8(&doc[pos..pos + key_end])
            .map_err(|_| tr("Invalid UTF-8 BSON field name in archive prelude").to_string())?;
        pos += key_end + 1;

        match elem_type {
            0x01 | 0x09 | 0x11 | 0x12 => {
                // Double, UTC Datetime, Timestamp, Int64
                pos = pos
                    .checked_add(8)
                    .filter(|&p| p <= end)
                    .ok_or_else(|| tr("Truncated 8-byte BSON value in archive prelude").to_string())?;
            }
            0x02 | 0x0D | 0x0E => {
                // UTF-8 String, JS Code, Symbol
                let s_len = read_bson_i32(doc, pos, end)?;
                pos += 4;
                if s_len < 1 || pos.checked_add(s_len as usize).is_none_or(|p| p > end) {
                    return Err(tr("Truncated BSON string in archive prelude").into());
                }
                let raw = &doc[pos..pos + (s_len as usize) - 1];
                pos += s_len as usize;
                if elem_type == 0x02 && key == target_key {
                    let s = std::str::from_utf8(raw)
                        .map_err(|_| tr("Invalid UTF-8 database name in archive prelude").to_string())?;
                    return Ok(Some(s.to_string()));
                }
            }
            0x03 | 0x04 | 0x0F => {
                // Embedded Document, Array, Code with Scope (size includes the 4-byte length)
                let sub_len = read_bson_i32(doc, pos, end)?;
                if sub_len < 5 || pos.checked_add(sub_len as usize).is_none_or(|p| p > end) {
                    return Err(tr("Truncated embedded BSON document in archive prelude").into());
                }
                pos += sub_len as usize;
            }
            0x05 => {
                // Binary: 4-byte len + 1-byte subtype + len bytes
                let bin_len = read_bson_i32(doc, pos, end)?;
                pos += 4;
                if bin_len < 0
                    || pos
                        .checked_add(1 + bin_len as usize)
                        .is_none_or(|p| p > end)
                {
                    return Err(tr("Truncated BSON binary value in archive prelude").into());
                }
                pos += 1 + bin_len as usize;
            }
            0x06 | 0x0A | 0x7F | 0xFF => {
                // Undefined, Null, MaxKey, MinKey (0 bytes)
            }
            0x07 => {
                // ObjectId (12 bytes)
                pos = pos
                    .checked_add(12)
                    .filter(|&p| p <= end)
                    .ok_or_else(|| tr("Truncated BSON ObjectId in archive prelude").to_string())?;
            }
            0x08 => {
                // Boolean (1 byte)
                pos = pos
                    .checked_add(1)
                    .filter(|&p| p <= end)
                    .ok_or_else(|| tr("Truncated BSON boolean in archive prelude").to_string())?;
            }
            0x0B => {
                // Regex: two C-strings
                for _ in 0..2 {
                    let nul = doc[pos..end]
                        .iter()
                        .position(|&b| b == 0)
                        .ok_or_else(|| tr("Unterminated BSON regex in archive prelude").to_string())?;
                    pos += nul + 1;
                }
            }
            0x0C => {
                // DBPointer: string + 12 bytes
                let s_len = read_bson_i32(doc, pos, end)?;
                pos += 4;
                if s_len < 1
                    || pos
                        .checked_add(s_len as usize + 12)
                        .is_none_or(|p| p > end)
                {
                    return Err(tr("Truncated BSON DBPointer in archive prelude").into());
                }
                pos += s_len as usize + 12;
            }
            0x10 => {
                // Int32 (4 bytes)
                pos = pos
                    .checked_add(4)
                    .filter(|&p| p <= end)
                    .ok_or_else(|| tr("Truncated BSON Int32 in archive prelude").to_string())?;
            }
            0x13 => {
                // Decimal128 (16 bytes)
                pos = pos
                    .checked_add(16)
                    .filter(|&p| p <= end)
                    .ok_or_else(|| tr("Truncated BSON Decimal128 in archive prelude").to_string())?;
            }
            other => {
                return Err(trf!("Unsupported BSON element type 0x{type_code} in MongoDB archive prelude", type_code = format!("{:02x}", other)));
            }
        }
    }
    Ok(None)
}

fn read_bson_i32(doc: &[u8], pos: usize, end: usize) -> Result<i32, String> {
    if pos.checked_add(4).is_none_or(|p| p > end) {
        return Err(tr("Truncated BSON length in archive prelude").into());
    }
    Ok(i32::from_le_bytes([
        doc[pos],
        doc[pos + 1],
        doc[pos + 2],
        doc[pos + 3],
    ]))
}

/// Probes `path` to determine its [`RestoreFormat`] and verify compatibility with `engine`.
pub fn probe_restore_file(path: &Path, engine: EngineKind) -> Result<RestoreFileProbe, String> {
    let dialect = backup_dialect(engine)
        .as_supported()
        .ok_or_else(|| trf!("Restore is not supported for {engine}", engine = format!("{:?}", engine)))?;
    let meta = std::fs::metadata(path).map_err(|e| trf!("Cannot read file: {err}", err = e))?;
    if !meta.is_file() {
        return Err(tr("Selected path is not a regular file").into());
    }
    let file_size = meta.len();
    if file_size == 0 {
        return Err(tr("Backup file is empty (0 bytes)").into());
    }

    let mut f = std::fs::File::open(path).map_err(|e| trf!("Cannot open file: {err}", err = e))?;
    let mut header = [0u8; 265];
    let n = f
        .read(&mut header)
        .map_err(|e| trf!("Cannot read file header: {err}", err = e))?;
    let format = dialect.probe_restore_file(&header[..n], path)?;
    let source_databases = match format {
        RestoreFormat::MongoArchive => {
            f.seek(SeekFrom::Start(0))
                .map_err(|e| trf!("Cannot seek archive file: {err}", err = e))?;
            let mut reader = BufReader::new(f);
            parse_mongo_archive_source_dbs(&mut reader)?
        }
        RestoreFormat::MongoArchiveGzip => {
            f.seek(SeekFrom::Start(0))
                .map_err(|e| trf!("Cannot seek archive file: {err}", err = e))?;
            let mut decoder = GzDecoder::new(BufReader::new(f));
            parse_mongo_archive_source_dbs(&mut decoder)?
        }
        RestoreFormat::KeyValueDump => {
            check_header(path)?;
            Vec::new()
        }
        _ => Vec::new(),
    };
    Ok(RestoreFileProbe {
        path: path.to_path_buf(),
        format,
        file_size,
        source_databases,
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
        assert_eq!(
            rewrite_extension(Path::new("/tmp/app.archive.gz"), BackupFormat::MongoArchive),
            PathBuf::from("/tmp/app.archive")
        );
        assert_eq!(
            rewrite_extension(Path::new("/tmp/app.archive"), BackupFormat::MongoArchiveGzip),
            PathBuf::from("/tmp/app.archive.gz")
        );
        assert_eq!(
            rewrite_extension(Path::new("/tmp/db0.mkv.gz"), BackupFormat::KeyValueDump),
            PathBuf::from("/tmp/db0.mkv.gz")
        );
    }

    #[test]
    fn probe_mongo_archive_plain_and_gzipped_extracts_sorted_unique_dbs() {
        use flate2::Compression;
        use flate2::write::GzEncoder;
        use std::io::Write;

        let make_doc = |fields: &[(&str, &str)]| {
            let mut body = Vec::new();
            for (k, v) in fields {
                body.push(0x02);
                body.extend_from_slice(k.as_bytes());
                body.push(0x00);
                body.extend_from_slice(&((v.len() + 1) as i32).to_le_bytes());
                body.extend_from_slice(v.as_bytes());
                body.push(0x00);
            }
            let total = (4 + body.len() + 1) as i32;
            let mut d = Vec::with_capacity(total as usize);
            d.extend_from_slice(&total.to_le_bytes());
            d.extend_from_slice(&body);
            d.push(0x00);
            d
        };

        let mut raw = Vec::new();
        // Test real mongodump LE magic 0x8199e26d as well
        raw.extend_from_slice(&0x8199_e26du32.to_le_bytes());
        raw.extend_from_slice(&make_doc(&[("version", "0.1")]));
        raw.extend_from_slice(&make_doc(&[("db", "zeta"), ("collection", "c1")]));
        raw.extend_from_slice(&make_doc(&[("db", "alpha"), ("collection", "c2")]));
        raw.extend_from_slice(&make_doc(&[("db", "zeta"), ("collection", "c3")]));
        raw.extend_from_slice(&0xFFFF_FFFFu32.to_le_bytes());

        let dir = tempfile::tempdir().unwrap();
        let plain = dir.path().join("dump.archive");
        std::fs::write(&plain, &raw).unwrap();
        let p1 = probe_restore_file(&plain, EngineKind::MongoDb).unwrap();
        assert_eq!(p1.format, RestoreFormat::MongoArchive);
        assert_eq!(p1.source_databases, vec!["alpha", "zeta"]);
        assert!(probe_restore_file(&plain, EngineKind::Postgres).is_err());

        let gz = dir.path().join("dump.archive.gz");
        let mut enc = GzEncoder::new(Vec::new(), Compression::default());
        enc.write_all(&raw).unwrap();
        std::fs::write(&gz, enc.finish().unwrap()).unwrap();
        let p2 = probe_restore_file(&gz, EngineKind::MongoDb).unwrap();
        assert_eq!(p2.format, RestoreFormat::MongoArchiveGzip);
        assert_eq!(p2.source_databases, vec!["alpha", "zeta"]);

        // A gzipped plain SQL file must be rejected by MongoDB probe (invalid archive magic inside gzip).
        let sql_gz = dir.path().join("bad.sql.gz");
        let mut enc2 = GzEncoder::new(Vec::new(), Compression::default());
        enc2.write_all(b"SELECT 1;\n").unwrap();
        std::fs::write(&sql_gz, enc2.finish().unwrap()).unwrap();
        assert!(probe_restore_file(&sql_gz, EngineKind::MongoDb).is_err());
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
    fn progress_shows_the_number_of_keys_when_there_is_one() {
        let progress = BackupProgress::new();
        assert_eq!(progress.keys_text(), None);
        progress.keys_processed.store(1_200, Ordering::Relaxed);
        assert_eq!(progress.keys_text().unwrap(), "1,200 keys");
        progress.keys_total.store(5_000, Ordering::Relaxed);
        assert_eq!(progress.keys_text().unwrap(), "1,200 of 5,000 keys");
        progress.keys_total.store(900, Ordering::Relaxed);
        assert_eq!(progress.keys_text().unwrap(), "1,200 keys");
    }

    #[test]
    fn old_restore_options_do_not_replace_keys() {
        let options: RestoreOptions = serde_json::from_str("{}").unwrap();
        assert!(!options.replace_existing);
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
