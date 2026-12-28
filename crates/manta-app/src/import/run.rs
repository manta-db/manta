//! Async streaming orchestrator connecting file readers to `DriverAdapter::{import_rows, import_sql}`.

use crate::i18n::tr;
use crate::trf;
use std::collections::HashMap;
use std::fs::File;
use std::io::{BufReader, Read};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use flate2::read::GzDecoder;
use manta_core::MantaError;
use manta_core::connection::{AccessMode, EngineKind};
use manta_core::driver::{
    ColumnInfo, DriverAdapter, ImportBatchMsg, ImportedRow, RowErrorPolicy, RowImportPlan,
    RowImportProgress, SqlImportProgress, SqlStreamMsg,
};
use tokio::sync::mpsc;

use super::coerce::coerce_cell_for_model;
use super::failed_writer::{FailedRowsFile, SqlErrorLogFile};
use super::sql_split::{SqlStatementStream, check_statement_scope};
use super::tabular::{CountingBomReader, TabularStream};
use super::{CsvImportOptions, DataFormat};

const SEND_BATCH_ROWS: usize = 500;

/// Live progress counters updated off the UI thread and polled by the workspace progress strip.
#[derive(Debug, Clone)]
pub struct ImportProgress {
    pub bytes_read: Arc<AtomicU64>,
    pub total_bytes: u64,
    pub count: Arc<AtomicU64>,
    pub failed: Arc<AtomicU64>,
}

impl ImportProgress {
    pub fn new(total_bytes: u64) -> Self {
        Self {
            bytes_read: Arc::new(AtomicU64::new(0)),
            total_bytes,
            count: Arc::new(AtomicU64::new(0)),
            failed: Arc::new(AtomicU64::new(0)),
        }
    }

    pub fn fraction(&self) -> f32 {
        if self.total_bytes == 0 {
            return 0.0;
        }
        (self.bytes_read.load(Ordering::Relaxed) as f32 / self.total_bytes as f32).clamp(0.0, 1.0)
    }
}

/// Request built from [`super::dialog::ImportDataModel`] to execute a data import.
#[derive(Debug, Clone)]
pub struct DataImportRequest {
    pub path: PathBuf,
    pub file_name: String,
    pub format: DataFormat,
    pub csv_opts: CsvImportOptions,
    pub source_columns: Vec<String>,
    pub create_table_sql: Option<String>,
    pub target_table: String,
    /// `(source_column_index, target_ColumnInfo)` in insert column order.
    pub mapped_columns: Vec<(usize, ColumnInfo)>,
    /// When true, stream raw JSON/NDJSON objects directly as single-column `"document"` rows
    /// without key projection (used for `DataModel::Document` JSON/NDJSON imports).
    pub document_raw_mode: bool,
    pub single_transaction: bool,
    pub on_error: RowErrorPolicy,
}

/// Request built from [`super::dialog::ImportSqlModel`] to execute a SQL file import.
#[derive(Debug, Clone)]
pub struct SqlImportRequest {
    pub path: PathBuf,
    pub file_name: String,
    pub gzip: bool,
    pub engine: EngineKind,
    pub single_transaction: bool,
    pub continue_on_error: bool,
}

#[derive(Debug, Clone)]
pub enum ImportSuccessKind {
    Rows {
        table: String,
        inserted: u64,
        failed: u64,
        created_table: bool,
        failed_file: Option<Arc<FailedRowsFile>>,
        first_error: Option<String>,
    },
    Sql {
        executed: u64,
        failed: u64,
        error_log: Option<Arc<SqlErrorLogFile>>,
        first_error: Option<String>,
    },
}

#[derive(Debug, Clone)]
pub struct ImportSuccess {
    pub file_name: String,
    pub elapsed: Duration,
    pub kind: ImportSuccessKind,
}

#[derive(Debug, Clone)]
pub struct ImportFailure {
    pub cancelled: bool,
    pub at_label: String,
    pub reason: String,
    pub rolled_back: bool,
}

