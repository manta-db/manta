//! Native pure-Rust SQLite backup & restore using `rusqlite` and `flate2` (zero external CLI
//! required). Supports WAL-safe `VACUUM INTO` `.db` copies, full-fidelity `.sql`/`.sql.gz`
//! dumps (preserving `sqlite_sequence`, generated columns, triggers, views, indexes, BLOBs,
//! `REAL` NaN/Inf, and NUL-containing strings), and staging-safe restores.

use std::collections::HashSet;
use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use chrono::Utc;
use flate2::Compression;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use manta_core::connection::{ConnectionConfig, EngineKind, ResolvedSecrets};
use rusqlite::types::ValueRef;
use rusqlite::{Connection, OpenFlags};

use super::{
    BackupError, BackupFormat, BackupOptions, BackupProgress, BackupSummary, RestoreFormat,
    RestoreOptions, RestoreSummary,
};
use crate::connection_import::is_sqlite_memory;
use crate::grid::split_object_ref;

const SQLITE_MAGIC: &[u8; 16] = b"SQLite format 3\0";

fn quote_sqlite_ident(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

fn validate_sqlite_target(
    cfg: &ConnectionConfig,
    secrets: &ResolvedSecrets,
) -> Result<PathBuf, BackupError> {
    if secrets.sqlcipher_key.is_some() {
        return Err(BackupError::SqlCipherUnsupported);
    }
    let Some(path) = cfg.file_path.as_ref() else {
        return Err(BackupError::InvalidOptions(
            "SQLite connection has no database file path".into(),
        ));
    };
    let s = path.to_string_lossy();
    if is_sqlite_memory(&s) {
        return Err(BackupError::InMemoryUnsupported);
    }
    Ok(path.clone())
}

fn sibling_temp_path(target: &Path, tag: &str) -> PathBuf {
    let dir = target.parent().unwrap_or_else(|| Path::new("."));
    let stem = target
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "db".to_string());
    dir.join(format!(".{stem}.{tag}-{}.tmp", uuid::Uuid::new_v4()))
}

fn remove_wal_sidecars(db_path: &Path) {
    let mut wal = db_path.as_os_str().to_os_string();
    wal.push("-wal");
    let _ = std::fs::remove_file(&wal);
    let mut shm = db_path.as_os_str().to_os_string();
    shm.push("-shm");
    let _ = std::fs::remove_file(&shm);
}

/// Runs a native SQLite backup (blocking; call inside `spawn_blocking`).
pub fn backup_sqlite(
    cfg: &ConnectionConfig,
    secrets: &ResolvedSecrets,
    output_path: &Path,
    opts: &BackupOptions,
    progress: &BackupProgress,
    cancel: &Arc<AtomicBool>,
) -> Result<BackupSummary, BackupError> {
    let started = Instant::now();
    let db_path = validate_sqlite_target(cfg, secrets)?;
    if !db_path.is_file() {
        return Err(BackupError::Io(format!(
            "SQLite database file not found: {}",
            db_path.display()
        )));
    }
    if let Some(parent) = output_path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)
            .map_err(|e| BackupError::Io(format!("cannot create output directory: {e}")))?;
    }

    match opts.format {
        BackupFormat::SqliteFile => {
            backup_sqlite_file(&db_path, output_path, progress, cancel, started)
        }
        BackupFormat::SqlPlain => {
            backup_sqlite_sql(&db_path, output_path, false, opts, progress, cancel, started)
        }
        BackupFormat::SqlGzip => {
            backup_sqlite_sql(&db_path, output_path, true, opts, progress, cancel, started)
        }
        BackupFormat::PgCustom => Err(BackupError::UnsupportedFormat(
            "PostgreSQL custom archive format is not supported for SQLite".into(),
        )),
    }
}

fn backup_sqlite_file(
    db_path: &Path,
    output_path: &Path,
    progress: &BackupProgress,
    cancel: &Arc<AtomicBool>,
    started: Instant,
) -> Result<BackupSummary, BackupError> {
    progress.push_log("Opening SQLite database (read-only) for VACUUM INTO…", &[]);
    let conn = Connection::open_with_flags(
        db_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| BackupError::Io(format!("cannot open SQLite database: {e}")))?;
    let _ = conn.busy_timeout(std::time::Duration::from_secs(5));

    let cancel_flag = cancel.clone();
    conn.progress_handler(10_000, Some(move || cancel_flag.load(Ordering::Relaxed)));

    // `VACUUM INTO` requires a non-existent destination path.
    let tmp = sibling_temp_path(output_path, "backup");
    let tmp_str = tmp
        .to_str()
        .ok_or_else(|| BackupError::Io("Output path is not valid UTF-8".into()))?;
    let vacuum_res = conn.execute("VACUUM INTO ?1", [tmp_str]);
    conn.progress_handler(0, None::<fn() -> bool>);

    if let Err(err) = vacuum_res {
        let _ = std::fs::remove_file(&tmp);
        if cancel.load(Ordering::Relaxed) {
            return Err(BackupError::Cancelled);
        }
        return Err(BackupError::Io(format!("SQLite VACUUM INTO failed: {err}")));
    }

    if cancel.load(Ordering::Relaxed) {
        let _ = std::fs::remove_file(&tmp);
        return Err(BackupError::Cancelled);
    }

    let bytes_written = std::fs::metadata(&tmp).map(|m| m.len()).unwrap_or(0);
    if let Ok(f) = File::open(&tmp) {
        let _ = f.sync_all();
    }
    std::fs::rename(&tmp, output_path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        BackupError::Io(format!("cannot finalize backup file: {e}"))
    })?;

    progress.add_bytes(bytes_written);
    progress.push_log("SQLite file backup completed.", &[]);
    Ok(BackupSummary {
        output_path: output_path.to_path_buf(),
        bytes_written,
        elapsed_ms: started.elapsed().as_millis() as u64,
    })
}

