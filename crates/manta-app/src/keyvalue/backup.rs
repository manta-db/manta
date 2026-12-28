//! The built-in backup of a key-value database, and its restore.
//!
//! The file is gzip with one JSON document per line: a [`BackupHeader`], then one [`Line`] per key,
//! then a [`Footer`]. The values are what the server's own `DUMP` gives, so only a server that
//! knows their format can read them.

use crate::i18n::{mark, tr};
use crate::trf;
use std::borrow::Cow;
use std::collections::HashSet;
use std::fs::File;
use std::io::{
    self, BufRead as _, BufReader, BufWriter, ErrorKind, Read as _, Seek as _, Write as _,
};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use flate2::Compression;
use flate2::bufread::GzDecoder;
use flate2::write::GzEncoder;
use manta_core::MantaError;
use manta_core::driver::{DriverAdapter, Value};
use manta_core::keyvalue::{
    KvBytes, KvDumpEntry, KvRestoreOutcome, KvScanRequest, KvTopology, MAYBE_SAVED,
};
use serde::{Deserialize, Serialize};

use super::{Restarts, check_primary};
use crate::backup::{BackupError, BackupProgress, RestoreOptions, sibling_temp_path};
use crate::grid::thousands;

const FORMAT: u32 = 1;
/// Keys per command. Small at first, so a database of large values does not fill the memory.
const FIRST_BATCH: usize = 10;
const MAX_BATCH: usize = 200;
const MIB: usize = 1024 * 1024;
/// The next batch is half as long after more than this, and a restore sends what it has.
const LARGE_BATCH: usize = 32 * MIB;
/// The next batch is twice as long after less than this.
const SMALL_BATCH: usize = 8 * MIB;
/// Keys that one scan looks for.
const SCAN_TARGET: usize = 500;
const MAX_HEADER: u64 = 64 * 1024;
/// The largest argument that a server accepts, unless its `proto-max-bulk-len` is changed.
#[cfg(not(test))]
const MAX_ARGUMENT: usize = 512 * MIB;
#[cfg(test)]
const MAX_ARGUMENT: usize = 3 * MIB;
/// How many keys a message names.
const NAMED_KEYS: usize = 3;
/// The first byte of a dump whose type comes from a module. The ID of the module follows.
const MODULE_VALUE: u8 = 7;

pub(crate) const GZIP_MAGIC: [u8; 2] = [0x1f, 0x8b];
pub(crate) const NOT_A_BACKUP: &str =
    mark("This is not a key-value backup made by Manta (.mkv.gz). It cannot be restored here.");

/// The first line of the file.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BackupHeader {
    #[serde(rename = "manta_kv")]
    pub format: u32,
    pub engine: String,
    pub server_version: String,
    pub database: String,
}

/// A key, its expiry in Unix milliseconds and its dump.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Line<'a> {
    #[serde(borrow)]
    k: Cow<'a, str>,
    // Without this, a line that lost its expiry would be a key without one.
    #[serde(deserialize_with = "Option::deserialize")]
    x: Option<u64>,
    #[serde(borrow)]
    d: Cow<'a, str>,
}

/// The last line: how many keys the file has.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Footer {
    keys: u64,
}

/// How many keys the batch after one of `size` keys and `bytes` bytes has.
fn next_batch(size: usize, bytes: usize) -> usize {
    match bytes {
        SMALL_BATCH..=LARGE_BATCH => size,
        ..SMALL_BATCH => (size * 2).min(MAX_BATCH),
        _ => (size / 2).max(1),
    }
}

fn payload_bytes(entries: &[KvDumpEntry]) -> usize {
    entries.iter().map(|entry| entry.payload.len()).sum()
}

fn count(progress: &BackupProgress, entries: &[KvDumpEntry]) {
    progress.add_bytes(payload_bytes(entries) as u64);
    progress
        .keys_processed
        .fetch_add(entries.len() as u64, Ordering::Relaxed);
}

/// `'a', 'b', 'c' and 2 more.` for `total` keys, of which `named` has the first ones.
fn key_list(named: &[String], total: u64) -> String {
    let names = named.join(", ");
    match total - named.len() as u64 {
        0 => format!("{names}."),
        more => trf!("{names} and {count} more.", names = names, count = thousands(more)),
    }
}

/// The keys whose values a server with default settings does not accept in a restore.
#[derive(Debug, Default)]
pub struct TooLarge {
    keys: u64,
    named: Vec<String>,
}

impl TooLarge {
    fn add(&mut self, entries: &[KvDumpEntry]) {
        for entry in entries
            .iter()
            .filter(|entry| entry.payload.len() > MAX_ARGUMENT)
        {
            self.keys += 1;
            if self.named.len() < NAMED_KEYS {
                self.named.push(format!("'{}'", entry.key.display()));
            }
        }
    }

    /// What the user should know about these keys, if there are any.
    pub fn notice(&self) -> Option<String> {
        let names = key_list(&self.named, self.keys);
        match self.keys {
            0 => None,
            1 => Some(trf!(
                "1 key with a value of more than 512 MiB: {names} To restore them, the server needs a higher proto-max-bulk-len.",
                names = names,
            )),
            keys => Some(trf!(
                "{count} keys with a value of more than 512 MiB: {names} To restore them, the server needs a higher proto-max-bulk-len.",
                count = thousands(keys),
                names = names,
            )),
        }
    }
}

/// Runs work on files and gzip off the async threads.
async fn blocking<T: Send + 'static>(
    job: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, BackupError> {
    let done = tokio::task::spawn_blocking(job).await;
    done.unwrap_or_else(|e| Err(trf!("Background task failed: {err}", err = e)))
        .map_err(BackupError::Io)
}

// ------------------------------------------------------------------------------------ Writing

/// A backup that is written beside its target. It is removed unless [`Self::finish`] succeeds.
struct NewFile {
    gzip: Option<GzEncoder<BufWriter<File>>>,
    temp: PathBuf,
    target: PathBuf,
    keys: u64,
}

impl Drop for NewFile {
    fn drop(&mut self) {
        // Windows does not remove an open file.
        drop(self.gzip.take());
        let _ = std::fs::remove_file(&self.temp);
    }
}

fn write_failed(e: impl std::fmt::Display) -> String {
    trf!("Cannot write the backup file: {err}", err = e)
}

impl NewFile {
    fn create(target: PathBuf, header: &BackupHeader) -> Result<Self, String> {
        if target.is_dir() {
            return Err(write_failed(tr("the output file is a folder")));
        }
        let temp = sibling_temp_path(&target, "backup");
        let file = File::create_new(&temp).map_err(write_failed)?;
        let gzip = GzEncoder::new(BufWriter::new(file), Compression::default());
        let mut new = Self {
            gzip: Some(gzip),
            temp,
            target,
            keys: 0,
        };
        new.line(header)?;
        Ok(new)
    }

    fn line(&mut self, line: &impl Serialize) -> Result<(), String> {
        let mut text = serde_json::to_vec(line).map_err(write_failed)?;
        text.push(b'\n');
        match &mut self.gzip {
            Some(gzip) => gzip.write_all(&text).map_err(write_failed),
            None => Err(write_failed("it is closed")),
        }
    }

    fn add(&mut self, entries: &[KvDumpEntry]) -> Result<(), String> {
        for entry in entries {
            self.line(&Line {
                k: BASE64.encode(&entry.key.0).into(),
                x: entry.expire_at_ms,
                d: BASE64.encode(&entry.payload).into(),
            })?;
            self.keys += 1;
        }
        Ok(())
    }

    /// Puts the complete file in the place of the target.
    fn finish(mut self) -> Result<u64, String> {
        self.line(&Footer { keys: self.keys })?;
        if let Some(gzip) = self.gzip.take() {
            let file = gzip.finish().map_err(write_failed)?;
            let file = file
                .into_inner()
                .map_err(|e| write_failed(e.into_error()))?;
            file.sync_all().map_err(write_failed)?;
        }
        std::fs::rename(&self.temp, &self.target).map_err(write_failed)?;
        Ok(self.keys)
    }
}

/// Writes every key of `database` to `out` and returns how many. `out` changes only at the end.
pub async fn run_kv_backup(
    driver: &dyn DriverAdapter,
    database: &str,
    out: &Path,
    progress: &BackupProgress,
    cancel: &AtomicBool,
) -> Result<u64, BackupError> {
    let (keys, _) = back_up(driver, database, out, progress, cancel).await?;
    Ok(keys)
}

/// [`run_kv_backup`] that also returns the keys which are hard to restore.
pub(crate) async fn back_up(
    driver: &dyn DriverAdapter,
    database: &str,
    out: &Path,
    progress: &BackupProgress,
    cancel: &AtomicBool,
) -> Result<(u64, TooLarge), BackupError> {
    let failed = |e: manta_core::MantaError| BackupError::Io(e.to_string());
    let stopped = || match cancel.load(Ordering::Relaxed) {
        true => Err(BackupError::Cancelled),
        false => Ok(()),
    };
    stopped()?;
    let server = driver.kv_capabilities().await.map_err(failed)?;
    let header = BackupHeader {
        format: FORMAT,
        engine: server.server_name,
        server_version: server.server_version,
        database: database.into(),
    };
    // Reading works without this answer.
    let primary = async || driver.kv_primary(database).await.ok().flatten();
    let before = primary().await;
    let target = out.to_path_buf();
    let mut file = blocking(move || NewFile::create(target, &header)).await?;
    progress.push_log(tr("Reading keys…"), &[]);

    // shortcut: every key name stays in memory, because a scan can repeat a key. Use a file on disk
    // when the names of one database do not fit.
    let mut seen = HashSet::new();
    let (mut names, mut cursor, mut more) = (Vec::<KvBytes>::new(), None, true);
    let mut size = FIRST_BATCH;
    let mut too_large = TooLarge::default();
    let mut restarts = Restarts::default();
    let mut server = 0;
    loop {
        while more && names.len() < size {
            stopped()?;
            if cursor.is_none() {
                server = driver.kv_server_changes(database);
            }
            let request = KvScanRequest {
                pattern: KvBytes(b"*".to_vec()),
                type_filter: None,
                cursor,
                target: SCAN_TARGET,
            };
            let page = driver.kv_scan(database, request).await.map_err(failed)?;
            progress
                .keys_total
                .store(page.total_keys, Ordering::Relaxed);
            let keys = page.keys.into_iter().map(|info| info.key);
            names.extend(keys.filter(|key| seen.insert(key.clone())));
            cursor = page.next_cursor;
            more = cursor.is_some() || page.restart;
            let stop = || cancel.load(Ordering::Relaxed);
            restarts.after_page(page.restart, stop).await.map_err(failed)?;
        }
        if names.is_empty() {
            if driver.kv_server_changes(database) == server {
                break;
            }
            // The last values came from another process, which may lack some of the keys.
            more = true;
            let stop = || cancel.load(Ordering::Relaxed);
            restarts.after_page(true, stop).await.map_err(failed)?;
            continue;
        }
        stopped()?;
        let batch: Vec<KvBytes> = names.drain(..size.min(names.len())).collect();
        let entries = driver.kv_dump(database, &batch).await.map_err(failed)?;
        // A later scan may find the others at the process that has them.
        if entries.len() < batch.len() {
            let found: HashSet<&KvBytes> = entries.iter().map(|entry| &entry.key).collect();
            for key in batch.iter().filter(|key| !found.contains(key)) {
                seen.remove(key);
            }
        }
        size = next_batch(size, payload_bytes(&entries));
        count(progress, &entries);
        too_large.add(&entries);
        file = blocking(move || file.add(&entries).map(|()| file)).await?;
    }
    stopped()?;
    // The later scans fail at a new primary, but not the values after the last scan.
    if before.is_some() && primary().await.is_some_and(|now| Some(now) != before) {
        return Err(BackupError::Io(
            tr("another server has become the primary during the backup, so keys may be missing. \
             Start the backup again")
                .into(),
        ));
    }
    let keys = blocking(move || file.finish()).await?;
    Ok((keys, too_large))
}

