//! Runs an export: streams a read into a temp file next to `path`, then renames it over
//! `path`.

use std::ffi::OsString;
use std::fmt::Display;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use manta_core::driver::{ColumnInfo, DriverAdapter, ReadBatch, ReadSource, Value};
use tokio::sync::mpsc;

use super::options::EXPORT_BATCH;
use super::writer::RowWriter;

#[derive(Clone, Default)]
pub struct ExportProgress {
    pub rows: Arc<AtomicU64>,
    pub cancel: Arc<AtomicBool>,
}

#[derive(Debug)]
pub struct ExportSummary {
    pub rows: u64,
    pub bytes: u64,
    pub elapsed: Duration,
    pub path: PathBuf,
}

#[derive(Debug)]
pub enum ExportError {
    Cancelled,
    Failed { rows: u64, reason: String },
}

fn failed(rows: u64, reason: impl Display) -> ExportError {
    ExportError::Failed {
        rows,
        reason: reason.to_string(),
    }
}

/// Writes all of `source` to `path` with `writer`. Creates its own temp file next to `path`
/// first (fails before any query if the folder is not writable), streams batches of
/// EXPORT_BATCH through a bounded channel (capacity 4) into a blocking writer thread, checks
/// `progress.cancel` per batch and before the rename, then fsyncs and renames over `path`.
/// On any failure or cancel the temp file is removed and `path` is untouched.
pub async fn run_export(
    driver: Arc<dyn DriverAdapter>,
    database: String,
    source: ReadSource,
    writer: RowWriter,
    path: PathBuf,
    progress: ExportProgress,
) -> Result<ExportSummary, ExportError> {
    let start = Instant::now();
    let part = PartFile::create(&path).map_err(|e| failed(0, e))?;
    let cancel = progress.cancel.clone();
    let (tx, rx) = mpsc::channel(4);
    // If this future is dropped, the read stops, `tx` closes, and the writer ends and drops
    // the `PartFile` on its own thread.
    let write = tokio::task::spawn_blocking(move || {
        let mut rows = 0;
        let written = drain(rx, writer, part, &progress, &mut rows);
        (rows, written)
    });
    let read = driver.stream_read(&database, source, EXPORT_BATCH, tx);
    let (read, write) = tokio::join!(read, write);
    let (rows, written) = write.map_err(|e| failed(0, e))?;
    let part = match written {
        Ok(part) => part,
        Err(Stop::Cancelled) => return Err(ExportError::Cancelled),
        Err(Stop::Io(e)) => return Err(failed(rows, e)),
    };
    read.map_err(|e| failed(rows, e))?;
    if cancel.load(Ordering::SeqCst) {
        return Err(ExportError::Cancelled);
    }
    // An aborted job cannot stop this thread, so `commit` checks `cancel` before the rename.
    let bytes = tokio::task::spawn_blocking(move || part.commit(&cancel))
        .await
        .map_err(|e| failed(rows, e))?
        .map_err(|stop| stop.into_error(rows))?;
    Ok(ExportSummary {
        rows,
        bytes,
        elapsed: start.elapsed(),
        path,
    })
}

/// Same as run_export for rows already in memory ("This page only" / "rows shown"). A set
/// `cancel` stops it before the rename.
pub fn write_loaded(
    columns: &[ColumnInfo],
    rows: &[Vec<Value>],
    mut writer: RowWriter,
    path: &Path,
    cancel: &AtomicBool,
) -> Result<ExportSummary, ExportError> {
    let start = Instant::now();
    let mut part = PartFile::create(path).map_err(|e| failed(0, e))?;
    writer
        .begin(&mut part, columns)
        .and_then(|_| writer.rows(&mut part, rows))
        .and_then(|_| writer.finish(&mut part))
        .map_err(|e| failed(0, e))?;
    let bytes = part.commit(cancel).map_err(|stop| stop.into_error(0))?;
    Ok(ExportSummary {
        rows: rows.len() as u64,
        bytes,
        elapsed: start.elapsed(),
        path: path.to_path_buf(),
    })
}

/// Why the writer stopped early.
enum Stop {
    Cancelled,
    Io(io::Error),
}

impl Stop {
    fn into_error(self, rows: u64) -> ExportError {
        match self {
            Self::Cancelled => ExportError::Cancelled,
            Self::Io(e) => failed(rows, e),
        }
    }
}