fn record_failed_row(
    slot: &Mutex<Option<FailedRowsFile>>,
    headers: &[String],
    first_error: &Mutex<Option<String>>,
    row_number: u64,
    fields: &[String],
    error: &str,
) {
    {
        let mut fe = first_error.lock().unwrap_or_else(|e| e.into_inner());
        if fe.is_none() {
            *fe = Some(trf!("row {row}: {error}", row = row_number, error = error));
        }
    }
    let mut guard = slot.lock().unwrap_or_else(|e| e.into_inner());
    if guard.is_none() {
        *guard = FailedRowsFile::create(headers).ok();
    }
    if let Some(writer) = guard.as_mut() {
        let _ = writer.write_row(fields, error);
    }
}

pub async fn run_data_import(
    driver: Arc<dyn DriverAdapter>,
    access: AccessMode,
    database: String,
    req: DataImportRequest,
    progress: ImportProgress,
    cancel: Arc<AtomicBool>,
) -> Result<ImportSuccess, ImportFailure> {
    if access == AccessMode::ReadOnly {
        return Err(ImportFailure {
            cancelled: false,
            at_label: tr("Import blocked").into(),
            reason: tr("Connection is read-only").into(),
            rolled_back: false,
        });
    }
    if req.mapped_columns.is_empty() {
        return Err(ImportFailure {
            cancelled: false,
            at_label: tr("Import invalid").into(),
            reason: tr("No columns mapped").into(),
            rolled_back: false,
        });
    }

    let start = Instant::now();
    let data_model = driver.engine().spec().data_model;
    let created_table = req.create_table_sql.is_some();
    let plan = RowImportPlan {
        create_table_sql: req.create_table_sql.clone(),
        target_table: req.target_table.clone(),
        columns: req
            .mapped_columns
            .iter()
            .map(|(_, c)| c.name.clone())
            .collect(),
        single_transaction: req.single_transaction,
        on_error: req.on_error,
    };

    let (batch_tx, batch_rx) = mpsc::channel::<ImportBatchMsg>(4);
    let (prog_tx, mut prog_rx) = mpsc::channel::<RowImportProgress>(16);

    let failed_writer: Arc<Mutex<Option<FailedRowsFile>>> = Arc::new(Mutex::new(None));
    let first_error: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let inflight_raw: Arc<Mutex<HashMap<u64, Vec<String>>>> =
        Arc::new(Mutex::new(HashMap::new()));
    let parse_failed_count = Arc::new(AtomicU64::new(0));

    // Producer task: streams file, coerces cells, sends batches to driver.
    let prod_req = req.clone();
    let prod_bytes = progress.bytes_read.clone();
    let prod_failed_counter = progress.failed.clone();
    let prod_cancel = cancel.clone();
    let prod_writer = failed_writer.clone();
    let prod_first_err = first_error.clone();
    let prod_inflight = inflight_raw.clone();
    let prod_parse_failed = parse_failed_count.clone();

    let producer = tokio::task::spawn_blocking(move || -> Result<(), ImportFailure> {
        let stream = if prod_req.document_raw_mode {
            TabularStream::open_raw_json(&prod_req.path, prod_req.format, prod_bytes)
        } else {
            TabularStream::open(
                &prod_req.path,
                prod_req.format,
                prod_req.csv_opts,
                prod_req.source_columns.clone(),
                prod_bytes,
            )
        }
        .map_err(|reason| ImportFailure {
            cancelled: false,
            at_label: tr("Could not open file").into(),
            reason,
            rolled_back: false,
        })?;

        let mut batch: Vec<ImportedRow> = Vec::with_capacity(SEND_BATCH_ROWS);

        for item in stream {
            if prod_cancel.load(Ordering::Relaxed) {
                return Err(ImportFailure {
                    cancelled: true,
                    at_label: tr("Import cancelled").into(),
                    reason: tr("Cancelled by user").into(),
                    rolled_back: prod_req.single_transaction,
                });
            }
            let parsed = match item {
                Ok(row) => row,
                Err(err) => match prod_req.on_error {
                    RowErrorPolicy::Skip => {
                        prod_parse_failed.fetch_add(1, Ordering::Relaxed);
                        prod_failed_counter.fetch_add(1, Ordering::Relaxed);
                        record_failed_row(
                            &prod_writer,
                            &prod_req.source_columns,
                            &prod_first_err,
                            err.row_number,
                            &err.raw_fields,
                            &err.error,
                        );
                        continue;
                    }
                    RowErrorPolicy::Rollback => {
                        return Err(ImportFailure {
                            cancelled: false,
                            at_label: trf!("Import failed at row {row}", row = err.row_number),
                            reason: err.error,
                            rolled_back: prod_req.single_transaction,
                        });
                    }
                    RowErrorPolicy::StopKeep => {
                        if !batch.is_empty() {
                            let _ = batch_tx
                                .blocking_send(ImportBatchMsg::Batch(std::mem::take(&mut batch)));
                        }
                        let _ = batch_tx.blocking_send(ImportBatchMsg::Finish);
                        return Err(ImportFailure {
                            cancelled: false,
                            at_label: trf!("Import stopped at row {row}", row = err.row_number),
                            reason: err.error,
                            rolled_back: false,
                        });
                    }
                },
            };

            let mut values = Vec::with_capacity(prod_req.mapped_columns.len());
            let mut coerce_err: Option<String> = None;
            for (src_idx, target_col) in &prod_req.mapped_columns {
                let raw_cell = parsed
                    .cells
                    .get(*src_idx)
                    .unwrap_or(&super::RawCell::Null);
                match coerce_cell_for_model(
                    raw_cell,
                    target_col,
                    data_model,
                    prod_req.csv_opts.null_empty,
                    prod_req.csv_opts.trim,
                ) {
                    Ok(v) => values.push(v),
                    Err(e) => {
                        coerce_err = Some(e);
                        break;
                    }
                }
            }
            if let Some(err_msg) = coerce_err {
                match prod_req.on_error {
                    RowErrorPolicy::Skip => {
                        prod_parse_failed.fetch_add(1, Ordering::Relaxed);
                        prod_failed_counter.fetch_add(1, Ordering::Relaxed);
                        record_failed_row(
                            &prod_writer,
                            &prod_req.source_columns,
                            &prod_first_err,
                            parsed.row_number,
                            &parsed.raw_fields,
                            &err_msg,
                        );
                        continue;
                    }
                    RowErrorPolicy::Rollback => {
                        return Err(ImportFailure {
                            cancelled: false,
                            at_label: trf!("Import failed at row {row}", row = parsed.row_number),
                            reason: err_msg,
                            rolled_back: prod_req.single_transaction,
                        });
                    }
                    RowErrorPolicy::StopKeep => {
                        if !batch.is_empty() {
                            let _ = batch_tx
                                .blocking_send(ImportBatchMsg::Batch(std::mem::take(&mut batch)));
                        }
                        let _ = batch_tx.blocking_send(ImportBatchMsg::Finish);
                        return Err(ImportFailure {
                            cancelled: false,
                            at_label: trf!("Import stopped at row {row}", row = parsed.row_number),
                            reason: err_msg,
                            rolled_back: false,
                        });
                    }
                }
            }

            if prod_req.on_error == RowErrorPolicy::Skip {
                prod_inflight
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(parsed.row_number, parsed.raw_fields);
            }
            batch.push(ImportedRow {
                row_number: parsed.row_number,
                values,
            });
            if batch.len() >= SEND_BATCH_ROWS {
                let to_send = std::mem::replace(&mut batch, Vec::with_capacity(SEND_BATCH_ROWS));
                if batch_tx.blocking_send(ImportBatchMsg::Batch(to_send)).is_err() {
                    // Driver already terminated (likely due to fatal DB error); let driver result win.
                    return Ok(());
                }
            }
        }

        if prod_cancel.load(Ordering::Relaxed) {
            return Err(ImportFailure {
                cancelled: true,
                at_label: tr("Import cancelled").into(),
                reason: tr("Cancelled by user").into(),
                rolled_back: prod_req.single_transaction,
            });
        }
        if !batch.is_empty() && batch_tx.blocking_send(ImportBatchMsg::Batch(batch)).is_err() {
            return Ok(());
        }
        let _ = batch_tx.blocking_send(ImportBatchMsg::Finish);
        Ok(())
    });

    // Progress collector task: updates atomic counters & writes DB-rejected rows to failed CSV.
    let col_count = progress.count.clone();
    let col_failed = progress.failed.clone();
    let col_writer = failed_writer.clone();
    let col_first_err = first_error.clone();
    let col_inflight = inflight_raw.clone();
    let col_headers = req.source_columns.clone();
    let collector = tokio::spawn(async move {
        while let Some(ev) = prog_rx.recv().await {
            col_count.fetch_add(ev.inserted, Ordering::Relaxed);
            if !ev.failed.is_empty() {
                col_failed.fetch_add(ev.failed.len() as u64, Ordering::Relaxed);
                for f in ev.failed {
                    let raw = col_inflight
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .remove(&f.row_number)
                        .unwrap_or_default();
                    record_failed_row(
                        &col_writer,
                        &col_headers,
                        &col_first_err,
                        f.row_number,
                        &raw,
                        &f.error,
                    );
                }
            }
            // Evict only rows already completed by the driver; never wipe still-queued batches.
            if ev.last_row_number > 0 {
                let mut map = col_inflight.lock().unwrap_or_else(|e| e.into_inner());
                map.retain(|&rn, _| rn > ev.last_row_number);
            }
        }
    });

    let drv_res = driver.import_rows(&database, plan, batch_rx, prog_tx).await;
    let prod_res = producer.await.map_err(|e| ImportFailure {
        cancelled: false,
        at_label: tr("Import failed").into(),
        reason: trf!("Reader task failed: {err}", err = e),
        rolled_back: req.single_transaction,
    })?;
    let _ = collector.await;

    prod_res?;

    match drv_res {
        Err(MantaError::Cancelled) => Err(ImportFailure {
            cancelled: true,
            at_label: tr("Import cancelled").into(),
            reason: tr("Cancelled by user").into(),
            rolled_back: req.single_transaction,
        }),
        Err(e) => Err(ImportFailure {
            cancelled: false,
            at_label: tr("Import failed").into(),
            reason: e.to_string(),
            rolled_back: req.single_transaction,
        }),
        Ok(outcome) => {
            if let Some(fatal) = outcome.fatal_error {
                return Err(ImportFailure {
                    cancelled: false,
                    at_label: trf!("Import failed at row {row}", row = fatal.row_number),
                    reason: fatal.error,
                    rolled_back: outcome.rolled_back,
                });
            }
            let total_failed =
                outcome.failed_count + parse_failed_count.load(Ordering::Relaxed);
            let mut guard = failed_writer.lock().unwrap_or_else(|e| e.into_inner());
            let failed_file = guard.take().map(|mut f| {
                let _ = f.finish();
                Arc::new(f)
            });
            let first_err = first_error.lock().unwrap_or_else(|e| e.into_inner()).take();
            Ok(ImportSuccess {
                file_name: req.file_name,
                elapsed: start.elapsed(),
                kind: ImportSuccessKind::Rows {
                    table: req.target_table,
                    inserted: outcome.inserted,
                    failed: total_failed,
                    created_table,
                    failed_file,
                    first_error: first_err,
                },
            })
        }
    }
}