struct CountingWriter<W: Write> {
    inner: W,
    progress: BackupProgress,
    written: u64,
}

impl<W: Write> CountingWriter<W> {
    fn new(inner: W, progress: BackupProgress) -> Self {
        Self {
            inner,
            progress,
            written: 0,
        }
    }
}

impl<W: Write> Write for CountingWriter<W> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let n = self.inner.write(buf)?;
        self.written += n as u64;
        self.progress.add_bytes(n as u64);
        Ok(n)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

fn backup_sqlite_sql(
    db_path: &Path,
    output_path: &Path,
    gzip: bool,
    opts: &BackupOptions,
    progress: &BackupProgress,
    cancel: &Arc<AtomicBool>,
    started: Instant,
) -> Result<BackupSummary, BackupError> {
    if !opts.include_schema && !opts.include_data {
        return Err(BackupError::InvalidOptions(
            "Select at least one of 'Include schema' or 'Include data'".into(),
        ));
    }
    progress.push_log("Opening SQLite database (read-only) for SQL dump…", &[]);
    let conn = Connection::open_with_flags(
        db_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| BackupError::Io(format!("cannot open SQLite database: {e}")))?;
    let _ = conn.busy_timeout(std::time::Duration::from_secs(5));

    let tmp = sibling_temp_path(output_path, "sqldump");
    let file = File::create(&tmp)
        .map_err(|e| BackupError::Io(format!("cannot create backup file: {e}")))?;

    let dump_result = if gzip {
        let enc = GzEncoder::new(BufWriter::new(file), Compression::default());
        let mut writer = CountingWriter::new(enc, progress.clone());
        let res = write_sqlite_sql_dump(&conn, opts, progress, cancel, &mut writer);
        if res.is_ok() {
            let enc = writer.inner;
            match enc.finish() {
                Ok(mut bw) => {
                    let _ = bw.flush();
                    if let Ok(inner_file) = bw.into_inner() {
                        let _ = inner_file.sync_all();
                    }
                    Ok(())
                }
                Err(e) => Err(BackupError::Io(format!("gzip finish failed: {e}"))),
            }
        } else {
            res
        }
    } else {
        let mut writer = CountingWriter::new(BufWriter::new(file), progress.clone());
        let res = write_sqlite_sql_dump(&conn, opts, progress, cancel, &mut writer);
        if res.is_ok() {
            let _ = writer.flush();
            if let Ok(inner_file) = writer.inner.into_inner() {
                let _ = inner_file.sync_all();
            }
        }
        res
    };

    if let Err(err) = dump_result {
        let _ = std::fs::remove_file(&tmp);
        return Err(err);
    }

    if cancel.load(Ordering::Relaxed) {
        let _ = std::fs::remove_file(&tmp);
        return Err(BackupError::Cancelled);
    }

    let bytes_written = std::fs::metadata(&tmp).map(|m| m.len()).unwrap_or(0);
    std::fs::rename(&tmp, output_path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        BackupError::Io(format!("cannot finalize backup file: {e}"))
    })?;

    progress.push_log("SQLite SQL dump completed.", &[]);
    Ok(BackupSummary {
        output_path: output_path.to_path_buf(),
        bytes_written,
        elapsed_ms: started.elapsed().as_millis() as u64,
    })
}