impl From<io::Error> for Stop {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

/// Writes every batch from `rx` into `part`. Returning drops `rx`, which stops the reader
/// (SQLite parks in `blocking_send` until then), and on an error also removes the temp file.
fn drain(
    mut rx: mpsc::Receiver<ReadBatch>,
    mut writer: RowWriter,
    mut part: PartFile,
    progress: &ExportProgress,
    rows: &mut u64,
) -> Result<PartFile, Stop> {
    while let Some(batch) = rx.blocking_recv() {
        if progress.cancel.load(Ordering::SeqCst) {
            return Err(Stop::Cancelled);
        }
        match batch {
            ReadBatch::Columns(columns) => writer.begin(&mut part, &columns)?,
            ReadBatch::Rows(batch) => {
                writer.rows(&mut part, &batch)?;
                *rows += batch.len() as u64;
                progress
                    .rows
                    .fetch_add(batch.len() as u64, Ordering::SeqCst);
            }
        }
    }
    writer.finish(&mut part)?;
    Ok(part)
}

/// Numbers this process's temp files.
static NEXT_PART: AtomicU64 = AtomicU64::new(0);

/// A buffered temp file of its own, `.<file name>.<pid>-<n>.part` next to the target,
/// removed on drop unless committed.
struct PartFile {
    out: BufWriter<File>,
    part: PathBuf,
    target: PathBuf,
    committed: bool,
}

impl PartFile {
    /// Creates a new temp file, never opening one that exists: two exports to one target
    /// (or a file that happens to have the name) never share it.
    fn create(target: &Path) -> io::Result<Self> {
        let name = target
            .file_name()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "no file name"))?;
        loop {
            let n = NEXT_PART.fetch_add(1, Ordering::Relaxed);
            let mut temp = OsString::from(".");
            temp.push(name);
            temp.push(format!(".{}-{n}.part", std::process::id()));
            let part = target.with_file_name(temp);
            match OpenOptions::new().write(true).create_new(true).open(&part) {
                Ok(file) => {
                    return Ok(Self {
                        out: BufWriter::new(file),
                        part,
                        target: target.to_path_buf(),
                        committed: false,
                    });
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
        }
    }

    /// Flushes, fsyncs and, unless `cancel` is set, renames over the target. Returns the
    /// byte count.
    fn commit(mut self, cancel: &AtomicBool) -> Result<u64, Stop> {
        self.out.flush()?;
        let file = self.out.get_ref();
        file.sync_all()?;
        let bytes = file.metadata()?.len();
        if cancel.load(Ordering::SeqCst) {
            return Err(Stop::Cancelled);
        }
        fs::rename(&self.part, &self.target)?;
        self.committed = true;
        Ok(bytes)
    }
}

impl Write for PartFile {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.out.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.out.flush()
    }
}

impl Drop for PartFile {
    fn drop(&mut self) {
        if !self.committed {
            let _ = fs::remove_file(&self.part);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::future::Future;
    use std::pin::Pin;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use manta_core::Result as MResult;
    use manta_core::connection::{ConnectionConfig, EngineKind, EnvTag, ResolvedSecrets};
    use manta_core::driver::{
        CellEdit, DriverCapabilities, PageRequest, QueryResult, ReadBatch, SchemaSummary,
    };
    use manta_drivers::sqlite::SqliteDriver;
    use tempfile::TempDir;
    use tokio::sync::mpsc::Sender;
    use tokio::time::timeout;

    use super::*;
    use crate::export::csv::CsvWriter;
    use crate::export::json::JsonWriter;
    use crate::export::options::{CsvOptions, JsonOptions};

    /// Far more rows than any test waits for; SQLite generates them lazily.
    const ENDLESS: &str = "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n \
                           WHERE i < 100000000) SELECT i, 'row' || i FROM n";

    async fn sqlite(dir: &TempDir, rows: u32) -> Arc<dyn DriverAdapter> {
        let mut cfg = ConnectionConfig::new("t", EngineKind::Sqlite, EnvTag::Local);
        cfg.file_path = Some(dir.path().join("db.sqlite"));
        let d = SqliteDriver::connect(&cfg, &ResolvedSecrets::default())
            .await
            .unwrap();
        d.execute_write(
            "main",
            &format!(
                "CREATE TABLE t (id INTEGER PRIMARY KEY, name TEXT);
                 WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < {rows})
                 INSERT INTO t SELECT i, 'row' || i FROM n WHERE {rows} > 0"
            ),
        )
        .await
        .unwrap();
        Arc::new(d)
    }

    fn csv() -> RowWriter {
        RowWriter::Csv(CsvWriter::new(CsvOptions::default()))
    }

    /// The `.part` files in `dir`.
    fn temp_files(dir: &Path) -> Vec<PathBuf> {
        let mut out: Vec<PathBuf> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p.to_string_lossy().ends_with(".part"))
            .collect();
        out.sort();
        out
    }