// ------------------------------------------------------------------------------------ Reading

/// Reads a backup key by key and refuses everything that is not as [`NewFile`] writes it.
struct OpenFile {
    header: BackupHeader,
    lines: BufReader<GzDecoder<BufReader<File>>>,
    keys: u64,
    ended: bool,
}

fn read_failed(e: io::Error) -> String {
    match e.kind() {
        ErrorKind::UnexpectedEof => tr("The backup file is cut off.").into(),
        ErrorKind::InvalidInput | ErrorKind::InvalidData => {
            trf!("The backup file is damaged: {err}.", err = e)
        }
        _ => trf!("Cannot read the backup file: {err}", err = e),
    }
}

impl OpenFile {
    fn open(path: &Path) -> Result<Self, String> {
        Self::start(File::open(path).map_err(read_failed)?)
    }

    fn start(file: File) -> Result<Self, String> {
        #[derive(Deserialize)]
        struct Format {
            manta_kv: u32,
        }
        let mut file = BufReader::new(file);
        if !file
            .fill_buf()
            .map_err(read_failed)?
            .starts_with(&GZIP_MAGIC)
        {
            return Err(tr(NOT_A_BACKUP).into());
        }
        let mut lines = BufReader::new(GzDecoder::new(file));
        let mut line = Vec::new();
        let read = lines.by_ref().take(MAX_HEADER).read_until(b'\n', &mut line);
        read.map_err(|e| match e.kind() {
            ErrorKind::InvalidInput | ErrorKind::InvalidData => tr(NOT_A_BACKUP).into(),
            _ => read_failed(e),
        })?;
        let format: Format = serde_json::from_slice(&line).map_err(|_| tr(NOT_A_BACKUP))?;
        if format.manta_kv != FORMAT {
            return Err(trf!("The backup file has format {format}. This version of Manta reads only format {supported}.", format = format.manta_kv, supported = FORMAT));
        }
        let header = serde_json::from_slice(&line)
            .map_err(|_| tr("The backup file is damaged: its first line cannot be read."))?;
        Ok(Self {
            header,
            lines,
            keys: 0,
            ended: false,
        })
    }

    /// The next key, or `None` after the last one if the file is complete.
    fn next(&mut self) -> Result<Option<KvDumpEntry>, String> {
        if self.ended {
            return Ok(None);
        }
        let mut line = Vec::new();
        self.lines
            .read_until(b'\n', &mut line)
            .map_err(read_failed)?;
        if line.is_empty() {
            return Err(tr("The backup file is not complete: its last line is missing.").into());
        }
        // Without the error of the parser, which can repeat a part of the line.
        let damaged = || match self.keys {
            1 => tr("The backup file is damaged after 1 key.").to_string(),
            keys => trf!("The backup file is damaged after {count} keys.", count = thousands(keys)),
        };
        if line.starts_with(br#"{"keys":"#) {
            let footer: Footer = serde_json::from_slice(&line).map_err(|_| damaged())?;
            if footer.keys != self.keys {
                let expected = thousands(footer.keys);
                return Err(match self.keys {
                    1 => trf!(
                        "The backup file is damaged: it has 1 key, but should have {expected}.",
                        expected = expected,
                    ),
                    keys => trf!(
                        "The backup file is damaged: it has {count} keys, but should have {expected}.",
                        count = thousands(keys),
                        expected = expected,
                    ),
                });
            }
            // Reading to the end of the gzip stream also checks its checksum.
            let text = self.lines.fill_buf().map_err(read_failed)?;
            let ends = text.is_empty()
                && self
                    .lines
                    .get_mut()
                    .get_mut()
                    .fill_buf()
                    .map_err(read_failed)?
                    .is_empty();
            if !ends {
                return Err(tr("The backup file is damaged: something follows its last line.").into());
            }
            self.ended = true;
            return Ok(None);
        }
        let Line { k, x, d } = serde_json::from_slice(&line).map_err(|_| damaged())?;
        if x.is_some_and(|at| i64::try_from(at).is_err()) {
            return Err(damaged());
        }
        let entry = KvDumpEntry {
            key: KvBytes(BASE64.decode(&*k).map_err(|_| damaged())?),
            expire_at_ms: x,
            payload: BASE64.decode(&*d).map_err(|_| damaged())?,
        };
        self.keys += 1;
        Ok(Some(entry))
    }

    /// The keys that a restore sends together. Empty at the end.
    fn batch(&mut self) -> Result<Vec<KvDumpEntry>, String> {
        let (mut entries, mut bytes) = (Vec::new(), 0);
        while entries.len() < MAX_BATCH && bytes < LARGE_BATCH {
            let Some(entry) = self.next()? else {
                break;
            };
            bytes += entry.payload.len();
            entries.push(entry);
        }
        Ok(entries)
    }

    async fn read_batch(mut self) -> Result<(Self, Vec<KvDumpEntry>), BackupError> {
        blocking(move || self.batch().map(|entries| (self, entries))).await
    }

    /// Starts again with the same file, also if another one has its name now.
    fn rewind(self) -> Result<Self, String> {
        let mut file = self.lines.into_inner().into_inner().into_inner();
        file.rewind().map_err(read_failed)?;
        Self::start(file)
    }
}

/// Refuses a file that does not start like a backup.
pub(crate) fn check_header(path: &Path) -> Result<(), String> {
    OpenFile::open(path).map(drop)
}

/// Reads the whole file. Returns its first line and its number of keys if nothing is wrong with it.
pub fn verify_file(path: &Path) -> Result<(BackupHeader, u64), String> {
    let mut file = OpenFile::open(path)?;
    while file.next()?.is_some() {}
    Ok((file.header, file.keys))
}

/// What a user should see of a file before they restore it.
pub struct FileInfo {
    pub header: BackupHeader,
    pub keys: u64,
    /// How many of the keys have expired.
    pub expired: u64,
    pub too_large: TooLarge,
}

/// A file that [`verify_file`] accepts.
pub struct CheckedFile {
    pub info: FileInfo,
    file: OpenFile,
    /// The smallest value of each kind in the file.
    samples: Vec<KvDumpEntry>,
    /// When the last key expires. `u64::MAX` if one never does.
    last_expiry: u64,
}

/// The time of the server in Unix milliseconds.
pub async fn server_time(driver: &dyn DriverAdapter, database: &str) -> Result<u64, String> {
    let time = driver.execute_read(database, "TIME", None).await;
    let rows = time.map_err(|e| e.to_string())?.rows;
    let part = |row: usize| match rows.get(row)?.last()? {
        Value::Text(number) => number.parse::<u64>().ok(),
        _ => None,
    };
    let time = part(0).zip(part(1));
    time.map(|(secs, micros)| secs * 1000 + micros / 1000)
        .ok_or_else(|| tr("the answer to TIME is not a time").into())
}

/// [`verify_file`] in the background. It ends when `cancel` is set or the future is dropped.
/// [`FileInfo::expired`] is about the time `now`, in Unix milliseconds.
pub async fn check_file(
    path: &Path,
    now: u64,
    progress: &BackupProgress,
    cancel: &AtomicBool,
) -> Result<CheckedFile, BackupError> {
    let path = path.to_path_buf();
    let mut file = blocking(move || OpenFile::open(&path)).await?;
    let (mut samples, mut too_large) = (Vec::new(), TooLarge::default());
    let (mut expired, mut last_expiry) = (0, 0);
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(BackupError::Cancelled);
        }
        let entries;
        (file, entries) = file.read_batch().await?;
        if entries.is_empty() {
            break;
        }
        count(progress, &entries);
        too_large.add(&entries);
        for entry in entries {
            let expiry = entry.expire_at_ms.unwrap_or(u64::MAX);
            expired += u64::from(expiry <= now);
            last_expiry = last_expiry.max(expiry);
            add_sample(&mut samples, entry);
        }
    }
    Ok(CheckedFile {
        info: FileInfo {
            header: file.header.clone(),
            keys: file.keys,
            expired,
            too_large,
        },
        file,
        samples,
        last_expiry,
    })
}

fn add_sample(samples: &mut Vec<KvDumpEntry>, entry: KvDumpEntry) {
    fn kind(entry: &KvDumpEntry) -> &[u8] {
        let end = if entry.payload.first() == Some(&MODULE_VALUE) {
            10
        } else {
            1
        };
        &entry.payload[..end.min(entry.payload.len())]
    }
    match samples
        .iter_mut()
        .find(|sample| kind(sample) == kind(&entry))
    {
        Some(sample) if sample.payload.len() > entry.payload.len() => *sample = entry,
        Some(_) => {}
        None => samples.push(entry),
    }
}