fn write_sqlite_sql_dump<W: Write>(
    conn: &Connection,
    opts: &BackupOptions,
    progress: &BackupProgress,
    cancel: &Arc<AtomicBool>,
    out: &mut W,
) -> Result<(), BackupError> {
    let io_err = |e: std::io::Error| BackupError::Io(format!("write backup failed: {e}"));

    writeln!(out, "PRAGMA foreign_keys=OFF;").map_err(io_err)?;
    writeln!(out, "BEGIN TRANSACTION;").map_err(io_err)?;

    let wanted_tables: Option<HashSet<String>> = if opts.tables.is_empty() {
        None
    } else {
        Some(
            opts.tables
                .iter()
                .map(|t| split_object_ref(EngineKind::Sqlite, t.trim()).1.to_lowercase())
                .collect(),
        )
    };

    // 1. Collect user tables.
    let mut tables: Vec<(String, String)> = Vec::new();
    {
        let mut stmt = conn
            .prepare(
                "SELECT name, sql FROM sqlite_master \
                 WHERE type = 'table' AND name NOT LIKE 'sqlite_%' AND sql IS NOT NULL \
                 ORDER BY rowid",
            )
            .map_err(|e| BackupError::Io(format!("cannot read sqlite_master: {e}")))?;
        let rows = stmt
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(|e| BackupError::Io(format!("cannot query sqlite_master: {e}")))?;
        for row in rows {
            let (name, sql) =
                row.map_err(|e| BackupError::Io(format!("cannot read table metadata: {e}")))?;
            if let Some(ref filter) = wanted_tables
                && !filter.contains(&name.to_lowercase())
            {
                continue;
            }
            tables.push((name, sql));
        }
    }

    progress.push_log(&format!("Dumping {} table(s)…", tables.len()), &[]);

    for (table_name, create_sql) in &tables {
        if cancel.load(Ordering::Relaxed) {
            return Err(BackupError::Cancelled);
        }
        let qname = quote_sqlite_ident(table_name);
        if opts.include_schema {
            if opts.add_drop {
                writeln!(out, "DROP TABLE IF EXISTS {qname};").map_err(io_err)?;
            }
            let stmt_sql = create_sql.trim().trim_end_matches(';');
            // Put `;` on its own line so any trailing `-- comment` in `sqlite_master.sql` never swallows `;`.
            writeln!(out, "{stmt_sql}\n;").map_err(io_err)?;
        }
        if opts.include_data {
            dump_table_rows(conn, table_name, cancel, out)?;
        }
    }

    // 2. Preserve `sqlite_sequence` for AUTOINCREMENT tables when dumping data.
    if opts.include_data && sqlite_sequence_exists(conn) {
        let mut seq_rows: Vec<(String, i64)> = Vec::new();
        let mut stmt = conn
            .prepare("SELECT name, seq FROM sqlite_sequence")
            .map_err(|e| BackupError::Io(format!("cannot read sqlite_sequence: {e}")))?;
        let rows = stmt
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))
            .map_err(|e| BackupError::Io(format!("cannot query sqlite_sequence: {e}")))?;
        for row in rows.flatten() {
            if let Some(ref filter) = wanted_tables
                && !filter.contains(&row.0.to_lowercase())
            {
                continue;
            }
            seq_rows.push(row);
        }
        if !seq_rows.is_empty() {
            if wanted_tables.is_none() {
                writeln!(out, "DELETE FROM \"sqlite_sequence\";").map_err(io_err)?;
            }
            for (name, seq) in seq_rows {
                let name_lit = format_sqlite_text(&name);
                if wanted_tables.is_some() {
                    writeln!(
                        out,
                        "DELETE FROM \"sqlite_sequence\" WHERE \"name\" = {name_lit};"
                    )
                    .map_err(io_err)?;
                }
                writeln!(
                    out,
                    "INSERT INTO \"sqlite_sequence\" (\"name\", \"seq\") VALUES ({name_lit}, {seq});"
                )
                .map_err(io_err)?;
            }
        }
    }

    // 3. Indexes, views, and triggers when `include_schema` is on.
    if opts.include_schema {
        let mut stmt = conn
            .prepare(
                "SELECT type, name, tbl_name, sql FROM sqlite_master \
                 WHERE type IN ('index', 'view', 'trigger') AND sql IS NOT NULL \
                 ORDER BY CASE type WHEN 'index' THEN 1 WHEN 'view' THEN 2 ELSE 3 END, rowid",
            )
            .map_err(|e| BackupError::Io(format!("cannot read secondary objects: {e}")))?;
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                ))
            })
            .map_err(|e| BackupError::Io(format!("cannot query secondary objects: {e}")))?;
        for row in rows {
            if cancel.load(Ordering::Relaxed) {
                return Err(BackupError::Cancelled);
            }
            let (obj_type, obj_name, tbl_name, sql) =
                row.map_err(|e| BackupError::Io(format!("cannot read object row: {e}")))?;
            if let Some(ref filter) = wanted_tables {
                // On partial-table dumps, only include indexes/triggers attached to selected tables.
                if obj_type == "view" || !filter.contains(&tbl_name.to_lowercase()) {
                    continue;
                }
            }
            if opts.add_drop {
                let drop_kw = match obj_type.as_str() {
                    "index" => "INDEX",
                    "view" => "VIEW",
                    "trigger" => "TRIGGER",
                    _ => continue,
                };
                writeln!(
                    out,
                    "DROP {drop_kw} IF EXISTS {};",
                    quote_sqlite_ident(&obj_name)
                )
                .map_err(io_err)?;
            }
            let stmt_sql = sql.trim().trim_end_matches(';');
            writeln!(out, "{stmt_sql}\n;").map_err(io_err)?;
        }
    }

    writeln!(out, "COMMIT;").map_err(io_err)?;
    Ok(())
}

fn sqlite_sequence_exists(conn: &Connection) -> bool {
    conn.query_row(
        "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'sqlite_sequence'",
        [],
        |_| Ok(()),
    )
    .is_ok()
}

fn dump_table_rows<W: Write>(
    conn: &Connection,
    table_name: &str,
    cancel: &Arc<AtomicBool>,
    out: &mut W,
) -> Result<(), BackupError> {
    let io_err = |e: std::io::Error| BackupError::Io(format!("write backup failed: {e}"));
    let qtable = quote_sqlite_ident(table_name);

    // Use `PRAGMA table_xinfo` so GENERATED columns (`hidden != 0`) are excluded from INSERTs.
    let mut cols: Vec<String> = Vec::new();
    {
        let pragma = format!("PRAGMA table_xinfo({qtable})");
        let mut stmt = conn
            .prepare(&pragma)
            .map_err(|e| BackupError::Io(format!("cannot inspect columns of {table_name}: {e}")))?;
        // PRAGMA table_xinfo columns: 0=cid, 1=name, 2=type, 3=notnull, 4=dflt_value, 5=pk, 6=hidden
        let rows = stmt
            .query_map([], |r| Ok((r.get::<_, String>(1)?, r.get::<_, i64>(6)?)))
            .map_err(|e| BackupError::Io(format!("cannot read columns of {table_name}: {e}")))?;
        for row in rows {
            let (col_name, hidden) =
                row.map_err(|e| BackupError::Io(format!("cannot read column info: {e}")))?;
            if hidden == 0 {
                cols.push(col_name);
            }
        }
    }
    if cols.is_empty() {
        return Ok(());
    }

    let col_list = cols
        .iter()
        .map(|c| quote_sqlite_ident(c))
        .collect::<Vec<_>>()
        .join(", ");
    let select_sql = format!("SELECT {col_list} FROM {qtable}");
    let mut stmt = conn
        .prepare(&select_sql)
        .map_err(|e| BackupError::Io(format!("cannot select from {table_name}: {e}")))?;
    let mut rows = stmt
        .query([])
        .map_err(|e| BackupError::Io(format!("cannot query {table_name}: {e}")))?;

    let mut row_count: u64 = 0;
    while let Some(row) = rows
        .next()
        .map_err(|e| BackupError::Io(format!("error reading row from {table_name}: {e}")))?
    {
        row_count += 1;
        if row_count.is_multiple_of(256) && cancel.load(Ordering::Relaxed) {
            return Err(BackupError::Cancelled);
        }
        write!(out, "INSERT INTO {qtable} ({col_list}) VALUES (").map_err(io_err)?;
        for idx in 0..cols.len() {
            if idx > 0 {
                write!(out, ", ").map_err(io_err)?;
            }
            let val = row
                .get_ref(idx)
                .map_err(|e| BackupError::Io(format!("cannot read cell value: {e}")))?;
            write_sqlite_literal(val, out).map_err(io_err)?;
        }
        writeln!(out, ");").map_err(io_err)?;
    }

    Ok(())
}