pub async fn run_sql_import(
    driver: Arc<dyn DriverAdapter>,
    access: AccessMode,
    database: String,
    req: SqlImportRequest,
    progress: ImportProgress,
    cancel: Arc<AtomicBool>,
) -> Result<ImportSuccess, ImportFailure> {
    if access == AccessMode::ReadOnly {
        return Err(ImportFailure {
            cancelled: false,
            at_label: tr("Import blocked").into(),
            reason: tr("Connection is read-only").into(),
            rolled_back: false,
        });
    }

    let start = Instant::now();
    let (stmt_tx, stmt_rx) = mpsc::channel::<SqlStreamMsg>(8);
    let (prog_tx, mut prog_rx) = mpsc::channel::<SqlImportProgress>(16);

    let error_log: Arc<Mutex<Option<SqlErrorLogFile>>> = Arc::new(Mutex::new(None));
    let first_error: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));

    let prod_req = req.clone();
    let prod_db = database.clone();
    let prod_bytes = progress.bytes_read.clone();
    let prod_cancel = cancel.clone();

    let producer = tokio::task::spawn_blocking(move || -> Result<(), ImportFailure> {
        let file = File::open(&prod_req.path).map_err(|e| ImportFailure {
            cancelled: false,
            at_label: tr("Could not open SQL file").into(),
            reason: e.to_string(),
            rolled_back: false,
        })?;
        let counting = CountingBomReader::new(file, prod_bytes);
        let reader: Box<dyn Read + Send> = if prod_req.gzip {
            Box::new(GzDecoder::new(counting))
        } else {
            Box::new(counting)
        };
        let stream = SqlStatementStream::new(BufReader::new(reader), prod_req.engine);

        for item in stream {
            if prod_cancel.load(Ordering::Relaxed) {
                return Err(ImportFailure {
                    cancelled: true,
                    at_label: tr("SQL import cancelled").into(),
                    reason: tr("Cancelled by user").into(),
                    rolled_back: prod_req.single_transaction,
                });
            }
            let chunk = item.map_err(|e| ImportFailure {
                cancelled: false,
                at_label: trf!("SQL parse error at line {line}", line = e.line),
                reason: e.message,
                rolled_back: prod_req.single_transaction,
            })?;
            if let Err(scope_err) = check_statement_scope(prod_req.engine, &prod_db, &chunk.sql) {
                return Err(ImportFailure {
                    cancelled: false,
                    at_label: trf!("Blocked at statement {index} (line {line})", index = chunk.index, line = chunk.line),
                    reason: scope_err,
                    rolled_back: prod_req.single_transaction,
                });
            }
            if stmt_tx.blocking_send(SqlStreamMsg::Statement(chunk)).is_err() {
                return Ok(());
            }
        }
        if prod_cancel.load(Ordering::Relaxed) {
            return Err(ImportFailure {
                cancelled: true,
                at_label: tr("SQL import cancelled").into(),
                reason: tr("Cancelled by user").into(),
                rolled_back: prod_req.single_transaction,
            });
        }
        let _ = stmt_tx.blocking_send(SqlStreamMsg::Finish);
        Ok(())
    });

    let col_count = progress.count.clone();
    let col_failed = progress.failed.clone();
    let col_log = error_log.clone();
    let col_first_err = first_error.clone();
    let collector = tokio::spawn(async move {
        while let Some(ev) = prog_rx.recv().await {
            col_count.fetch_add(ev.executed, Ordering::Relaxed);
            if let Some(f) = ev.failed {
                col_failed.fetch_add(1, Ordering::Relaxed);
                {
                    let mut fe = col_first_err.lock().unwrap_or_else(|e| e.into_inner());
                    if fe.is_none() {
                        *fe = Some(trf!("statement {index} (line {line}): {error}", index = f.index, line = f.line, error = f.error));
                    }
                }
                let mut guard = col_log.lock().unwrap_or_else(|e| e.into_inner());
                if guard.is_none() {
                    *guard = SqlErrorLogFile::create().ok();
                }
                if let Some(log) = guard.as_mut() {
                    let _ = log.write_error(f.index, f.line, &f.snippet, &f.error);
                }
            }
        }
    });

    let drv_res = driver
        .import_sql(
            &database,
            req.single_transaction,
            req.continue_on_error,
            stmt_rx,
            prog_tx,
        )
        .await;
    let prod_res = producer.await.map_err(|e| ImportFailure {
        cancelled: false,
        at_label: tr("SQL import failed").into(),
        reason: trf!("SQL reader task failed: {err}", err = e),
        rolled_back: req.single_transaction,
    })?;
    let _ = collector.await;

    prod_res?;

    match drv_res {
        Err(MantaError::Cancelled) => Err(ImportFailure {
            cancelled: true,
            at_label: tr("SQL import cancelled").into(),
            reason: tr("Cancelled by user").into(),
            rolled_back: req.single_transaction,
        }),
        Err(e) => Err(ImportFailure {
            cancelled: false,
            at_label: tr("SQL import failed").into(),
            reason: e.to_string(),
            rolled_back: req.single_transaction,
        }),
        Ok(outcome) => {
            if let Some(fatal) = outcome.fatal_error {
                return Err(ImportFailure {
                    cancelled: false,
                    at_label: trf!("SQL import failed at statement {index} (line {line})", index = fatal.index, line = fatal.line),
                    reason: fatal.error,
                    rolled_back: outcome.rolled_back,
                });
            }
            let mut guard = error_log.lock().unwrap_or_else(|e| e.into_inner());
            let log_file = guard.take().map(|mut f| {
                let _ = f.finish();
                Arc::new(f)
            });
            let first_err = first_error.lock().unwrap_or_else(|e| e.into_inner()).take();
            Ok(ImportSuccess {
                file_name: req.file_name,
                elapsed: start.elapsed(),
                kind: ImportSuccessKind::Sql {
                    executed: outcome.executed,
                    failed: outcome.failed_count,
                    error_log: log_file,
                    first_error: first_err,
                },
            })
        }
    }
}