/// What the user should know before a restore of a file with `header` into a server of `engine`.
pub fn file_notice(header: &BackupHeader, engine: &str, server_version: &str) -> Option<String> {
    let from = format!("{} {}", header.engine, header.server_version);
    if header.engine != engine {
        return Some(trf!(
            "The file comes from another engine: {source}. The server may refuse it.",
            source = from,
        ));
    }
    let release = |version: &str| {
        let mut parts = version.split('.').map(|part| part.parse::<u32>().ok());
        Some((parts.next()??, parts.next()??))
    };
    (release(&header.server_version)? > release(server_version)?).then(|| {
        trf!(
            "The file comes from a newer server: {source}. This one is {version}. The server may refuse it.",
            source = from,
            version = server_version,
        )
    })
}

// ---------------------------------------------------------------------------------- Restoring

/// How far a restore came.
struct Restore {
    /// How many keys the file has, if that is known.
    total: Option<u64>,
    outcome: KvRestoreOutcome,
    /// How many keys of the last batch were sent, but not answered, and the size of that batch.
    unknown: (usize, usize),
    /// What happened to the keys that the database had.
    cleared: Option<&'static str>,
}

impl Restore {
    fn new(total: Option<u64>) -> Self {
        let outcome = KvRestoreOutcome {
            restored: 0,
            skipped: 0,
            failed: Vec::new(),
        };
        Self {
            total,
            outcome,
            unknown: (0, 0),
            cleared: None,
        }
    }

    /// The error of a restore that ends here.
    fn stop(self, cancelled: bool, why: impl Into<String>) -> BackupError {
        let mut lines = vec![why.into(), restore_text(&self.outcome, self.total)];
        let (unknown, sent) = self.unknown;
        if unknown > 0 {
            let count = thousands(sent as u64);
            lines.push(match sent {
                // One node of a cluster may be silent while the others answer.
                _ if unknown < sent => trf!(
                    "The result of {unknown} of the last {count} keys is unknown.",
                    unknown = thousands(unknown as u64),
                    count = count,
                ),
                1 => tr("The result of the last 1 key is unknown.").into(),
                _ => trf!("The result of the last {count} keys is unknown.", count = count),
            });
        }
        lines.extend(self.cleared.map(String::from));
        BackupError::Incomplete {
            cancelled,
            message: lines.join("\n"),
        }
    }

    /// Like [`Self::stop`], when another server may have become the primary since the first change.
    /// `told`: `why` is of [`check_primary`], so it says that changes may be lost.
    fn stop_at_new_primary(mut self, why: &MantaError, told: bool) -> BackupError {
        self.cleared = self.cleared.map(|_| {
            tr("The keys that the database had before were deleted, but the new primary may not know \
             that: they may still be there.")
        });
        let why = why.to_string();
        let mut text = format!("{}.", why.trim_end_matches('.'));
        // An error of the driver can say it too, always in English.
        if !told && !text.contains("may be lost") {
            text.push(' ');
            text += tr("Changes from the seconds before may be lost.");
        }
        self.stop(false, text)
    }
}

fn restore_text(outcome: &KvRestoreOutcome, total: Option<u64>) -> String {
    let count = thousands(outcome.restored);
    let mut text = match (total, outcome.restored) {
        (Some(1), _) => trf!("Restored {count} of 1 key.", count = count),
        (Some(total), _) => {
            trf!("Restored {count} of {total} keys.", count = count, total = thousands(total))
        }
        (None, 1) => tr("Restored 1 key.").into(),
        (None, _) => trf!("Restored {count} keys.", count = count),
    };
    if outcome.skipped > 0 {
        text.push(' ');
        text += &match outcome.skipped {
            1 => tr("Skipped 1 key: they exist already or have expired.").to_string(),
            skipped => trf!(
                "Skipped {count} keys: they exist already or have expired.",
                count = thousands(skipped),
            ),
        };
    }
    if !outcome.failed.is_empty() {
        let named: Vec<String> = outcome
            .failed
            .iter()
            .take(NAMED_KEYS)
            .map(|(key, why)| format!("'{}' ({})", key.display(), why.trim_end_matches('.')))
            .collect();
        let failed = outcome.failed.len() as u64;
        let names = key_list(&named, failed);
        text.push('\n');
        text += &match failed {
            1 => trf!("1 key failed: {names}", names = names),
            _ => trf!("{count} keys failed: {names}", count = thousands(failed), names = names),
        };
    }
    text
}

/// What to tell the user about a restore that sent every key: an error if some keys failed.
pub(crate) fn restore_end(outcome: &KvRestoreOutcome) -> Result<String, BackupError> {
    let total = outcome.restored + outcome.skipped + outcome.failed.len() as u64;
    let text = restore_text(outcome, Some(total));
    match outcome.failed.is_empty() {
        true => Ok(text),
        false => Err(BackupError::Incomplete {
            cancelled: false,
            message: text,
        }),
    }
}

fn wrong_version(why: &str) -> bool {
    why.contains("DUMP payload version")
}

/// Whether a node of a cluster did not get its keys. It would not get those of the next batch.
fn unreachable_node(why: &str) -> bool {
    why.starts_with("nothing was written")
}

/// Whether every other key would be refused for the same reason.
fn refuses_all(why: &str) -> bool {
    let state = [
        "OOM ",
        "READONLY ",
        "MISCONF ",
        "NOREPLICAS ",
        "LOADING ",
        "CLUSTERDOWN ",
        "MASTERDOWN ",
        "BUSY ",
    ];
    wrong_version(why)
        || unreachable_node(why)
        || state.iter().any(|code| why.starts_with(code))
        // The other `NOPERM` is about one key.
        || (why.starts_with("NOPERM") && why.contains("permissions to run"))
}

async fn explain(driver: &dyn DriverAdapter, header: &BackupHeader, why: &str) -> String {
    let why = why.trim_end_matches('.');
    if unreachable_node(why) {
        return format!("{why}.");
    }
    if !wrong_version(why) {
        return trf!("The server refused the data: {why}.", why = why);
    }
    let capabilities = driver.kv_capabilities().await;
    let from = format!("{} {}", header.engine, header.server_version);
    match capabilities {
        // The version is that of any node.
        Ok(c) if c.topology == KvTopology::Cluster => trf!(
            "The server cannot read the data of this file: {why}. The file comes from {source}. Every node of the cluster must be of the same engine with the same or a newer version.",
            why = why,
            source = from,
        ),
        capabilities => {
            let engine = || (driver.engine().spec().label.into(), String::new());
            let (name, version) =
                capabilities.map_or_else(|_| engine(), |c| (c.server_name, c.server_version));
            trf!(
                "The server cannot read the data of this file: {why}. The file comes from {source}, and this server is {server}. Use a server of the same engine with the same or a newer version.",
                why = why,
                source = from,
                server = format!("{name} {version}"),
            )
        }
    }
}

/// Asks the server, or every primary of a cluster, whether it can read `sample`: it checks the data
/// first and then stores no key whose time is over. Only a replica that accepts writes keeps the new key, hidden as expired. The
/// delete removes it, but the key stays there if no delete follows, because a later question is
/// refused or the restore is cancelled. `REPLACE` would delete the key.
///
/// The error says why no key may be deleted.
async fn try_sample(
    driver: &dyn DriverAdapter,
    database: &str,
    header: &BackupHeader,
    sample: KvDumpEntry,
) -> Result<(), String> {
    // A new name, because the server does not look at the data for a key that exists. It starts like
    // the key, so a user whose rights cover only some names may use it.
    let mut name = sample.key;
    name.0
        .extend_from_slice(format!(":manta-check-{}", uuid::Uuid::new_v4()).as_bytes());
    let payload = KvBytes(sample.payload).to_token();
    let unanswered = |why: &str| {
        let why = why.trim_end_matches('.');
        trf!("The server could not be asked whether it can read the file: {why}.", why = why)
    };
    let names = driver.kv_names_everywhere(database, name).await;
    for (name, node) in names.map_err(|e| unanswered(&e.to_string()))? {
        let command = format!("RESTORE {} 1 {payload} ABSTTL", name.to_token());
        let Err(e) = driver.execute_write(database, &command).await else {
            continue;
        };
        let mut why = e.to_string();
        let refused = matches!(e, MantaError::Driver(_)) || why.contains("NOPERM");
        // The driver says that the change may have been saved, but there is none.
        if !refused && why.contains(MAYBE_SAVED) {
            why = tr("the connection was lost before it answered").into();
        }
        if let Some(node) = node.filter(|node| !why.contains(node)) {
            why = format!("{} ({node})", why.trim_end_matches('.'));
        }
        return Err(match refused {
            true => explain(driver, header, &why).await,
            false => unanswered(&why),
        });
    }
    Ok(())
}

/// Writes the keys of `input` to `database`. The whole file is checked before anything changes.
pub async fn run_kv_restore(
    driver: &dyn DriverAdapter,
    database: &str,
    input: &Path,
    opts: &RestoreOptions,
    progress: &BackupProgress,
    cancel: &AtomicBool,
) -> Result<KvRestoreOutcome, BackupError> {
    restore_while(driver, database, input, opts, progress, cancel, || Ok(())).await
}