fn format_sqlite_text(s: &str) -> String {
    if !s.contains('\0') {
        return format!("'{}'", s.replace('\'', "''"));
    }
    // Split on NUL bytes and join via `char(0)` so SQLite's C parser never truncates the literal.
    s.split('\0')
        .map(|part| format!("'{}'", part.replace('\'', "''")))
        .collect::<Vec<_>>()
        .join("||char(0)||")
}

fn write_sqlite_literal<W: Write>(val: ValueRef<'_>, out: &mut W) -> std::io::Result<()> {
    match val {
        ValueRef::Null => write!(out, "NULL"),
        ValueRef::Integer(n) => write!(out, "{n}"),
        ValueRef::Real(f) => {
            if f.is_nan() {
                write!(out, "NULL")
            } else if f.is_infinite() {
                if f.is_sign_positive() {
                    write!(out, "9e999")
                } else {
                    write!(out, "-9e999")
                }
            } else {
                let s = f.to_string();
                if !s.contains('.') && !s.contains('e') && !s.contains('E') {
                    write!(out, "{s}.0")
                } else {
                    write!(out, "{s}")
                }
            }
        }
        ValueRef::Text(bytes) => {
            let text = String::from_utf8_lossy(bytes);
            write!(out, "{}", format_sqlite_text(&text))
        }
        ValueRef::Blob(bytes) => {
            write!(out, "X'")?;
            for b in bytes {
                write!(out, "{b:02X}")?;
            }
            write!(out, "'")
        }
    }
}

// --------------------------------------------------------------------------- SQLite Restore

/// Runs a native SQLite restore (blocking; caller MUST hold `ConnectionManager::begin_maintenance`
/// before calling so no driver/tab/agent can touch the database file concurrently).
pub fn restore_sqlite(
    cfg: &ConnectionConfig,
    secrets: &ResolvedSecrets,
    input_path: &Path,
    format: RestoreFormat,
    opts: &RestoreOptions,
    progress: &BackupProgress,
    cancel: &Arc<AtomicBool>,
) -> Result<RestoreSummary, BackupError> {
    let started = Instant::now();
    let db_path = validate_sqlite_target(cfg, secrets)?;
    if let Some(parent) = db_path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)
            .map_err(|e| BackupError::Io(format!("cannot create database directory: {e}")))?;
    }

    match format {
        RestoreFormat::SqliteFile => {
            restore_sqlite_file(&db_path, input_path, progress, cancel, started)
        }
        RestoreFormat::SqlPlain => {
            restore_sqlite_sql(&db_path, input_path, false, opts, progress, cancel, started)
        }
        RestoreFormat::SqlGzip => {
            restore_sqlite_sql(&db_path, input_path, true, opts, progress, cancel, started)
        }
        RestoreFormat::PgArchive => Err(BackupError::UnsupportedFormat(
            "PostgreSQL archives cannot be restored into SQLite".into(),
        )),
    }
}

/// Creates a WAL-checkpointed pre-restore safety snapshot of `db_path` (if it exists).
fn create_pre_restore_snapshot(db_path: &Path, progress: &BackupProgress) -> Option<PathBuf> {
    if !db_path.is_file() {
        return None;
    }
    let stamp = Utc::now().format("%Y%m%d_%H%M%S");
    let bak_path = {
        let mut candidate = {
            let mut os = db_path.as_os_str().to_os_string();
            os.push(format!(".pre-restore-{stamp}.bak"));
            PathBuf::from(os)
        };
        if candidate.exists() {
            for seq in 1u32..=999 {
                let mut os = db_path.as_os_str().to_os_string();
                os.push(format!(".pre-restore-{stamp}-{seq}.bak"));
                let next = PathBuf::from(os);
                if !next.exists() {
                    candidate = next;
                    break;
                }
            }
        }
        candidate
    };

    // Attempt WAL checkpoint + VACUUM INTO so WAL changes are captured in the safety snapshot.
    let vacuum_ok = (|| -> Option<()> {
        let conn = Connection::open(db_path).ok()?;
        let _ = conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);");
        let bak_str = bak_path.to_str()?;
        conn.execute("VACUUM INTO ?1", [bak_str]).ok()?;
        Some(())
    })()
    .is_some();

    if vacuum_ok {
        progress.push_log(
            &format!("Saved pre-restore snapshot: {}", bak_path.display()),
            &[],
        );
        return Some(bak_path);
    }

    // Fallback to raw file copy if the existing DB is corrupt/unreadable.
    let _ = std::fs::remove_file(&bak_path);
    if std::fs::copy(db_path, &bak_path).is_ok() {
        progress.push_log(
            &format!("Saved raw pre-restore copy: {}", bak_path.display()),
            &[],
        );
        return Some(bak_path);
    }
    None
}