    fn table() -> ReadSource {
        ReadSource::Object {
            object: "t".into(),
            filter: None,
            sort: Vec::new(),
        }
    }

    /// Sets `cancel` once the first batch has been written.
    fn cancel_after_first_batch(progress: &ExportProgress) {
        let p = progress.clone();
        tokio::spawn(async move {
            while p.rows.load(Ordering::SeqCst) == 0 {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
            p.cancel.store(true, Ordering::SeqCst);
        });
    }

    /// The shared SQLite connection still answers, so no reader is parked on it.
    async fn assert_driver_free(driver: &Arc<dyn DriverAdapter>) {
        assert_driver_free_within(driver, Duration::from_secs(10)).await
    }

    async fn assert_driver_free_within(driver: &Arc<dyn DriverAdapter>, within: Duration) {
        let r = timeout(within, driver.execute_read("main", "SELECT 1", None))
            .await
            .expect("connection still busy")
            .unwrap();
        assert_eq!(r.rows[0][0], Value::Int(1));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn exports_50k_rows_fully() {
        let dir = TempDir::new().unwrap();
        let driver = sqlite(&dir, 50_000).await;
        let path = dir.path().join("out.csv");
        let progress = ExportProgress::default();
        let summary = run_export(
            driver,
            "main".into(),
            table(),
            csv(),
            path.clone(),
            progress.clone(),
        )
        .await
        .unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(text.lines().count(), 50_001);
        assert_eq!(summary.rows, 50_000);
        assert_eq!(summary.bytes, text.len() as u64);
        assert_eq!(summary.path, path);
        assert_eq!(progress.rows.load(Ordering::SeqCst), 50_000);
        assert!(temp_files(dir.path()).is_empty());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn cancel_removes_part_and_keeps_existing_file() {
        let dir = TempDir::new().unwrap();
        let driver = sqlite(&dir, 0).await;
        let path = dir.path().join("out.csv");
        std::fs::write(&path, "old").unwrap();
        let progress = ExportProgress::default();
        cancel_after_first_batch(&progress);
        let res = timeout(
            Duration::from_secs(10),
            run_export(
                driver.clone(),
                "main".into(),
                ReadSource::Query(ENDLESS.into()),
                csv(),
                path.clone(),
                progress,
            ),
        )
        .await
        .expect("cancel did not return promptly");
        assert!(matches!(res, Err(ExportError::Cancelled)), "{res:?}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "old");
        assert!(temp_files(dir.path()).is_empty());
        assert_driver_free(&driver).await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn dropped_export_removes_part() {
        let dir = TempDir::new().unwrap();
        let driver = sqlite(&dir, 0).await;
        let path = dir.path().join("out.csv");
        let progress = ExportProgress::default();
        let task = tokio::spawn(run_export(
            driver.clone(),
            "main".into(),
            ReadSource::Query(ENDLESS.into()),
            csv(),
            path.clone(),
            progress.clone(),
        ));
        timeout(Duration::from_secs(10), async {
            while progress.rows.load(Ordering::SeqCst) == 0 {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .expect("no rows were written");
        assert_eq!(temp_files(dir.path()).len(), 1);
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        timeout(Duration::from_secs(10), async {
            while !temp_files(dir.path()).is_empty() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect(".part outlived the aborted export");
        assert!(!path.exists());
        assert_driver_free(&driver).await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn failure_removes_part() {
        let dir = TempDir::new().unwrap();
        let driver = sqlite(&dir, 0).await;
        let path = dir.path().join("out.csv");
        let res = run_export(
            driver,
            "main".into(),
            ReadSource::Query("SELECT * FROM missing".into()),
            csv(),
            path.clone(),
            ExportProgress::default(),
        )
        .await;
        assert!(
            matches!(res, Err(ExportError::Failed { rows: 0, .. })),
            "{res:?}"
        );
        assert!(temp_files(dir.path()).is_empty());
        assert!(!path.exists());
    }

    /// Delegates to SQLite and counts `stream_read` calls. The other methods are unused.
    struct Counting {
        inner: Arc<dyn DriverAdapter>,
        reads: Arc<AtomicUsize>,
    }

    type Fut<'a, T> = Pin<Box<dyn Future<Output = MResult<T>> + Send + 'a>>;

    impl DriverAdapter for Counting {
        fn engine(&self) -> EngineKind {
            self.inner.engine()
        }
        fn capabilities(&self) -> DriverCapabilities {
            self.inner.capabilities()
        }
        fn list_databases<'a, 't>(&'a self) -> Fut<'t, Vec<String>>
        where
            'a: 't,
        {
            unimplemented!()
        }
        fn get_schema<'a, 'b, 'c, 't>(
            &'a self,
            _: &'b str,
            _: Option<&'c str>,
        ) -> Fut<'t, SchemaSummary>
        where
            'a: 't,
            'b: 't,
            'c: 't,
        {
            unimplemented!()
        }
        fn fetch_page<'a, 'b, 't>(&'a self, _: &'b str, _: PageRequest) -> Fut<'t, QueryResult>
        where
            'a: 't,
            'b: 't,
        {
            unimplemented!()
        }
        fn execute_read<'a, 'b, 'c, 't>(
            &'a self,
            _: &'b str,
            _: &'c str,
            _: Option<usize>,
        ) -> Fut<'t, QueryResult>
        where
            'a: 't,
            'b: 't,
            'c: 't,
        {
            unimplemented!()
        }
        fn stream_read<'a, 'b, 't>(
            &'a self,
            database: &'b str,
            source: ReadSource,
            batch: usize,
            tx: Sender<ReadBatch>,
        ) -> Fut<'t, u64>
        where
            'a: 't,
            'b: 't,
        {
            self.reads.fetch_add(1, Ordering::SeqCst);
            self.inner.stream_read(database, source, batch, tx)
        }
        fn execute_write<'a, 'b, 'c, 't>(&'a self, _: &'b str, _: &'c str) -> Fut<'t, QueryResult>
        where
            'a: 't,
            'b: 't,
            'c: 't,
        {
            unimplemented!()
        }
        fn apply_edits<'a, 'b, 'c, 'd, 't>(
            &'a self,
            _: &'b str,
            _: &'c str,
            _: &'d [CellEdit],
        ) -> Fut<'t, u64>
        where
            'a: 't,
            'b: 't,
            'c: 't,
            'd: 't,
        {
            unimplemented!()
        }
        fn close<'a, 't>(&'a self) -> Fut<'t, ()>
        where
            'a: 't,
        {
            unimplemented!()
        }
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn unwritable_dir_fails_before_reading() {
        use std::os::unix::fs::PermissionsExt;

        let dir = TempDir::new().unwrap();
        let reads = Arc::new(AtomicUsize::new(0));
        let driver = Arc::new(Counting {
            inner: sqlite(&dir, 3).await,
            reads: reads.clone(),
        });
        let locked = dir.path().join("locked");
        std::fs::create_dir(&locked).unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o500)).unwrap();
        if std::fs::write(locked.join("probe"), "").is_ok() {
            // Root (or a filesystem without permissions) ignores the mode.
            std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o700)).unwrap();
            eprintln!("skipped: directory mode 0o500 is not enforced here");
            return;
        }
        let path = locked.join("out.csv");
        let res = run_export(
            driver,
            "main".into(),
            table(),
            csv(),
            path.clone(),
            ExportProgress::default(),
        )
        .await;
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o700)).unwrap();
        match res {
            Err(ExportError::Failed { reason, .. }) => {
                assert!(reason.contains("Permission denied"), "{reason}")
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(reads.load(Ordering::SeqCst), 0);
        assert!(!path.exists());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn empty_export_creates_file() {
        let dir = TempDir::new().unwrap();
        let driver = sqlite(&dir, 0).await;
        let path = dir.path().join("out.json");
        let summary = run_export(
            driver,
            "main".into(),
            table(),
            RowWriter::Json(JsonWriter::new(JsonOptions::default())),
            path.clone(),
            ExportProgress::default(),
        )
        .await
        .unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "[]");
        assert_eq!(summary.rows, 0);
        assert!(temp_files(dir.path()).is_empty());
    }

    #[test]
    fn write_loaded_writes_rows() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("out.csv");
        let col = |n: &str| ColumnInfo {
            name: n.into(),
            data_type: "int4".into(),
            nullable: true,
            is_primary_key: false,
            default_value: None,
            is_auto_generated: false,
            origin: None,
            is_generated: false,
            on_update_expr: None,
            enum_values: Vec::new(),
        };
        let cols = vec![col("a"), col("b")];
        let rows: Vec<Vec<Value>> = (1..=3)
            .map(|i| vec![Value::Int(i), Value::Int(i * 10)])
            .collect();
        let summary = write_loaded(&cols, &rows, csv(), &path, &AtomicBool::new(false)).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(text.lines().count(), 4, "{text}");
        assert_eq!(summary.rows, 3);
        assert_eq!(summary.bytes, text.len() as u64);
        assert!(temp_files(dir.path()).is_empty());
    }
    /// `SELECT id, name` for `n` rows named `<tag><i>`, and the CSV it exports to.
    fn tagged(tag: &str, n: u32) -> (ReadSource, String) {
        let sql = format!(
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < {n}) \
             SELECT i AS id, '{tag}' || i AS name FROM n"
        );
        let mut csv = String::from("id,name\n");
        for i in 1..=n {
            csv.push_str(&format!("{i},{tag}{i}\n"));
        }
        (ReadSource::Query(sql), csv)
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn concurrent_exports_to_one_target_never_interleave() {
        let (db_a, db_b, out) = (
            TempDir::new().unwrap(),
            TempDir::new().unwrap(),
            TempDir::new().unwrap(),
        );
        // Two connections, so both reads really run at once.
        let (a, b) = (sqlite(&db_a, 0).await, sqlite(&db_b, 0).await);
        let path = out.path().join("out.csv");
        // Someone else's file that happens to carry the old fixed temp name.
        let unrelated = out.path().join("out.csv.part");
        std::fs::write(&unrelated, "keep me").unwrap();
        let (src_a, csv_a) = tagged("a", 200_000);
        let (src_b, csv_b) = tagged("b", 200_000);
        let run = |driver, source| {
            tokio::spawn(run_export(
                driver,
                "main".into(),
                source,
                csv(),
                path.clone(),
                ExportProgress::default(),
            ))
        };
        let (ra, rb) = tokio::join!(run(a, src_a), run(b, src_b));
        let (ra, rb) = (ra.unwrap(), rb.unwrap());
        for r in [&ra, &rb] {
            assert!(
                matches!(r, Ok(_) | Err(ExportError::Failed { .. })),
                "{r:?}"
            );
        }
        assert!(ra.is_ok() || rb.is_ok(), "{ra:?} {rb:?}");
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(
            text == csv_a || text == csv_b,
            "the target is not one whole export"
        );
        assert_eq!(std::fs::read_to_string(&unrelated).unwrap(), "keep me");
        assert_eq!(temp_files(out.path()), vec![unrelated]);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn abort_before_first_batch_frees_connection_at_once() {
        let dir = TempDir::new().unwrap();
        let driver = sqlite(&dir, 0).await;
        let path = dir.path().join("out.csv");
        std::fs::write(&path, "old").unwrap();
        let progress = ExportProgress::default();
        // The sort has to read every row before the first one comes out.
        let slow = format!("{ENDLESS} ORDER BY i DESC");
        let task = tokio::spawn(run_export(
            driver.clone(),
            "main".into(),
            ReadSource::Query(slow),
            csv(),
            path.clone(),
            progress.clone(),
        ));
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(
            progress.rows.load(Ordering::SeqCst),
            0,
            "not before the first batch"
        );
        // What Cancel does: set the flag and abort the job.
        progress.cancel.store(true, Ordering::SeqCst);
        task.abort();
        let res = timeout(Duration::from_secs(2), task)
            .await
            .expect("the aborted export did not end promptly");
        assert!(res.unwrap_err().is_cancelled());
        assert_driver_free_within(&driver, Duration::from_secs(2)).await;
        timeout(Duration::from_secs(5), async {
            while !temp_files(dir.path()).is_empty() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the temp file outlived the aborted export");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "old");
    }

    #[test]
    fn cancelled_write_never_replaces_target() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("out.csv");
        std::fs::write(&path, "old").unwrap();
        let cols = vec![ColumnInfo {
            name: "a".into(),
            data_type: "int4".into(),
            nullable: true,
            is_primary_key: false,
            default_value: None,
            is_auto_generated: false,
            origin: None,
            is_generated: false,
            on_update_expr: None,
            enum_values: Vec::new(),
        }];
        let cancel = AtomicBool::new(true);
        let res = write_loaded(&cols, &[vec![Value::Int(1)]], csv(), &path, &cancel);
        assert!(matches!(res, Err(ExportError::Cancelled)), "{res:?}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "old");
        assert!(temp_files(dir.path()).is_empty());
    }
}