/// [`run_kv_restore`] that asks `check` before each write why the connection may not be used any
/// more.
pub(crate) async fn restore_while(
    driver: &dyn DriverAdapter,
    database: &str,
    input: &Path,
    opts: &RestoreOptions,
    progress: &BackupProgress,
    cancel: &AtomicBool,
    check: impl Fn() -> Result<(), String>,
) -> Result<KvRestoreOutcome, BackupError> {
    const CANCELLED: &str = mark("The restore was cancelled.");
    progress.push_log(tr("Checking the file…"), &[]);
    // The number of expired keys is only for the dialog.
    let checked = check_file(input, 0, progress, cancel).await;
    let CheckedFile {
        info: FileInfo { header, keys, .. },
        file,
        samples,
        last_expiry,
    } = checked.map_err(|e| match e {
        BackupError::Cancelled => Restore::new(None).stop(true, tr(CANCELLED)),
        e => Restore::new(None).stop(false, e.to_string()),
    })?;
    let mut run = Restore::new(Some(keys));
    let ask_primary = async || {
        let primary = driver.kv_primary(database).await;
        primary.map_err(|e| format!("{}.", e.to_string().trim_end_matches('.')))
    };
    let primary;
    let mut file = match blocking(move || file.rewind()).await {
        Ok(file) => file,
        Err(e) => return Err(run.stop(false, e.to_string())),
    };
    let restart = |counter: &AtomicU64, value| counter.store(value, Ordering::Relaxed);
    restart(&progress.bytes_processed, 0);
    restart(&progress.keys_processed, 0);
    restart(&progress.keys_total, keys);

    if opts.clean_before_restore {
        progress.push_log(tr("Asking the server whether it can read the file…"), &[]);
        // `kv_restore` needs the time too, so a user who may not read it must keep their keys.
        let why = match server_time(driver, database).await {
            Ok(now) if keys == 0 || last_expiry > now => None,
            Ok(_) => {
                Some(tr("All keys of the file have expired, so there is nothing to restore.").into())
            }
            Err(why) => {
                let why = why.trim_end_matches('.');
                Some(trf!("The server could not be asked for its time: {why}.", why = why))
            }
        };
        if let Some(why) = why {
            return Err(run.stop(false, trf!("{why} No key was deleted.", why = why)));
        }
        for sample in samples {
            if let Err(why) = check() {
                return Err(run.stop(false, why));
            }
            if let Err(why) = try_sample(driver, database, &header, sample).await {
                return Err(run.stop(false, trf!("{why} No key was deleted.", why = why)));
            }
        }
        if cancel.load(Ordering::Relaxed) {
            return Err(run.stop(true, tr(CANCELLED)));
        }
        if let Err(why) = check() {
            return Err(run.stop(false, why));
        }
        primary = match ask_primary().await {
            Ok(primary) => primary,
            Err(why) => return Err(run.stop(false, trf!("{why} No key was deleted.", why = why))),
        };
        progress.push_log(tr("Deleting all keys…"), &[]);
        if let Err(e) = driver.execute_write(database, "FLUSHDB ASYNC").await {
            let why = e.to_string();
            run.cleared = why
                .contains(MAYBE_SAVED)
                .then_some(tr("All keys that the database had may have been deleted."));
            let why = why.trim_end_matches('.');
            return Err(run.stop(false, trf!("The keys could not be deleted: {why}.", why = why)));
        }
        run.cleared = Some(tr("The keys that the database had before were deleted."));
        if let Err(e) = check_primary(driver, database, &primary).await {
            return Err(run.stop_at_new_primary(&e, true));
        }
    } else {
        // They can be large, and nothing asks about them.
        drop(samples);
        primary = match ask_primary().await {
            Ok(primary) => primary,
            Err(why) => return Err(run.stop(false, why)),
        };
    }

    progress.push_log(tr("Restoring keys…"), &[]);
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(run.stop(true, tr(CANCELLED)));
        }
        let entries;
        (file, entries) = match file.read_batch().await {
            Ok(read) => read,
            Err(e) => return Err(run.stop(false, e.to_string())),
        };
        if entries.is_empty() {
            return Ok(run.outcome);
        }
        if let Err(why) = check() {
            return Err(run.stop(false, why));
        }
        let part = match driver
            .kv_restore(database, &entries, opts.replace_existing)
            .await
        {
            Ok(part) => part,
            Err(e) => {
                let why = e.to_string();
                if why.contains(MAYBE_SAVED) {
                    run.unknown = (entries.len(), entries.len());
                }
                if check_primary(driver, database, &primary).await.is_err() {
                    return Err(run.stop_at_new_primary(&e, false));
                }
                return Err(run.stop(false, format!("{}.", why.trim_end_matches('.'))));
            }
        };
        count(progress, &entries);
        run.outcome.restored += part.restored;
        run.outcome.skipped += part.skipped;
        let (lost, failed): (Vec<_>, Vec<_>) =
            part.failed.into_iter().partition(|(_, why)| why.contains(MAYBE_SAVED));
        run.unknown = (lost.len(), entries.len());
        let fatal = failed
            .iter()
            .map(|(_, why)| why)
            .find(|why| refuses_all(why))
            .cloned();
        run.outcome.failed.extend(failed);
        if let Err(e) = check_primary(driver, database, &primary).await {
            return Err(run.stop_at_new_primary(&e, true));
        }
        if let Some((_, why)) = lost.into_iter().next() {
            return Err(run.stop(false, format!("{}.", why.trim_end_matches('.'))));
        }
        if let Some(why) = fatal {
            let why = explain(driver, &header, &why).await;
            return Err(run.stop(false, why));
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::pin::Pin;
    use std::sync::Mutex;

    use manta_core::Result;
    use manta_core::connection::EngineKind;
    use manta_core::driver::{
        CellEdit, DriverCapabilities, PageRequest, QueryResult, SchemaSummary,
    };
    use manta_core::keyvalue::{KvCapabilities, KvKeyInfo, KvScanPage, KvType};

    use super::*;

    const WRONG_VERSION: &str = "ERR DUMP payload version or checksum are wrong";

    fn key(name: &str) -> KvBytes {
        KvBytes(name.into())
    }

    fn entry(name: &str) -> KvDumpEntry {
        KvDumpEntry {
            key: key(name),
            expire_at_ms: None,
            payload: b"\0value".to_vec(),
        }
    }

    type Hook<A, T> = Box<dyn Fn(&Server, A) -> Option<Result<T>> + Send + Sync>;

    /// A server with one database.
    #[derive(Default)]
    struct Server {
        keys: Mutex<BTreeMap<Vec<u8>, KvDumpEntry>>,
        /// The answers to `kv_scan`, one by one.
        pages: Vec<Vec<KvBytes>>,
        /// The page after which the scan must start again, once.
        restart_after: Mutex<Option<usize>>,
        /// How many keys each `kv_dump` asked for.
        dumps: Mutex<Vec<usize>>,
        /// `RESTORE <number of keys>`, or the command of an `execute_write`.
        writes: Mutex<Vec<String>>,
        on_dump: Option<Hook<usize, Vec<KvDumpEntry>>>,
        on_restore: Option<Hook<Vec<KvDumpEntry>, KvRestoreOutcome>>,
        on_command: Option<Hook<String, QueryResult>>,
        /// The answer to `TIME`, in milliseconds.
        now: u64,
        refuses_time: bool,
        /// The answers to `kv_primary`, one by one. The last one stays.
        primaries: Mutex<Vec<&'static str>>,
        /// How often another process answered than before.
        changes: AtomicU64,
        /// The primaries, if this is a cluster. Without a port, one cannot be reached.
        nodes: Vec<&'static str>,
    }

    impl Server {
        /// Answers a scan with `per_page` keys at a time.
        fn with(entries: Vec<KvDumpEntry>, per_page: usize) -> Self {
            let keys: Vec<KvBytes> = entries.iter().map(|e| e.key.clone()).collect();
            Self {
                pages: keys.chunks(per_page).map(<[_]>::to_vec).collect(),
                keys: Mutex::new(entries.into_iter().map(|e| (e.key.0.clone(), e)).collect()),
                ..Self::default()
            }
        }

        fn many(count: usize) -> Self {
            Self::with(
                (0..count).map(|n| entry(&format!("k{n:05}"))).collect(),
                500,
            )
        }

        fn entries(&self) -> Vec<KvDumpEntry> {
            self.keys.lock().unwrap().values().cloned().collect()
        }

        fn writes(&self) -> Vec<String> {
            self.writes.lock().unwrap().clone()
        }
    }

    type Answer<'a, T> = Pin<Box<dyn Future<Output = Result<T>> + Send + 'a>>;

    impl DriverAdapter for Server {
        fn engine(&self) -> EngineKind {
            EngineKind::Redis
        }
        fn capabilities(&self) -> DriverCapabilities {
            unimplemented!()
        }
        fn kv_capabilities<'a, 'c>(&'a self) -> Answer<'c, KvCapabilities>
        where
            'a: 'c,
            Self: 'c,
        {
            Box::pin(async {
                Ok(KvCapabilities {
                    topology: match self.nodes.is_empty() {
                        true => KvTopology::Standalone,
                        false => KvTopology::Cluster,
                    },
                    server_name: "Redis".into(),
                    server_version: "8.2.1".into(),
                    acl: true,
                    hash_field_ttl: true,
                    json: true,
                    memory_usage: true,
                    unlink: true,
                    memory_doctor: true,
                    rewrite_aof: true,
                })
            })
        }
        /// The names end with the number of the node.
        fn kv_names_everywhere<'a, 'b, 'c>(
            &'a self,
            _: &'b str,
            name: KvBytes,
        ) -> Answer<'c, Vec<(KvBytes, Option<String>)>>
        where
            'a: 'c,
            'b: 'c,
            Self: 'c,
        {
            let of_node = |(i, node): (usize, &&str)| match node.contains(':') {
                true => {
                    let name = [&name.0[..], i.to_string().as_bytes()].concat();
                    Ok((KvBytes(name), Some(node.to_string())))
                }
                false => Err(MantaError::Connection(format!("{node} cannot be asked"))),
            };
            let names = match self.nodes.is_empty() {
                true => Ok(vec![(name.clone(), None)]),
                false => self.nodes.iter().enumerate().map(of_node).collect(),
            };
            Box::pin(async { names })
        }
        fn kv_primary<'a, 'b, 'c>(&'a self, _: &'b str) -> Answer<'c, Option<String>>
        where
            'a: 'c,
            'b: 'c,
            Self: 'c,
        {
            let mut left = self.primaries.lock().unwrap();
            let now = match left.len() {
                0 | 1 => left.first().copied(),
                _ => Some(left.remove(0)),
            };
            let now = match now {
                Some("") => Err(MantaError::Connection("No Sentinel answers".into())),
                now => Ok(now.map(String::from)),
            };
            Box::pin(async { now })
        }
        fn kv_server_changes(&self, _: &str) -> u64 {
            self.changes.load(Ordering::SeqCst)
        }
        fn kv_scan<'a, 'b, 'c>(&'a self, _: &'b str, req: KvScanRequest) -> Answer<'c, KvScanPage>
        where
            'a: 'c,
            'b: 'c,
            Self: 'c,
        {
            let at = req.cursor.map_or(0, |cursor| cursor.parse().unwrap());
            let restart = self
                .restart_after
                .lock()
                .unwrap()
                .take_if(|page| *page == at)
                .is_some();
            let info = |key: &KvBytes| KvKeyInfo {
                key: key.clone(),
                kv_type: KvType::String,
                ttl_ms: None,
            };
            let page = KvScanPage {
                keys: self.pages.get(at).into_iter().flatten().map(info).collect(),
                next_cursor: (!restart && at + 1 < self.pages.len()).then(|| (at + 1).to_string()),
                examined: 0,
                total_keys: self.keys.lock().unwrap().len() as u64,
                restart,
            };
            Box::pin(async { Ok(page) })
        }
        fn kv_dump<'a, 'b, 'k, 'c>(
            &'a self,
            _: &'b str,
            keys: &'k [KvBytes],
        ) -> Answer<'c, Vec<KvDumpEntry>>
        where
            'a: 'c,
            'b: 'c,
            'k: 'c,
            Self: 'c,
        {
            self.dumps.lock().unwrap().push(keys.len());
            let answer = self
                .on_dump
                .as_ref()
                .and_then(|hook| hook(self, keys.len()));
            let stored = self.keys.lock().unwrap();
            let entries = keys
                .iter()
                .filter_map(|key| stored.get(&key.0).cloned())
                .collect();
            Box::pin(async { answer.unwrap_or(Ok(entries)) })
        }
        fn kv_restore<'a, 'b, 'k, 'c>(
            &'a self,
            _: &'b str,
            entries: &'k [KvDumpEntry],
            replace: bool,
        ) -> Answer<'c, KvRestoreOutcome>
        where
            'a: 'c,
            'b: 'c,
            'k: 'c,
            Self: 'c,
        {
            self.writes
                .lock()
                .unwrap()
                .push(format!("RESTORE {}", entries.len()));
            let answer = self
                .on_restore
                .as_ref()
                .and_then(|hook| hook(self, entries.to_vec()));
            let answer = answer.unwrap_or_else(|| {
                let mut keys = self.keys.lock().unwrap();
                let mut outcome = Restore::new(None).outcome;
                for entry in entries {
                    if !replace && keys.contains_key(&entry.key.0) {
                        outcome.skipped += 1;
                    } else {
                        keys.insert(entry.key.0.clone(), entry.clone());
                        outcome.restored += 1;
                    }
                }
                Ok(outcome)
            });
            Box::pin(async { answer })
        }
        fn execute_write<'a, 'b, 'd, 'c>(
            &'a self,
            _: &'b str,
            command: &'d str,
        ) -> Answer<'c, QueryResult>
        where
            'a: 'c,
            'b: 'c,
            'd: 'c,
            Self: 'c,
        {
            self.writes.lock().unwrap().push(command.into());
            let answer = self
                .on_command
                .as_ref()
                .and_then(|hook| hook(self, command.into()));
            if answer.is_none() && command == "FLUSHDB ASYNC" {
                self.keys.lock().unwrap().clear();
            }
            Box::pin(async { answer.unwrap_or(Ok(QueryResult::default())) })
        }
        fn list_databases<'a, 'c>(&'a self) -> Answer<'c, Vec<String>>
        where
            'a: 'c,
            Self: 'c,
        {
            unimplemented!()
        }
        fn get_schema<'a, 'b, 'd, 'c>(
            &'a self,
            _: &'b str,
            _: Option<&'d str>,
        ) -> Answer<'c, SchemaSummary>
        where
            'a: 'c,
            'b: 'c,
            'd: 'c,
            Self: 'c,
        {
            unimplemented!()
        }
        fn fetch_page<'a, 'b, 'c>(&'a self, _: &'b str, _: PageRequest) -> Answer<'c, QueryResult>
        where
            'a: 'c,
            'b: 'c,
            Self: 'c,
        {
            unimplemented!()
        }
        fn execute_read<'a, 'b, 'd, 'c>(
            &'a self,
            _: &'b str,
            command: &'d str,
            _: Option<usize>,
        ) -> Answer<'c, QueryResult>
        where
            'a: 'c,
            'b: 'c,
            'd: 'c,
            Self: 'c,
        {
            assert_eq!(command, "TIME");
            if self.refuses_time {
                let error = "NOPERM User x has no permissions to run the 'time' command";
                return Box::pin(async { Err(MantaError::Auth(error.into())) });
            }
            let row = |index, value: u64| vec![Value::Int(index), Value::Text(value.to_string())];
            let rows = vec![row(0, self.now / 1000), row(1, self.now % 1000 * 1000)];
            Box::pin(async {
                Ok(QueryResult {
                    rows,
                    ..Default::default()
                })
            })
        }
        fn apply_edits<'a, 'b, 'd, 'e, 'c>(
            &'a self,
            _: &'b str,
            _: &'d str,
            _: &'e [CellEdit],
        ) -> Answer<'c, u64>
        where
            'a: 'c,
            'b: 'c,
            'd: 'c,
            'e: 'c,
            Self: 'c,
        {
            unimplemented!()
        }
        fn close<'a, 'c>(&'a self) -> Answer<'c, ()>
        where
            'a: 'c,
            Self: 'c,
        {
            unimplemented!()
        }
    }

    /// A folder with the path of a backup in it.
    struct Folder(tempfile::TempDir);

    impl Folder {
        fn new() -> Self {
            Self(tempfile::tempdir().unwrap())
        }

        fn file(&self) -> PathBuf {
            self.0.path().join("db0.mkv.gz")
        }

        fn names(&self) -> Vec<String> {
            let files = std::fs::read_dir(self.0.path()).unwrap();
            files
                .map(|file| file.unwrap().file_name().into_string().unwrap())
                .collect()
        }

        async fn backup(&self, server: &Server) -> std::result::Result<u64, BackupError> {
            let (progress, cancel) = (BackupProgress::new(), AtomicBool::new(false));
            run_kv_backup(server, "db3", &self.file(), &progress, &cancel).await
        }

        /// The lines of the backup.
        fn lines(&self) -> Vec<String> {
            let mut text = String::new();
            GzDecoder::new(BufReader::new(File::open(self.file()).unwrap()))
                .read_to_string(&mut text)
                .unwrap();
            text.lines().map(String::from).collect()
        }

        /// Writes a backup with `lines`.
        fn write(&self, lines: &[String]) {
            std::fs::write(self.file(), gzip(&(lines.join("\n") + "\n"))).unwrap();
        }

        async fn restore(
            &self,
            server: &Server,
            opts: &RestoreOptions,
        ) -> std::result::Result<KvRestoreOutcome, BackupError> {
            let (progress, cancel) = (BackupProgress::new(), AtomicBool::new(false));
            run_kv_restore(server, "db0", &self.file(), opts, &progress, &cancel).await
        }
    }

    fn gzip(text: &str) -> Vec<u8> {
        let mut gzip = GzEncoder::new(Vec::new(), Compression::fast());
        gzip.write_all(text.as_bytes()).unwrap();
        gzip.finish().unwrap()
    }

    fn clean() -> RestoreOptions {
        RestoreOptions {
            clean_before_restore: true,
            ..Default::default()
        }
    }

    /// The message of a restore that did not finish, and whether the user cancelled it.
    fn message(result: std::result::Result<KvRestoreOutcome, BackupError>) -> (String, bool) {
        match result.unwrap_err() {
            BackupError::Incomplete { cancelled, message } => (message, cancelled),
            other => panic!("{other:?} has no counts"),
        }
    }

    #[tokio::test]
    async fn round_trip_keeps_binary_keys_and_expiry() {
        let all_bytes: Vec<u8> = (0..=255).collect();
        let entries = vec![
            KvDumpEntry {
                key: KvBytes(vec![]),
                expire_at_ms: None,
                payload: b"empty".to_vec(),
            },
            KvDumpEntry {
                key: KvBytes(b"bin\xff\x00\nkey".to_vec()),
                expire_at_ms: Some(4_102_444_800_123),
                payload: all_bytes,
            },
            entry("tên người"),
        ];
        let folder = Folder::new();
        let source = Server::with(entries, 2);
        assert_eq!(folder.backup(&source).await.unwrap(), 3);
        let lines = folder.lines();
        assert_eq!(
            lines[0],
            r#"{"manta_kv":1,"engine":"Redis","server_version":"8.2.1","database":"db3"}"#
        );
        assert_eq!(lines[1], r#"{"k":"","x":null,"d":"ZW1wdHk="}"#);
        assert_eq!(lines[4], r#"{"keys":3}"#);
        let (header, keys) = verify_file(&folder.file()).unwrap();
        assert_eq!(
            (&*header.engine, &*header.database, keys),
            ("Redis", "db3", 3)
        );

        let target = Server::default();
        let outcome = folder
            .restore(&target, &RestoreOptions::default())
            .await
            .unwrap();
        assert_eq!(
            (outcome.restored, outcome.skipped, outcome.failed),
            (3, 0, vec![])
        );
        assert_eq!(target.entries(), source.entries());

        // Again: keys that exist are skipped, unless they are to be replaced.
        target.keys.lock().unwrap().insert(vec![], entry(""));
        let outcome = folder
            .restore(&target, &RestoreOptions::default())
            .await
            .unwrap();
        assert_eq!((outcome.restored, outcome.skipped), (0, 3));
        assert_eq!(
            restore_end(&outcome).unwrap(),
            "Restored 0 of 3 keys. Skipped 3 keys: they exist already or have expired."
        );
        let replace = RestoreOptions {
            replace_existing: true,
            ..Default::default()
        };
        assert_eq!(folder.restore(&target, &replace).await.unwrap().restored, 3);
        assert_eq!(target.entries(), source.entries());
    }

    #[tokio::test]
    async fn keys_repeated_by_scan_are_written_once() {
        let mut server = Server::with(["a", "b", "c", "d"].map(entry).into(), 2);
        server.pages = vec![
            vec![key("a"), key("b"), key("a")],
            vec![],
            vec![key("b"), key("c"), key("gone")],
            vec![key("d"), key("a")],
        ];
        // The scan starts again after its third page.
        server.restart_after = Mutex::new(Some(2));
        let folder = Folder::new();
        assert_eq!(folder.backup(&server).await.unwrap(), 4);
        let mut names: Vec<_> = folder.lines()[1..5]
            .iter()
            .map(|line| line[..10].to_string())
            .collect();
        names.sort();
        names.dedup();
        assert_eq!(names.len(), 4);
    }

    /// A process that lacks a key leaves it out. Later, the one that has it answers again.
    #[tokio::test]
    async fn keys_that_another_process_lacked_are_looked_for_again() {
        let folder = Folder::new();
        let server = Server::many(1_000);
        folder.backup(&server).await.unwrap();
        let dumps = server.dumps.lock().unwrap().len();
        for lost in [1, dumps] {
            let mut server = Server::many(1_000);
            server.on_dump = Some(Box::new(move |server, _| {
                (server.dumps.lock().unwrap().len() == lost).then(|| {
                    server.changes.fetch_add(1, Ordering::SeqCst);
                    Ok(Vec::new())
                })
            }));
            assert_eq!(folder.backup(&server).await.unwrap(), 1_000);
        }
    }

    #[tokio::test]
    async fn truncated_file_is_refused_before_any_write() {
        let folder = Folder::new();
        folder.backup(&Server::many(1_000)).await.unwrap();
        let whole = std::fs::read(folder.file()).unwrap();
        // In the values, in the checksum, and without the last byte.
        for length in [30, whole.len() / 2, whole.len() - 8, whole.len() - 1] {
            std::fs::write(folder.file(), &whole[..length]).unwrap();
            assert!(verify_file(&folder.file()).is_err(), "{length}");
            let target = Server::many(5);
            let (text, _) = message(folder.restore(&target, &clean()).await);
            assert!(
                text.contains("cut off") && text.contains("Restored 0 keys."),
                "{text}"
            );
            assert_eq!(target.writes(), [""; 0]);
        }
    }

    #[tokio::test]
    async fn a_damaged_file_is_refused_before_any_write() {
        let folder = Folder::new();
        folder.backup(&Server::many(3)).await.unwrap();
        let good = folder.lines();
        let change = |line: usize, text: &str| {
            let mut lines = good.clone();
            lines[line] = text.into();
            lines
        };
        let without = |line: usize| {
            let mut lines = good.clone();
            lines.remove(line);
            lines
        };
        let mut two_footers = good.clone();
        two_footers.push(good[4].clone());
        for (lines, says) in [
            (without(4), "last line is missing"),
            (without(2), "has 2 keys, but should have 3"),
            (change(4, r#"{"keys":4}"#), "has 3 keys, but should have 4"),
            (change(4, r#"{"keys":-1}"#), "damaged after 3 keys"),
            (two_footers, "follows its last line"),
            (change(2, "SELECT 1;"), "damaged after 1 key"),
            (change(2, ""), "damaged after 1 key"),
            (
                change(2, r#"{"k":"a","x":null,"d":"YQ=="}"#),
                "damaged after 1 key",
            ),
            (
                change(2, r#"{"k":"YQ==","x":null,"d":"*"}"#),
                "damaged after 1 key",
            ),
            (
                change(2, r#"{"k":"YQ==","d":"YQ=="}"#),
                "damaged after 1 key",
            ),
            (
                change(2, r#"{"k":"YQ==","x":-5,"d":"YQ=="}"#),
                "damaged after 1 key",
            ),
            (
                change(2, r#"{"k":"YQ==","x":9223372036854775808,"d":"YQ=="}"#),
                "damaged after 1 key",
            ),
            (
                change(0, r#"{"manta_kv":1,"engine":"Redis"}"#),
                "first line",
            ),
            (without(0), "not a key-value backup"),
        ] {
            folder.write(&lines);
            let error = verify_file(&folder.file()).unwrap_err();
            assert!(error.contains(says), "{error}, not {says}");
            let target = Server::many(5);
            let (text, _) = message(folder.restore(&target, &clean()).await);
            assert!(text.contains(says), "{text}");
            assert_eq!(target.writes(), [""; 0]);
        }

        folder.write(&good);
        assert!(verify_file(&folder.file()).is_ok());
        let whole = std::fs::read(folder.file()).unwrap();
        for extra in [&b"x"[..], &gzip("more")] {
            std::fs::write(folder.file(), [&whole, extra].concat()).unwrap();
            assert!(verify_file(&folder.file()).unwrap_err().contains("follows"));
        }
        // The checksum of the gzip stream.
        let mut broken = whole.clone();
        broken[whole.len() - 6] ^= 1;
        std::fs::write(folder.file(), broken).unwrap();
        assert!(verify_file(&folder.file()).unwrap_err().contains("damaged"));
    }

    #[test]
    fn other_files_are_named_as_such() {
        let folder = Folder::new();
        for bytes in [
            &b"SELECT 1;\n"[..],
            b"PGDMP",
            b"\0\0\0\0",
            &gzip("SELECT 1;\n"),
            &gzip("{}"),
        ] {
            std::fs::write(folder.file(), bytes).unwrap();
            assert_eq!(check_header(&folder.file()).unwrap_err(), NOT_A_BACKUP);
        }
        let missing = check_header(&folder.0.path().join("none")).unwrap_err();
        assert!(missing.contains("os error 2"), "{missing}");
    }

    #[test]
    fn unknown_format_number_is_refused() {
        let folder = Folder::new();
        // A later format can have another first line.
        folder.write(&[
            r#"{"manta_kv":2,"from":"later"}"#.into(),
            r#"{"keys":0}"#.into(),
        ]);
        let error = verify_file(&folder.file()).unwrap_err();
        assert!(
            error.contains("format 2") && error.contains("only format 1"),
            "{error}"
        );
    }

    #[tokio::test]
    async fn cancelled_backup_leaves_no_file() {
        let folder = Folder::new();
        let cancel = std::sync::Arc::new(AtomicBool::new(false));
        let mut server = Server::many(1_000);
        let (stop, dir) = (cancel.clone(), folder.0.path().to_path_buf());
        server.on_dump = Some(Box::new(move |server, _| {
            if server.dumps.lock().unwrap().len() == 3 {
                assert_eq!(
                    std::fs::read_dir(&dir).unwrap().count(),
                    1,
                    "beside the target"
                );
                stop.store(true, Ordering::Relaxed);
            }
            None
        }));
        let progress = BackupProgress::new();
        let result = run_kv_backup(&server, "db0", &folder.file(), &progress, &cancel).await;
        assert_eq!(result, Err(BackupError::Cancelled));
        assert_eq!(server.dumps.lock().unwrap().len(), 3);
        assert_eq!(folder.names(), [""; 0]);
    }

    #[tokio::test]
    async fn a_failed_backup_keeps_the_old_file() {
        let folder = Folder::new();
        std::fs::write(folder.file(), "old").unwrap();
        let mut server = Server::many(100);
        server.on_dump = Some(Box::new(|server, _| {
            (server.dumps.lock().unwrap().len() == 2)
                .then(|| Err(MantaError::Driver("'k1' could not be read: NOPERM".into())))
        }));
        let error = folder.backup(&server).await.unwrap_err();
        assert!(
            error.to_string().contains("'k1' could not be read"),
            "{error}"
        );
        assert_eq!(folder.names(), ["db0.mkv.gz"]);
        assert_eq!(std::fs::read(folder.file()).unwrap(), b"old");

        server.on_dump = Some(Box::new(|_, _| panic!("in the driver")));
        let folder = std::sync::Arc::new(folder);
        let shared = folder.clone();
        let run = tokio::spawn(async move { shared.backup(&server).await });
        assert!(run.await.unwrap_err().is_panic());
        assert_eq!(folder.names(), ["db0.mkv.gz"]);

        let folder = Folder::new();
        let out = folder.0.path().join("none/db0.mkv.gz");
        let (progress, cancel) = (BackupProgress::new(), AtomicBool::new(false));
        let result = run_kv_backup(&Server::many(1), "db0", &out, &progress, &cancel).await;
        // Linux and macOS say 2 for a missing folder, Windows says 3.
        assert!(result.unwrap_err().to_string().contains("os error"));
        assert!(!out.parent().unwrap().exists());
    }

    #[tokio::test]
    async fn an_empty_database_has_a_backup() {
        let folder = Folder::new();
        assert_eq!(folder.backup(&Server::default()).await, Ok(0));
        let outcome = folder.restore(&Server::default(), &clean()).await.unwrap();
        assert_eq!(restore_end(&outcome).unwrap(), "Restored 0 of 0 keys.");
    }

    #[tokio::test]
    async fn large_values_shrink_the_batch() {
        let folder = Folder::new();
        let mut server = Server::many(2_000);
        server.on_dump = Some(Box::new(|server, _| {
            let large = KvDumpEntry {
                payload: vec![0; 40 * MIB],
                ..entry("large")
            };
            (server.dumps.lock().unwrap().len() == 7).then(|| Ok(vec![large]))
        }));
        folder.backup(&server).await.unwrap();
        let dumps = server.dumps.lock().unwrap().clone();
        assert_eq!(dumps[..9], [10, 20, 40, 80, 160, 200, 200, 100, 200]);
    }

    #[test]
    fn batches_stay_between_one_and_two_hundred_keys() {
        for (size, mib, next) in [
            (10, 0, 20),
            (160, 7, 200),
            (200, 0, 200),
            (100, 8, 100),
            (100, 32, 100),
            (100, 33, 50),
            (3, 100, 1),
            (1, 100, 1),
        ] {
            assert_eq!(next_batch(size, mib * MIB), next, "{size} keys, {mib} MiB");
        }
    }

    #[test]
    fn a_restore_sends_what_it_has_after_32_mib() {
        let folder = Folder::new();
        let batches = |count: usize, size: usize| {
            let payload = BASE64.encode(vec![0; size]);
            let mut lines = vec![
                r#"{"manta_kv":1,"engine":"Redis","server_version":"8","database":"db0"}"#.into(),
            ];
            lines.extend((0..count).map(|n| {
                let key = BASE64.encode(n.to_string());
                format!(r#"{{"k":"{key}","x":null,"d":"{payload}"}}"#)
            }));
            lines.push(format!(r#"{{"keys":{count}}}"#));
            folder.write(&lines);
            let mut file = OpenFile::open(&folder.file()).unwrap();
            let next = || Some(file.batch().unwrap().len()).filter(|keys| *keys > 0);
            std::iter::from_fn(next).collect::<Vec<_>>()
        };
        assert_eq!(batches(5, 12 * MIB), [3, 2]);
        assert_eq!(batches(450, 1), [200, 200, 50]);
    }

    #[tokio::test]
    async fn version_error_stops_and_reports_counts() {
        let folder = Folder::new();
        folder.backup(&Server::many(600)).await.unwrap();
        let mut target = Server::many(0);
        target.on_restore = Some(Box::new(|server, entries| {
            (server.writes().len() == 2).then(|| {
                let failed = entries
                    .into_iter()
                    .map(|e| (e.key, WRONG_VERSION.into()))
                    .collect();
                Ok(KvRestoreOutcome {
                    restored: 0,
                    skipped: 0,
                    failed,
                })
            })
        }));
        let (text, cancelled) = message(folder.restore(&target, &RestoreOptions::default()).await);
        assert_eq!(target.writes(), ["RESTORE 200", "RESTORE 200"]);
        assert!(!cancelled);
        for part in [
            WRONG_VERSION,
            "comes from Redis 8.2.1",
            "Restored 200 of 600 keys.",
            "200 keys failed: 'k00200' (",
            " and 197 more.",
        ] {
            assert!(text.contains(part), "{text}");
        }
        assert!(!text.contains("k00203"), "{text}");
    }

    #[tokio::test]
    async fn one_refused_key_does_not_stop_the_others() {
        let folder = Folder::new();
        folder.backup(&Server::many(300)).await.unwrap();
        let mut target = Server::many(0);
        target.on_restore = Some(Box::new(|server, entries| {
            (server.writes().len() == 1).then(|| {
                let failed = vec![(entries[0].key.clone(), "ERR Bad data format.".into())];
                Ok(KvRestoreOutcome {
                    restored: 198,
                    skipped: 1,
                    failed,
                })
            })
        }));
        let outcome = folder
            .restore(&target, &RestoreOptions::default())
            .await
            .unwrap();
        assert_eq!(
            (outcome.restored, outcome.skipped, outcome.failed.len()),
            (298, 1, 1)
        );
        let error = restore_end(&outcome).unwrap_err().to_string();
        assert!(
            error.contains("Restored 298 of 300 keys. Skipped 1 key"),
            "{error}"
        );
        assert!(
            error.ends_with("1 key failed: 'k00000' (ERR Bad data format)."),
            "{error}"
        );
    }

    #[test]
    fn only_refusals_of_everything_stop_a_restore() {
        for (why, all) in [
            (WRONG_VERSION, true),
            (
                "OOM command not allowed when used memory > 'maxmemory'.",
                true,
            ),
            (
                "READONLY You can't write against a read only replica.",
                true,
            ),
            ("BUSY Redis is busy running a script.", true),
            ("BUSYKEY Target key name already exists.", false),
            (
                "NOPERM User x has no permissions to run the 'restore' command",
                true,
            ),
            ("NOPERM No permissions to access a key", false),
            (
                "NOPERM this user has no permissions to access one of the keys used",
                false,
            ),
            ("ERR Bad data format", false),
        ] {
            assert_eq!(refuses_all(why), all, "{why}");
        }
    }

    #[tokio::test]
    async fn a_lost_answer_is_unknown_and_not_sent_again() {
        let folder = Folder::new();
        folder.backup(&Server::many(600)).await.unwrap();
        for (error, unknown) in [
            (format!("Lost. The change {MAYBE_SAVED}"), true),
            ("Redis connect failed".to_string(), false),
        ] {
            let mut target = Server::many(0);
            target.on_restore = Some(Box::new(move |server, _| {
                (server.writes().len() == 2).then(|| Err(MantaError::Connection(error.clone())))
            }));
            let (text, _) = message(folder.restore(&target, &RestoreOptions::default()).await);
            assert_eq!(target.writes().len(), 2);
            assert!(text.contains("Restored 200 of 600 keys."), "{text}");
            assert_eq!(
                text.contains("The result of the last 200 keys is unknown."),
                unknown,
                "{text}"
            );
        }
    }

    /// In a cluster, the other nodes answer.
    #[tokio::test]
    async fn a_silent_node_ends_the_restore_with_its_keys_only() {
        let folder = Folder::new();
        folder.backup(&Server::many(600)).await.unwrap();
        let lost = format!("Lost. The change {MAYBE_SAVED}");
        let away = "nothing was written, because h2:7000: refused".to_string();
        for (why, says) in [
            (
                lost,
                "Lost. The change may have been saved.\nRestored 398 of 600 keys.\n\
                 The result of 2 of the last 200 keys is unknown.",
            ),
            (
                away,
                "nothing was written, because h2:7000: refused.\nRestored 398 of 600 keys.\n\
                 2 keys failed: ",
            ),
        ] {
            let mut target = Server::many(0);
            target.on_restore = Some(Box::new(move |server, entries| {
                let failed = entries[..2].iter().map(|e| (e.key.clone(), why.clone())).collect();
                (server.writes().len() == 2)
                    .then_some(Ok(KvRestoreOutcome { restored: 198, skipped: 0, failed }))
            }));
            let (text, _) = message(folder.restore(&target, &RestoreOptions::default()).await);
            assert!(text.starts_with(says), "{text}");
            assert_eq!(target.writes().len(), 2);
        }
    }

    #[tokio::test]
    async fn a_cancelled_restore_says_how_many_keys_it_restored() {
        let folder = Folder::new();
        folder.backup(&Server::many(600)).await.unwrap();
        let cancel = std::sync::Arc::new(AtomicBool::new(false));
        let mut target = Server::many(0);
        let stop = cancel.clone();
        target.on_restore = Some(Box::new(move |_, _| {
            stop.store(true, Ordering::Relaxed);
            None
        }));
        let progress = BackupProgress::new();
        for (restored, writes) in [("Restored 200 of 600 keys.", 1), ("Restored 0 keys.", 1)] {
            // The second time it is cancelled from the start.
            let opts = RestoreOptions::default();
            let result =
                run_kv_restore(&target, "db0", &folder.file(), &opts, &progress, &cancel).await;
            let (text, cancelled) = message(result);
            assert!(cancelled && text.contains(restored), "{text}");
            assert_eq!(target.writes().len(), writes);
        }
        assert_eq!(progress.keys_text().unwrap(), "200 of 600 keys");
    }

    #[tokio::test]
    async fn clean_asks_the_server_before_it_deletes() {
        let folder = Folder::new();
        let kinds = [
            KvDumpEntry {
                payload: b"\0a long string".to_vec(),
                ..entry("a:1")
            },
            KvDumpEntry {
                payload: b"\0short\xff".to_vec(),
                ..entry("a:2")
            },
            KvDumpEntry {
                payload: b"\x07\x81JSON----x".to_vec(),
                ..entry("j:1")
            },
            KvDumpEntry {
                payload: b"\x07\x81BLOOM---x".to_vec(),
                ..entry("b:1")
            },
            KvDumpEntry {
                payload: vec![9; 100],
                ..entry("large")
            },
        ];
        folder
            .backup(&Server::with(kinds.into(), 10))
            .await
            .unwrap();

        let target = Server::many(3);
        let outcome = folder.restore(&target, &clean()).await.unwrap();
        assert_eq!((outcome.restored, target.entries().len()), (5, 5));
        let writes = target.writes();
        assert_eq!(writes.len(), 6, "{writes:?}");
        let mut asked = writes[..4].to_vec();
        asked.sort();
        assert!(asked.pop().unwrap().starts_with("RESTORE large:"));
        for (command, (name, payload)) in asked.iter().zip([
            ("a:2", r#""\x00short\xff""#),
            ("b:1", r#""\x07\x81BLOOM---x""#),
            ("j:1", r#""\x07\x81JSON----x""#),
        ]) {
            // Never the name of a key, a time that is over, and never REPLACE.
            assert!(
                command.starts_with(&format!("RESTORE {name}:manta-check-")),
                "{command}"
            );
            assert!(
                command.ends_with(&format!(" 1 {payload} ABSTTL")),
                "{command}"
            );
        }
        assert_eq!(writes[4..], ["FLUSHDB ASYNC", "RESTORE 5"]);

        // A refusal of any kind of value deletes nothing.
        for part in ["a:2", "j:1"] {
            let mut target = Server::many(3);
            target.on_command = Some(Box::new(move |_, command| {
                command
                    .contains(part)
                    .then(|| Err(MantaError::Driver(WRONG_VERSION.into())))
            }));
            let (text, _) = message(folder.restore(&target, &clean()).await);
            assert!(text.contains("No key was deleted."), "{text}");
            assert!(text.contains("Restored 0 of 5 keys."), "{text}");
            assert_eq!(target.entries().len(), 3);
            assert!(
                !target
                    .writes()
                    .iter()
                    .any(|w| w == "FLUSHDB ASYNC" || w == "RESTORE 5")
            );
        }
    }

    #[tokio::test]
    async fn clean_asks_about_large_values_too() {
        let folder = Folder::new();
        let large = |name: &str, size| KvDumpEntry {
            payload: vec![4; size],
            ..entry(name)
        };
        let source = Server::with(vec![large("a", 2 * MIB), large("b", MIB + 1)], 10);
        folder.backup(&source).await.unwrap();

        let mut target = Server::many(3);
        target.on_command = Some(Box::new(|_, command| {
            command
                .starts_with("RESTORE")
                .then(|| Err(MantaError::Driver(WRONG_VERSION.into())))
        }));
        let (text, _) = message(folder.restore(&target, &clean()).await);
        assert!(text.contains("No key was deleted."), "{text}");
        let writes = target.writes();
        assert_eq!(writes.len(), 1);
        assert!(writes[0].starts_with("RESTORE b:"), "the smallest one");
        assert_eq!(target.entries().len(), 3);
    }

    #[tokio::test]
    async fn clean_asks_every_node_of_a_cluster() {
        let folder = Folder::new();
        folder.backup(&Server::many(3)).await.unwrap();
        let target = |nodes, refusal: &'static str| {
            let mut target = Server::many(5);
            target.nodes = nodes;
            // The second node refuses.
            target.on_command = Some(Box::new(move |_, command| {
                let name = command.strip_prefix("RESTORE ")?.split(' ').next()?;
                name.trim_matches('"').ends_with('1').then(|| {
                    Err(MantaError::Driver(refusal.into()))
                })
            }));
            target
        };
        let no_rights = "NOPERM User x has no permissions to run the 'restore' command";
        for refusal in [WRONG_VERSION, no_rights] {
            let target = target(vec!["h1:7001", "h2:7002", "h3:7003"], refusal);
            let (text, _) = message(folder.restore(&target, &clean()).await);
            assert!(text.contains(refusal) && text.contains("(h2:7002)"), "{text}");
            assert!(text.contains("No key was deleted."), "{text}");
            assert!(!text.contains("this server is"), "the version of any node: {text}");
            assert_eq!(target.entries().len(), 5);
            assert!(target.writes().iter().all(|c| c.starts_with("RESTORE ")));
        }
        let target = target(vec!["h1:7001", "h2"], "");
        let (text, _) = message(folder.restore(&target, &clean()).await);
        assert!(text.contains("h2 cannot be asked"), "{text}");
        assert!(text.contains("No key was deleted."), "{text}");
        assert_eq!(target.entries().len(), 5);

        // All accept.
        let mut target = Server::many(5);
        target.nodes = vec!["h1:7001", "h2:7002"];
        folder.restore(&target, &clean()).await.unwrap();
        let writes = target.writes();
        assert!(writes[0].starts_with("RESTORE ") && writes[1].starts_with("RESTORE "));
        assert_eq!(writes[2], "FLUSHDB ASYNC");
    }

    #[tokio::test]
    async fn clean_refuses_a_file_whose_keys_have_all_expired() {
        let until = |name: &str, at| KvDumpEntry {
            expire_at_ms: at,
            ..entry(name)
        };
        let folder = Folder::new();
        for (last, refused) in [(Some(2_000), true), (Some(2_001), false), (None, false)] {
            let source = Server::with(vec![until("a", Some(1_000)), until("b", last)], 10);
            folder.backup(&source).await.unwrap();
            let mut target = Server::many(3);
            target.now = 2_000;
            let result = folder.restore(&target, &clean()).await;
            assert_eq!(result.is_err(), refused, "{last:?}");
            if refused {
                let (text, _) = message(result);
                assert!(text.contains("have expired"), "{text}");
                assert!(text.contains("No key was deleted."), "{text}");
                assert_eq!(target.writes(), [""; 0]);
            }
        }
    }

    #[tokio::test]
    async fn clean_needs_the_time_of_the_server_as_the_restore_does() {
        let folder = Folder::new();
        // No key of the file has an expiry.
        folder.backup(&Server::many(5)).await.unwrap();
        let mut target = Server::many(3);
        target.refuses_time = true;
        let (text, _) = message(folder.restore(&target, &clean()).await);
        assert!(text.contains("NOPERM"), "{text}");
        assert!(text.contains("No key was deleted."), "{text}");
        assert_eq!(target.writes(), [""; 0]);
    }

    #[tokio::test]
    async fn a_file_says_what_is_hard_to_restore() {
        let folder = Folder::new();
        let value = |name: &str, size, at| KvDumpEntry {
            key: key(name),
            expire_at_ms: at,
            payload: vec![0; size],
        };
        let info = async || {
            let (progress, cancel) = (BackupProgress::new(), AtomicBool::new(false));
            let checked = check_file(&folder.file(), 2_000, &progress, &cancel).await;
            checked.unwrap().info
        };
        let back_up = async |values: Vec<KvDumpEntry>| {
            let (progress, cancel) = (BackupProgress::new(), AtomicBool::new(false));
            let server = Server::with(values, 10);
            let done = back_up(&server, "db0", &folder.file(), &progress, &cancel).await;
            done.unwrap().1.notice()
        };

        let values = vec![
            value("limit", MAX_ARGUMENT, Some(2_000)),
            value("a", 1, Some(1)),
            value("b", 1, Some(2_001)),
        ];
        assert_eq!(back_up(values).await, None);
        assert_eq!(
            (info().await.expired, info().await.too_large.notice()),
            (2, None)
        );

        let large = |name| value(name, MAX_ARGUMENT + 1, None);
        let mut values: Vec<_> = ["a", "b", "c", "d", "e"].map(large).into();
        values.push(value("small", 1, None));
        let notice = back_up(values).await.unwrap();
        assert_eq!(
            notice,
            "5 keys with a value of more than 512 MiB: 'a', 'b', 'c' and 2 more. To restore them, \
             the server needs a higher proto-max-bulk-len."
        );
        assert_eq!(
            (info().await.expired, info().await.too_large.notice()),
            (0, Some(notice))
        );
    }

    #[tokio::test]
    async fn a_lost_connection_during_the_question_is_not_a_refusal() {
        let folder = Folder::new();
        folder.backup(&Server::many(5)).await.unwrap();
        let mut target = Server::many(3);
        target.on_command = Some(Box::new(|_, _| {
            let error = format!("Lost. The result is unknown: the change {MAYBE_SAVED}");
            Some(Err(MantaError::Connection(error)))
        }));
        let (text, _) = message(folder.restore(&target, &clean()).await);
        assert!(text.contains("could not be asked"), "{text}");
        assert!(text.contains("No key was deleted."), "{text}");
        assert!(
            !text.contains("refused") && !text.contains(MAYBE_SAVED),
            "{text}"
        );
        assert_eq!(target.writes().len(), 1);
    }

    #[tokio::test]
    async fn an_end_after_the_delete_says_that_the_keys_are_gone() {
        let folder = Folder::new();
        folder.backup(&Server::many(5)).await.unwrap();
        let mut target = Server::many(3);
        target.on_restore = Some(Box::new(|_, _| {
            Some(Err(MantaError::Connection("Lost".into())))
        }));
        let (text, _) = message(folder.restore(&target, &clean()).await);
        assert!(text.contains("before were deleted"), "{text}");

        for (error, says) in [(MAYBE_SAVED, true), ("NOPERM", false)] {
            let mut target = Server::many(3);
            target.on_command = Some(Box::new(move |_, command| {
                (command == "FLUSHDB ASYNC").then(|| Err(MantaError::Driver(error.into())))
            }));
            let (text, _) = message(folder.restore(&target, &clean()).await);
            assert_eq!(text.contains("may have been deleted"), says, "{text}");
            assert_eq!(
                target.writes().last().unwrap(),
                "FLUSHDB ASYNC",
                "nothing after it"
            );
        }
    }

    #[tokio::test]
    async fn a_backup_does_not_mix_two_servers() {
        let folder = Folder::new();
        for (primaries, fails) in [
            (vec!["old", "new"], true),
            (vec!["old", "old"], false),
            // Reads work without Sentinel.
            (vec!["old", ""], false),
            (vec!["", "new"], false),
        ] {
            let server = Server {
                primaries: Mutex::new(primaries.clone()),
                ..Server::many(5)
            };
            let result = folder.backup(&server).await;
            assert_eq!(result.is_err(), fails, "{primaries:?}");
            if fails {
                assert!(result.unwrap_err().to_string().contains("may be missing"));
                assert_eq!(folder.names(), [""; 0]);
            }
        }
    }

    #[tokio::test]
    async fn a_new_primary_ends_the_restore() {
        let folder = Folder::new();
        folder.backup(&Server::many(600)).await.unwrap();
        let restore = async |primaries: &[&'static str], opts: &RestoreOptions| {
            let target = Server {
                primaries: Mutex::new(primaries.to_vec()),
                ..Server::many(0)
            };
            let result = folder.restore(&target, opts).await;
            (result, target.writes().len())
        };
        let keep = RestoreOptions::default();
        assert_eq!(restore(&["old"], &keep).await.0.unwrap().restored, 600);

        // It changes during the first, the second and the last of three batches.
        for batches in 1..=3 {
            let mut primaries = vec!["old"; batches];
            primaries.push("new");
            let (result, writes) = restore(&primaries, &keep).await;
            let (text, cancelled) = message(result);
            assert!(!cancelled && text.contains("may be lost"), "{text}");
            let restored = format!("Restored {} of 600 keys.", batches * 200);
            assert!(text.contains(&restored), "{text}");
            assert!(!text.contains("deleted"), "{text}");
            assert_eq!(writes, batches);
        }

        // During the delete, and during the first batch after it. One question comes before both.
        for (primaries, restored, batches) in
            [(["old", "new", "new"], 0, 0), (["old", "old", "new"], 200, 1)]
        {
            let (result, writes) = restore(&primaries, &clean()).await;
            let (text, _) = message(result);
            assert!(text.contains("may be lost"), "{text}");
            assert!(
                text.contains(&format!("Restored {restored} of 600 keys.")),
                "{text}"
            );
            assert!(text.contains("may still be there"), "{text}");
            assert_eq!(writes, 2 + batches, "{text}");
        }

        // Nobody can say whether the last batch is safe.
        let (text, _) = message(restore(&["old", ""], &keep).await.0);
        assert!(text.contains("may be lost") && text.contains("No Sentinel answers"));
        assert!(text.contains("Restored 200 of 600 keys."), "{text}");
        // Nothing is deleted if this is not known at the start.
        let (result, writes) = restore(&[""], &clean()).await;
        let (text, _) = message(result);
        assert!(text.contains("No key was deleted."), "{text}");
        assert_eq!(writes, 1);
    }

    #[tokio::test]
    async fn a_connection_that_may_not_be_used_ends_the_restore() {
        let folder = Folder::new();
        folder.backup(&Server::many(600)).await.unwrap();
        // One check before the question to the server, the delete and each batch.
        for (allowed, writes, restored) in [
            (0, 0, "0 of"),
            (1, 1, "0 of"),
            (2, 2, "0 of"),
            (3, 3, "200 of"),
        ] {
            let target = Server::many(3);
            let checks = AtomicU64::new(0);
            let check = || match checks.fetch_add(1, Ordering::Relaxed) < allowed {
                true => Ok(()),
                false => Err("The connection is now read-only.".to_string()),
            };
            let (progress, cancel) = (BackupProgress::new(), AtomicBool::new(false));
            let path = folder.file();
            let result =
                restore_while(&target, "db0", &path, &clean(), &progress, &cancel, check).await;
            let (text, _) = message(result);
            assert!(
                text.contains("now read-only") && text.contains(restored),
                "{text}"
            );
            assert_eq!(target.writes().len(), writes, "{text}");
        }
    }

    #[test]
    fn a_file_of_another_or_newer_server_has_a_notice() {
        let header = |engine: &str, server_version: &str| BackupHeader {
            format: FORMAT,
            engine: engine.into(),
            server_version: server_version.into(),
            database: "db0".into(),
        };
        for (engine, version, says) in [
            ("Redis", "8.2.1", None),
            ("Redis", "8.2.9", None),
            ("Redis", "7.4.0", None),
            ("Redis", "8.10.0", Some("newer server: Redis 8.10.0")),
            ("Redis", "", None),
            ("Valkey", "8.0.1", Some("another engine: Valkey 8.0.1")),
        ] {
            let notice = file_notice(&header(engine, version), "Redis", "8.2.1");
            match says {
                Some(says) => assert!(notice.unwrap().contains(says)),
                None => assert_eq!(notice, None, "{version}"),
            }
        }
        assert_eq!(file_notice(&header("Redis", "8.2.1"), "Redis", ""), None);
    }
}