fn restore_sqlite_file(
    db_path: &Path,
    input_path: &Path,
    progress: &BackupProgress,
    cancel: &Arc<AtomicBool>,
    started: Instant,
) -> Result<RestoreSummary, BackupError> {
    // Verify SQLite magic header before touching target.
    let mut header = [0u8; 16];
    {
        let mut f = File::open(input_path)
            .map_err(|e| BackupError::Io(format!("cannot open backup file: {e}")))?;
        f.read_exact(&mut header)
            .map_err(|_| BackupError::UnsupportedFormat("File is not a valid SQLite 3 database".into()))?;
    }
    if &header != SQLITE_MAGIC {
        return Err(BackupError::UnsupportedFormat(
            "File does not have a valid SQLite 3 database header".into(),
        ));
    }

    let pre_restore_backup = create_pre_restore_snapshot(db_path, progress);

    let tmp = sibling_temp_path(db_path, "restore");
    let mut src = File::open(input_path)
        .map_err(|e| BackupError::Io(format!("cannot open backup file: {e}")))?;
    let mut dst = File::create(&tmp)
        .map_err(|e| BackupError::Io(format!("cannot create staging file: {e}")))?;
    let mut buf = [0u8; 64 * 1024];
    let mut total: u64 = 0;
    loop {
        if cancel.load(Ordering::Relaxed) {
            drop(dst);
            let _ = std::fs::remove_file(&tmp);
            return Err(BackupError::Cancelled);
        }
        let n = src
            .read(&mut buf)
            .map_err(|e| {
                let _ = std::fs::remove_file(&tmp);
                BackupError::Io(format!("read backup failed: {e}"))
            })?;
        if n == 0 {
            break;
        }
        dst.write_all(&buf[..n]).map_err(|e| {
            let _ = std::fs::remove_file(&tmp);
            BackupError::Io(format!("write staging file failed: {e}"))
        })?;
        total += n as u64;
        progress.add_bytes(n as u64);
    }
    dst.sync_all().map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        BackupError::Io(format!("sync staging file failed: {e}"))
    })?;
    drop(dst);

    remove_wal_sidecars(db_path);
    std::fs::rename(&tmp, db_path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        BackupError::Io(format!("cannot replace SQLite database file: {e}"))
    })?;

    progress.push_log("SQLite database file restored.", &[]);
    Ok(RestoreSummary {
        input_path: input_path.to_path_buf(),
        bytes_read: total,
        elapsed_ms: started.elapsed().as_millis() as u64,
        pre_restore_backup,
    })
}

fn restore_sqlite_sql(
    db_path: &Path,
    input_path: &Path,
    gzip: bool,
    opts: &RestoreOptions,
    progress: &BackupProgress,
    cancel: &Arc<AtomicBool>,
    started: Instant,
) -> Result<RestoreSummary, BackupError> {
    let pre_restore_backup = create_pre_restore_snapshot(db_path, progress);

    let staging_path = sibling_temp_path(db_path, "restore");
    // Seed the staging DB from the existing DB when `!clean_before_restore` so data-only and
    // partial-table SQL dumps apply cleanly without wiping unrelated tables!
    if db_path.is_file() && !opts.clean_before_restore {
        progress.push_log("Seeding staging database from existing SQLite file…", &[]);
        let seeded = (|| -> Option<()> {
            let src = Connection::open_with_flags(
                db_path,
                OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
            )
            .ok()?;
            let dst_str = staging_path.to_str()?;
            src.execute("VACUUM INTO ?1", [dst_str]).ok()?;
            Some(())
        })()
        .is_some();
        if !seeded {
            let _ = std::fs::remove_file(&staging_path);
            std::fs::copy(db_path, &staging_path).map_err(|e| {
                BackupError::Io(format!("cannot seed staging SQLite database: {e}"))
            })?;
        }
    }

    let read_res = read_sql_input(input_path, gzip, progress, cancel);
    let (sql_text, bytes_read) = match read_res {
        Ok(v) => v,
        Err(err) => {
            let _ = std::fs::remove_file(&staging_path);
            return Err(err);
        }
    };

    let stmts = split_sqlite_statements(&sql_text);
    progress.push_log(&format!("Executing {} SQL statement(s)…", stmts.len()), &[]);

    let exec_result = (|| -> Result<(), BackupError> {
        let conn = Connection::open(&staging_path)
            .map_err(|e| BackupError::Io(format!("cannot open staging SQLite database: {e}")))?;
        let cancel_flag = cancel.clone();
        conn.progress_handler(10_000, Some(move || cancel_flag.load(Ordering::Relaxed)));

        for (i, stmt) in stmts.iter().enumerate() {
            if cancel.load(Ordering::Relaxed) {
                return Err(BackupError::Cancelled);
            }
            if let Err(err) = conn.execute_batch(stmt) {
                if cancel.load(Ordering::Relaxed) {
                    return Err(BackupError::Cancelled);
                }
                let msg = format!("Statement {} failed: {err}", i + 1);
                progress.push_log(&msg, &[]);
                if opts.stop_on_error {
                    return Err(BackupError::ProcessFailed {
                        exit_code: Some(1),
                        stderr_tail: msg,
                    });
                }
            }
        }
        conn.progress_handler(0, None::<fn() -> bool>);
        let _ = conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);");
        Ok(())
    })();

    if let Err(err) = exec_result {
        let _ = std::fs::remove_file(&staging_path);
        remove_wal_sidecars(&staging_path);
        return Err(err);
    }

    if let Ok(f) = File::open(&staging_path) {
        let _ = f.sync_all();
    }
    remove_wal_sidecars(&staging_path);
    remove_wal_sidecars(db_path);
    std::fs::rename(&staging_path, db_path).map_err(|e| {
        let _ = std::fs::remove_file(&staging_path);
        BackupError::Io(format!("cannot finalize restored SQLite database: {e}"))
    })?;

    progress.push_log("SQLite SQL restore completed.", &[]);
    Ok(RestoreSummary {
        input_path: input_path.to_path_buf(),
        bytes_read,
        elapsed_ms: started.elapsed().as_millis() as u64,
        pre_restore_backup,
    })
}

fn read_sql_input(
    input_path: &Path,
    gzip: bool,
    progress: &BackupProgress,
    cancel: &Arc<AtomicBool>,
) -> Result<(String, u64), BackupError> {
    let file = File::open(input_path)
        .map_err(|e| BackupError::Io(format!("cannot open SQL backup file: {e}")))?;
    let mut reader: Box<dyn Read> = if gzip {
        Box::new(GzDecoder::new(BufReader::new(file)))
    } else {
        Box::new(BufReader::new(file))
    };
    let mut bytes = Vec::new();
    let mut chunk = [0u8; 64 * 1024];
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(BackupError::Cancelled);
        }
        let n = reader
            .read(&mut chunk)
            .map_err(|e| BackupError::Io(format!("cannot read SQL backup: {e}")))?;
        if n == 0 {
            break;
        }
        bytes.extend_from_slice(&chunk[..n]);
        progress.add_bytes(n as u64);
    }
    let len = bytes.len() as u64;
    let text = String::from_utf8(bytes)
        .map_err(|e| BackupError::Io(format!("SQL backup is not valid UTF-8: {e}")))?;
    Ok((text, len))
}

// --------------------------------------------------------------------------- Trigger-aware SQLite splitter

/// Splits a SQLite SQL script into executable statements, respecting quotes, comments, and
/// `CREATE [TEMP|TEMPORARY] TRIGGER ... BEGIN ... END;` blocks (including nested `CASE ... END`).
pub fn split_sqlite_statements(sql: &str) -> Vec<String> {
    let mut statements = Vec::new();
    let bytes = sql.as_bytes();
    let len = bytes.len();

    let mut stmt_start = 0usize;
    let mut i = 0usize;
    let mut in_trigger_header = false;
    let mut in_trigger_body = false;
    let mut case_depth: usize = 0;
    // Track recent keywords at top of statement to recognize `CREATE [TEMP|TEMPORARY] TRIGGER`.
    let mut stmt_words: Vec<String> = Vec::new();

    while i < len {
        let b = bytes[i];

        // Single-line comment `-- ...`
        if b == b'-' && i + 1 < len && bytes[i + 1] == b'-' {
            i += 2;
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        // Block comment `/* ... */`
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < len && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(len);
            continue;
        }
        // Quoted strings / identifiers: `'...'`, `"..."`, `` `...` ``
        if matches!(b, b'\'' | b'"' | b'`') {
            let q = b;
            i += 1;
            while i < len {
                if bytes[i] == q {
                    if i + 1 < len && bytes[i + 1] == q {
                        i += 2;
                        continue;
                    }
                    i += 1;
                    break;
                }
                i += 1;
            }
            continue;
        }
        // Bracketed SQLite identifier `[...]`
        if b == b'[' {
            i += 1;
            while i < len && bytes[i] != b']' {
                i += 1;
            }
            if i < len {
                i += 1;
            }
            continue;
        }

        // Identifiers / SQL keywords.
        if b.is_ascii_alphabetic() || b == b'_' {
            let start = i;
            while i < len && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            let word = sql[start..i].to_ascii_uppercase();
            if stmt_words.len() < 4 {
                stmt_words.push(word.clone());
                if is_create_trigger_prefix(&stmt_words) {
                    in_trigger_header = true;
                }
            }
            if in_trigger_header && !in_trigger_body && word == "BEGIN" {
                in_trigger_body = true;
                case_depth = 0;
            } else if in_trigger_body {
                if word == "CASE" {
                    case_depth += 1;
                } else if word == "END" {
                    if case_depth > 0 {
                        case_depth -= 1;
                    } else {
                        in_trigger_body = false;
                        in_trigger_header = false;
                    }
                }
            }
            continue;
        }

        if b == b';' && !in_trigger_body {
            let piece = sql[stmt_start..=i].trim();
            if !piece.is_empty() && piece != ";" {
                statements.push(piece.to_string());
            }
            i += 1;
            stmt_start = i;
            stmt_words.clear();
            in_trigger_header = false;
            in_trigger_body = false;
            case_depth = 0;
            continue;
        }

        i += 1;
    }

    let tail = sql[stmt_start..].trim();
    if !tail.is_empty() && tail != ";" {
        statements.push(tail.to_string());
    }
    statements
}

fn is_create_trigger_prefix(words: &[String]) -> bool {
    match words {
        [a, b, ..] if a == "CREATE" && b == "TRIGGER" => true,
        [a, b, c, ..] if a == "CREATE" && (b == "TEMP" || b == "TEMPORARY") && c == "TRIGGER" => {
            true
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use manta_core::connection::EnvTag;

    fn sqlite_cfg(path: &Path) -> ConnectionConfig {
        let mut cfg = ConnectionConfig::new("sq", EngineKind::Sqlite, EnvTag::Local);
        cfg.file_path = Some(path.to_path_buf());
        cfg
    }

    #[test]
    fn sqlite_file_backup_and_restore_preserves_wal_and_creates_bak() {
        let dir = tempfile::tempdir().unwrap();
        let src_path = dir.path().join("src.db");
        {
            let conn = Connection::open(&src_path).unwrap();
            conn.execute_batch(
                "PRAGMA journal_mode=WAL;
                 CREATE TABLE items (id INTEGER PRIMARY KEY, label TEXT);
                 INSERT INTO items VALUES (1, 'alpha'), (2, 'beta');",
            )
            .unwrap();
        }
        let bak_file = dir.path().join("backup.db");
        let opts = BackupOptions::default_for(EngineKind::Sqlite);
        let progress = BackupProgress::new();
        let cancel = Arc::new(AtomicBool::new(false));
        let summary = backup_sqlite(
            &sqlite_cfg(&src_path),
            &ResolvedSecrets::default(),
            &bak_file,
            &opts,
            &progress,
            &cancel,
        )
        .unwrap();
        assert!(summary.bytes_written > 0);
        assert!(bak_file.is_file());

        // Mutate source, then restore from backup.db.
        {
            let conn = Connection::open(&src_path).unwrap();
            conn.execute("DELETE FROM items", []).unwrap();
        }
        let restore_sum = restore_sqlite(
            &sqlite_cfg(&src_path),
            &ResolvedSecrets::default(),
            &bak_file,
            RestoreFormat::SqliteFile,
            &RestoreOptions::default(),
            &BackupProgress::new(),
            &cancel,
        )
        .unwrap();
        assert!(restore_sum.pre_restore_backup.as_ref().is_some_and(|p| p.is_file()));

        let conn = Connection::open(&src_path).unwrap();
        let count: i64 = conn
            .query_row("SELECT COUNT(*) FROM items", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 2);
    }

    #[test]
    fn sqlite_sql_gz_round_trips_generated_cols_autoincrement_triggers_blobs_reals_and_nul() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("rich.db");
        {
            let conn = Connection::open(&src).unwrap();
            conn.execute_batch(
                "CREATE TABLE products (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    name TEXT,
                    price REAL,
                    doubled REAL GENERATED ALWAYS AS (price * 2.0) STORED,
                    raw BLOB
                );
                CREATE TABLE audit (msg TEXT);
                CREATE INDEX idx_products_name ON products(name);
                CREATE VIEW v_products AS SELECT id, name FROM products;
                CREATE TRIGGER trg_prod_ins AFTER INSERT ON products
                BEGIN
                    INSERT INTO audit(msg) VALUES (
                        CASE WHEN NEW.price > 10 THEN 'expensive' ELSE 'cheap' END
                    );
                END;",
            )
            .unwrap();
            conn.execute(
                "INSERT INTO products (name, price, raw) VALUES (?1, ?2, ?3)",
                rusqlite::params!["a\0b'c", 12.0f64, vec![0xDEu8, 0xAD, 0xBE, 0xEF]],
            )
            .unwrap();
            conn.execute("DELETE FROM products", []).unwrap();
            conn.execute(
                "INSERT INTO products (name, price, raw) VALUES (?1, ?2, ?3)",
                rusqlite::params!["second", f64::INFINITY, vec![1u8, 2]],
            )
            .unwrap();
        }

        let dump_path = dir.path().join("rich.sql.gz");
        let mut opts = BackupOptions::default_for(EngineKind::Sqlite);
        opts.format = BackupFormat::SqlGzip;
        opts.add_drop = true;
        let cancel = Arc::new(AtomicBool::new(false));

        backup_sqlite(
            &sqlite_cfg(&src),
            &ResolvedSecrets::default(),
            &dump_path,
            &opts,
            &BackupProgress::new(),
            &cancel,
        )
        .unwrap();

        let restored = dir.path().join("restored.db");
        restore_sqlite(
            &sqlite_cfg(&restored),
            &ResolvedSecrets::default(),
            &dump_path,
            RestoreFormat::SqlGzip,
            &RestoreOptions {
                clean_before_restore: true,
                stop_on_error: true,
                single_transaction: false,
                custom_tool_path: None,
            },
            &BackupProgress::new(),
            &cancel,
        )
        .unwrap();

        let conn = Connection::open(&restored).unwrap();
        let (id, name, price, doubled, raw): (i64, String, f64, f64, Vec<u8>) = conn
            .query_row(
                "SELECT id, name, price, doubled, raw FROM products",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .unwrap();
        assert_eq!(id, 2);
        assert_eq!(name, "second");
        assert!(price.is_infinite() && price.is_sign_positive());
        assert!(doubled.is_infinite());
        assert_eq!(raw, vec![1u8, 2]);

        // AUTOINCREMENT sequence preserved: next insert gets id 3.
        conn.execute("INSERT INTO products (name, price) VALUES ('third', 5.0)", [])
            .unwrap();
        let max_id: i64 = conn
            .query_row("SELECT MAX(id) FROM products", [], |r| r.get(0))
            .unwrap();
        assert_eq!(max_id, 3);

        // Trigger restored and fired for 'third'.
        let last_audit: String = conn
            .query_row("SELECT msg FROM audit ORDER BY rowid DESC LIMIT 1", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(last_audit, "cheap");
    }

    #[test]
    fn sqlite_data_only_and_partial_table_restore_preserve_existing_tables_and_failed_restore_is_safe()
    {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("app.db");
        {
            let conn = Connection::open(&db).unwrap();
            conn.execute_batch(
                "CREATE TABLE keep_me (id INTEGER PRIMARY KEY);
                 INSERT INTO keep_me VALUES (42);
                 CREATE TABLE users (id INTEGER PRIMARY KEY, name TEXT);
                 INSERT INTO users VALUES (1, 'alice');",
            )
            .unwrap();
        }

        // Data-only dump of `users`.
        let data_only = dir.path().join("users_data.sql");
        let mut opts = BackupOptions::default_for(EngineKind::Sqlite);
        opts.format = BackupFormat::SqlPlain;
        opts.include_schema = false;
        opts.include_data = true;
        opts.tables = vec!["users".into()];
        let cancel = Arc::new(AtomicBool::new(false));
        backup_sqlite(
            &sqlite_cfg(&db),
            &ResolvedSecrets::default(),
            &data_only,
            &opts,
            &BackupProgress::new(),
            &cancel,
        )
        .unwrap();

        // Clear `users` in live DB, then restore data-only dump with `clean_before_restore = false`.
        {
            let conn = Connection::open(&db).unwrap();
            conn.execute("DELETE FROM users", []).unwrap();
        }
        restore_sqlite(
            &sqlite_cfg(&db),
            &ResolvedSecrets::default(),
            &data_only,
            RestoreFormat::SqlPlain,
            &RestoreOptions {
                clean_before_restore: false,
                stop_on_error: true,
                single_transaction: false,
                custom_tool_path: None,
            },
            &BackupProgress::new(),
            &cancel,
        )
        .unwrap();

        let conn = Connection::open(&db).unwrap();
        let user: String = conn
            .query_row("SELECT name FROM users WHERE id = 1", [], |r| r.get(0))
            .unwrap();
        let kept: i64 = conn
            .query_row("SELECT id FROM keep_me", [], |r| r.get(0))
            .unwrap();
        assert_eq!(user, "alice");
        assert_eq!(kept, 42, "unrelated table must be preserved");
        drop(conn);

        // Broken SQL restore must NOT corrupt live DB.
        let bad_sql = dir.path().join("broken.sql");
        std::fs::write(&bad_sql, "DROP TABLE keep_me; THIS IS INVALID SQL;").unwrap();
        let err = restore_sqlite(
            &sqlite_cfg(&db),
            &ResolvedSecrets::default(),
            &bad_sql,
            RestoreFormat::SqlPlain,
            &RestoreOptions::default(),
            &BackupProgress::new(),
            &cancel,
        );
        assert!(err.is_err());

        let conn = Connection::open(&db).unwrap();
        let still_kept: i64 = conn
            .query_row("SELECT id FROM keep_me", [], |r| r.get(0))
            .unwrap();
        assert_eq!(still_kept, 42);
    }

    #[test]
    fn rejects_sqlcipher_and_in_memory_sqlite() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = sqlite_cfg(&dir.path().join("x.db"));
        let secrets = ResolvedSecrets {
            sqlcipher_key: Some("k".into()),
            ..Default::default()
        };
        assert!(matches!(
            backup_sqlite(
                &cfg,
                &secrets,
                &dir.path().join("out.db"),
                &BackupOptions::default_for(EngineKind::Sqlite),
                &BackupProgress::new(),
                &Arc::new(AtomicBool::new(false)),
            ),
            Err(BackupError::SqlCipherUnsupported)
        ));

        let mem_cfg = sqlite_cfg(Path::new(":memory:"));
        assert!(matches!(
            backup_sqlite(
                &mem_cfg,
                &ResolvedSecrets::default(),
                &dir.path().join("out.db"),
                &BackupOptions::default_for(EngineKind::Sqlite),
                &BackupProgress::new(),
                &Arc::new(AtomicBool::new(false)),
            ),
            Err(BackupError::InMemoryUnsupported)
        ));
    }

    #[test]
    fn regression_trailing_line_comment_in_ddl_and_same_second_bak_disambiguation() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("comment.db");
        {
            let conn = Connection::open(&src).unwrap();
            conn.execute_batch(
                "CREATE TABLE t (id INTEGER PRIMARY KEY);
                 CREATE VIEW v AS SELECT id FROM t -- trailing comment in sqlite_master",
            )
            .unwrap();
        }
        let sql_out = dir.path().join("comment.sql");
        let mut opts = BackupOptions::default_for(EngineKind::Sqlite);
        opts.format = BackupFormat::SqlPlain;
        let cancel = Arc::new(AtomicBool::new(false));
        backup_sqlite(
            &sqlite_cfg(&src),
            &ResolvedSecrets::default(),
            &sql_out,
            &opts,
            &BackupProgress::new(),
            &cancel,
        )
        .unwrap();

        let target = dir.path().join("restored_comment.db");
        let r1 = restore_sqlite(
            &sqlite_cfg(&target),
            &ResolvedSecrets::default(),
            &sql_out,
            RestoreFormat::SqlPlain,
            &RestoreOptions {
                clean_before_restore: true,
                stop_on_error: true,
                single_transaction: false,
                custom_tool_path: None,
            },
            &BackupProgress::new(),
            &cancel,
        )
        .unwrap();
        assert!(r1.pre_restore_backup.is_none());

        // Two restores back-to-back within the same second produce distinct `.bak` files.
        let r2 = restore_sqlite(
            &sqlite_cfg(&target),
            &ResolvedSecrets::default(),
            &sql_out,
            RestoreFormat::SqlPlain,
            &RestoreOptions {
                clean_before_restore: true,
                stop_on_error: true,
                single_transaction: false,
                custom_tool_path: None,
            },
            &BackupProgress::new(),
            &cancel,
        )
        .unwrap();
        let r3 = restore_sqlite(
            &sqlite_cfg(&target),
            &ResolvedSecrets::default(),
            &sql_out,
            RestoreFormat::SqlPlain,
            &RestoreOptions {
                clean_before_restore: true,
                stop_on_error: true,
                single_transaction: false,
                custom_tool_path: None,
            },
            &BackupProgress::new(),
            &cancel,
        )
        .unwrap();
        assert_ne!(r2.pre_restore_backup, r3.pre_restore_backup);
        assert!(r2.pre_restore_backup.unwrap().is_file());
        assert!(r3.pre_restore_backup.unwrap().is_file());
    }
}
