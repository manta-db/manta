//! Async orchestrator for database Backup & Restore reusing [`ConnectionStore`],
//! [`ConnectionManager`], [`SshTunnelManager`], and [`TempSecretDir`].

use crate::i18n::tr;
use crate::trf;
use std::fs::File;
use std::io::{BufRead, BufReader, BufWriter, ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use flate2::Compression;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use manta_core::connection::{
    AccessMode, ConnectionConfig, ResolvedSecrets, WorktreeKey,
};
use manta_core::driver::DriverAdapter;
use manta_drivers::manager::ConnectionManager;
use manta_drivers::ssh::{ActiveTunnel, SshTunnelManager};
use manta_drivers::store::ConnectionStore;

use super::dialect::{
    BackupCommandContext, BackupStrategy, RestoreCommandContext, backup_dialect,
};
use super::duckdb::{run_duckdb_backup, run_duckdb_restore};
use super::sqlite::{backup_sqlite, restore_sqlite};
use super::temp_secrets::TempSecretDir;
use super::tools::{CommandSpec, detect_tool};
use super::{
    BackupError, BackupFormat, BackupOptions, BackupProgress, BackupSummary, RestoreFormat,
    RestoreOptions, RestoreSummary, probe_restore_file,
};
use crate::form::default_port;
use crate::keyvalue::backup::{back_up, restore_end, restore_while};
use crate::keyvalue::driver_for;
use crate::keyvalue::staged::refusal;

const POLL_INTERVAL: Duration = Duration::from_millis(50);

/// Context shared by [`run_backup`] and [`run_restore`].
pub struct BackupContext {
    pub worktree: WorktreeKey,
    pub store: Arc<ConnectionStore>,
    pub manager: Arc<ConnectionManager>,
    pub ssh: Arc<SshTunnelManager>,
    pub data_dir: PathBuf,
    pub progress: BackupProgress,
    pub cancel: Arc<AtomicBool>,
    /// As the user saw it when they asked. A restore is refused if it is not the same any more.
    pub connection: ConnectionConfig,
}

fn secret_redactions(secrets: &ResolvedSecrets) -> Vec<String> {
    let mut out = Vec::new();
    for s in [
        &secrets.password,
        &secrets.ssh_password,
        &secrets.ssh_passphrase,
        &secrets.jump_ssh_password,
        &secrets.jump_ssh_passphrase,
        &secrets.sqlcipher_key,
    ]
    .into_iter()
    .flatten()
    {
        if s.len() >= 6 {
            out.push(s.clone());
        }
    }
    if let Some(pw) = &secrets.password
        && pw.len() >= 6
    {
        let encoded = utf8_percent_encode(pw, NON_ALPHANUMERIC).to_string();
        if encoded.len() >= 6 && encoded != *pw {
            out.push(encoded);
        }
    }
    // Longest first so a shorter secret never partially redacts a longer one.
    out.sort_by_key(|s| std::cmp::Reverse(s.len()));
    out
}

async fn open_backup_tunnel(
    ctx: &BackupContext,
    cfg: &ConnectionConfig,
    secrets: &ResolvedSecrets,
) -> Result<Option<ActiveTunnel>, BackupError> {
    if cfg.ssh.is_none() && cfg.tunnel_command.is_none() {
        return Ok(None);
    }
    let remote_host = cfg.host.as_deref().unwrap_or("localhost");
    let remote_port = cfg
        .port
        .or_else(|| default_port(cfg.engine))
        .unwrap_or(5432);
    if let Some(ssh_cfg) = &cfg.ssh {
        let msg = match &ssh_cfg.jump_host {
            Some(j) => trf!("Opening SSH tunnel via {host}:{port} (jump {host2}:{port2})…", host = ssh_cfg.host, port = ssh_cfg.port, host2 = j.host, port2 = j.port),
            None => trf!("Opening SSH tunnel via {host}:{port}…", host = ssh_cfg.host, port = ssh_cfg.port),
        };
        ctx.progress.push_log(&msg, &[]);
    } else if cfg.tunnel_command.is_some() {
        ctx.progress.push_log(tr("Starting custom tunnel command…"), &[]);
    }
    ctx.ssh
        .open_for_connection(cfg, secrets, remote_host, remote_port)
        .await
        .map_err(|e| BackupError::SshOrAuth(e.to_string()))
}

async fn load_config_and_secrets(
    store: Arc<ConnectionStore>,
    connection_id: String,
) -> Result<(ConnectionConfig, ResolvedSecrets), BackupError> {
    tokio::task::spawn_blocking(move || {
        let cfg = store
            .get(&connection_id)
            .map_err(|e| BackupError::SshOrAuth(e.to_string()))?
            .ok_or_else(|| BackupError::SshOrAuth(trf!("Unknown connection: {connection_id}", connection_id = connection_id)))?;
        let secrets = store
            .resolve_secrets(&connection_id)
            .map_err(|e| BackupError::SshOrAuth(e.to_string()))?;
        Ok((cfg, secrets))
    })
    .await
    .map_err(|e| BackupError::Io(trf!("config load task failed: {err}", err = e)))?
}

async fn key_value_driver(ctx: &BackupContext) -> Result<Arc<dyn DriverAdapter>, BackupError> {
    driver_for(&ctx.manager, &ctx.connection).await.map_err(BackupError::SshOrAuth)
}

/// Runs a database backup for `ctx.worktree` to `output_path`.
pub async fn run_backup(
    ctx: BackupContext,
    output_path: PathBuf,
    opts: BackupOptions,
) -> Result<BackupSummary, BackupError> {
    if !opts.format.is_single_file_snapshot() && !opts.include_schema && !opts.include_data {
        return Err(BackupError::InvalidOptions(
            tr("Select at least one of 'Include schema' or 'Include data'").into(),
        ));
    }

    let (cfg, secrets) =
        load_config_and_secrets(ctx.store.clone(), ctx.worktree.connection_id.clone()).await?;

    let dialect = backup_dialect(cfg.engine)
        .as_supported()
        .ok_or_else(|| {
            BackupError::UnsupportedFormat(trf!("Backup is not supported for {engine}", engine = format!("{:?}", cfg.engine)))
        })?;

    match dialect.strategy() {
        BackupStrategy::BuiltInSqlite => {
            let progress = ctx.progress.clone();
            let cancel = ctx.cancel.clone();
            return tokio::task::spawn_blocking(move || {
                backup_sqlite(&cfg, &secrets, &output_path, &opts, &progress, &cancel)
            })
            .await
            .map_err(|e| BackupError::Io(trf!("SQLite backup task failed: {err}", err = e)))?;
        }
        BackupStrategy::BuiltInDuckDb => {
            return run_duckdb_backup(
                &cfg,
                &ctx.manager,
                &output_path,
                &opts,
                &ctx.progress,
                &ctx.cancel,
            )
            .await;
        }
        BackupStrategy::BuiltInKeyValue => {
            let started = Instant::now();
            let driver = key_value_driver(&ctx).await?;
            let database = &ctx.worktree.database;
            let (keys, too_large) =
                back_up(&*driver, database, &output_path, &ctx.progress, &ctx.cancel).await?;
            return Ok(BackupSummary {
                bytes_written: std::fs::metadata(&output_path).map(|m| m.len()).unwrap_or(0),
                output_path,
                elapsed_ms: started.elapsed().as_millis() as u64,
                keys: Some(keys),
                notice: too_large.notice(),
            });
        }
        BackupStrategy::ExternalCli => {}
    }

    if ctx.worktree.database.trim().is_empty() {
        return Err(BackupError::InvalidOptions(
            tr("Target database name is required").into(),
        ));
    }

    if ctx.cancel.load(Ordering::Relaxed) {
        return Err(BackupError::Cancelled);
    }

    // Open SSH tunnel if configured on the connection (moved into spawn_blocking so aborting the
    // outer future never tears down the tunnel while the CLI process is still running).
    let tunnel = open_backup_tunnel(&ctx, &cfg, &secrets).await?;
    if ctx.cancel.load(Ordering::Relaxed) {
        return Err(BackupError::Cancelled);
    }
    let tunnel_port = tunnel.as_ref().map(|t| t.local_port());

    let database = ctx.worktree.database.clone();
    let data_dir = ctx.data_dir.clone();
    let progress = ctx.progress.clone();
    let cancel = ctx.cancel.clone();

    tokio::task::spawn_blocking(move || {
        let _tunnel_keepalive = tunnel;
        if cancel.load(Ordering::Relaxed) {
            return Err(BackupError::Cancelled);
        }
        let started = Instant::now();
        let tool_kind = dialect.backup_tool().ok_or_else(|| {
            BackupError::UnsupportedFormat(trf!("Backup is not supported for {engine}", engine = format!("{:?}", cfg.engine)))
        })?;
        let tool = detect_tool(cfg.engine, tool_kind, opts.custom_tool_path.as_deref())
            .ok_or_else(|| BackupError::ToolNotFound {
                tool: tool_kind.display_name(cfg.engine).to_string(),
                hint: tool_kind.install_hint(cfg.engine).to_string(),
            })?;

        let mut temp_dir = TempSecretDir::new(&data_dir).map_err(BackupError::Io)?;
        let mut cmd_ctx = BackupCommandContext {
            tool: &tool,
            cfg: &cfg,
            secrets: &secrets,
            database: &database,
            tunnel_port,
            opts: &opts,
            temp_dir: &mut temp_dir,
        };
        let spec = dialect
            .build_backup_command(&mut cmd_ctx)
            .map_err(BackupError::InvalidOptions)?;

        let redact = secret_redactions(&secrets);
        // Only SqlGzip is compressed in-process; MongoArchiveGzip is already gzipped by `mongodump --gzip`.
        let gzip = opts.format == BackupFormat::SqlGzip;
        execute_backup_process(&spec, &output_path, gzip, &progress, &cancel, &redact, started)
    })
    .await
    .map_err(|e| BackupError::Io(trf!("backup task failed: {err}", err = e)))?
}

/// Runs a database restore for `ctx.worktree` from `input_path`.
pub async fn run_restore(
    ctx: BackupContext,
    input_path: PathBuf,
    opts: RestoreOptions,
) -> Result<RestoreSummary, BackupError> {
    let (cfg, secrets) =
        load_config_and_secrets(ctx.store.clone(), ctx.worktree.connection_id.clone()).await?;

    if cfg.access_mode == AccessMode::ReadOnly {
        return Err(BackupError::ReadOnlyConnection);
    }
    if let Some(why) = refusal(&ctx.connection, Some(&cfg), true) {
        return Err(BackupError::InvalidOptions(trf!("{why} Nothing was restored.", why = why)));
    }

    let dialect = backup_dialect(cfg.engine)
        .as_supported()
        .ok_or_else(|| {
            BackupError::UnsupportedFormat(trf!("Restore is not supported for {engine}", engine = format!("{:?}", cfg.engine)))
        })?;

    let probe = probe_restore_file(&input_path, cfg.engine)
        .map_err(BackupError::UnsupportedFormat)?;

    match dialect.strategy() {
        BackupStrategy::BuiltInSqlite => {
            let guard = ctx
                .manager
                .begin_maintenance(&cfg.id)
                .await
                .map_err(|e| BackupError::SshOrAuth(e.to_string()))?;
            let progress = ctx.progress.clone();
            let cancel = ctx.cancel.clone();
            let format = probe.format;
            return tokio::task::spawn_blocking(move || {
                let _guard_keepalive = guard;
                restore_sqlite(&cfg, &secrets, &input_path, format, &opts, &progress, &cancel)
            })
            .await
            .map_err(|e| BackupError::Io(trf!("SQLite restore task failed: {err}", err = e)))?;
        }
        BackupStrategy::BuiltInDuckDb => {
            return run_duckdb_restore(
                &cfg,
                &ctx.manager,
                &input_path,
                probe.format,
                &ctx.progress,
                &ctx.cancel,
            )
            .await;
        }
        BackupStrategy::BuiltInKeyValue => {
            let started = Instant::now();
            let driver = key_value_driver(&ctx).await?;
            let check = || {
                let now = ctx.store.get(&cfg.id).map_err(|e| e.to_string())?;
                refusal(&ctx.connection, now.as_ref(), true).map_or(Ok(()), |why| Err(why.into()))
            };
            let outcome = restore_while(
                &*driver,
                &ctx.worktree.database,
                &input_path,
                &opts,
                &ctx.progress,
                &ctx.cancel,
                check,
            )
            .await?;
            return Ok(RestoreSummary {
                input_path,
                bytes_read: ctx.progress.bytes(),
                elapsed_ms: started.elapsed().as_millis() as u64,
                pre_restore_backup: None,
                keys: Some(restore_end(&outcome)?),
            });
        }
        BackupStrategy::ExternalCli => {}
    }

    if ctx.worktree.database.trim().is_empty() {
        return Err(BackupError::InvalidOptions(
            tr("Target database name is required").into(),
        ));
    }
    if ctx.cancel.load(Ordering::Relaxed) {
        return Err(BackupError::Cancelled);
    }

    let tunnel = open_backup_tunnel(&ctx, &cfg, &secrets).await?;
    if ctx.cancel.load(Ordering::Relaxed) {
        return Err(BackupError::Cancelled);
    }
    let tunnel_port = tunnel.as_ref().map(|t| t.local_port());

    let database = ctx.worktree.database.clone();
    let data_dir = ctx.data_dir.clone();
    let progress = ctx.progress.clone();
    let cancel = ctx.cancel.clone();
    let format = probe.format;

    tokio::task::spawn_blocking(move || {
        let _tunnel_keepalive = tunnel;
        if cancel.load(Ordering::Relaxed) {
            return Err(BackupError::Cancelled);
        }
        let started = Instant::now();
        let tool_kind = dialect
            .restore_tools(Some(&probe))
            .first()
            .copied()
            .ok_or_else(|| {
                BackupError::UnsupportedFormat(trf!("Restore is not supported for {engine}", engine = format!("{:?}", cfg.engine)))
            })?;
        let tool = detect_tool(cfg.engine, tool_kind, opts.custom_tool_path.as_deref())
            .ok_or_else(|| BackupError::ToolNotFound {
                tool: tool_kind.display_name(cfg.engine).to_string(),
                hint: tool_kind.install_hint(cfg.engine).to_string(),
            })?;

        let mut temp_dir = TempSecretDir::new(&data_dir).map_err(BackupError::Io)?;
        let mut cmd_ctx = RestoreCommandContext {
            tool: &tool,
            cfg: &cfg,
            secrets: &secrets,
            database: &database,
            tunnel_port,
            format,
            input_path: &input_path,
            opts: &opts,
            source_databases: &probe.source_databases,
            temp_dir: &mut temp_dir,
        };
        let spec = dialect
            .build_restore_command(&mut cmd_ctx)
            .map_err(BackupError::InvalidOptions)?;

        let redact = secret_redactions(&secrets);
        let stream_stdin = matches!(
            format,
            RestoreFormat::SqlPlain
                | RestoreFormat::SqlGzip
                | RestoreFormat::MongoArchive
                | RestoreFormat::MongoArchiveGzip
        );
        // MongoArchiveGzip is already gzipped and streamed raw into `mongorestore --archive --gzip`.
        let gzip = format == RestoreFormat::SqlGzip;
        execute_restore_process(
            &spec,
            &input_path,
            stream_stdin,
            gzip,
            &progress,
            &cancel,
            &redact,
            started,
        )
    })
    .await
    .map_err(|e| BackupError::Io(trf!("restore task failed: {err}", err = e)))?
}

// --------------------------------------------------------------------------- Deadlock-free child runners

fn spawn_stderr_reader(
    stderr: std::process::ChildStderr,
    progress: BackupProgress,
    redact: Vec<String>,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let reader = BufReader::new(stderr);
        for line in reader.lines().map_while(Result::ok) {
            progress.push_log(&line, &redact);
        }
    })
}

fn execute_backup_process(
    spec: &CommandSpec,
    output_path: &Path,
    gzip: bool,
    progress: &BackupProgress,
    cancel: &Arc<AtomicBool>,
    redact: &[String],
    started: Instant,
) -> Result<BackupSummary, BackupError> {
    if let Some(parent) = output_path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)
            .map_err(|e| BackupError::Io(trf!("cannot create output directory: {err}", err = e)))?;
    }

    let tmp_path = {
        let dir = output_path.parent().unwrap_or_else(|| Path::new("."));
        let stem = output_path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "backup".to_string());
        dir.join(format!(".{stem}.backup-{}.tmp", uuid::Uuid::new_v4()))
    };
    let out_file = File::create(&tmp_path)
        .map_err(|e| BackupError::Io(trf!("cannot create output file: {err}", err = e)))?;

    let mut cmd = spec.to_std_command();
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = cmd.spawn().map_err(|e| {
        let _ = std::fs::remove_file(&tmp_path);
        BackupError::Io(trf!("failed to start {program}: {err}", program = spec.program.display(), err = e))
    })?;

    let stdout = child.stdout.take().expect("stdout piped");
    let stderr = child.stderr.take().expect("stderr piped");
    let stderr_handle = spawn_stderr_reader(stderr, progress.clone(), redact.to_vec());

    let copy_progress = progress.clone();
    let copy_cancel = cancel.clone();
    let stdout_handle = std::thread::spawn(move || -> Result<(), String> {
        let mut reader = stdout;
        let mut buf = [0u8; 64 * 1024];
        if gzip {
            let mut enc = GzEncoder::new(BufWriter::new(out_file), Compression::default());
            loop {
                let n = reader.read(&mut buf).map_err(|e| trf!("read stdout: {err}", err = e))?;
                if n == 0 {
                    break;
                }
                if copy_cancel.load(Ordering::Relaxed) {
                    return Ok(());
                }
                enc.write_all(&buf[..n])
                    .map_err(|e| trf!("write gzip backup: {err}", err = e))?;
                copy_progress.add_bytes(n as u64);
            }
            let mut bw = enc.finish().map_err(|e| trf!("finish gzip: {err}", err = e))?;
            bw.flush().map_err(|e| trf!("flush backup: {err}", err = e))?;
            let f = bw.into_inner().map_err(|e| trf!("flush backup: {err}", err = e))?;
            let _ = f.sync_all();
        } else {
            let mut bw = BufWriter::new(out_file);
            loop {
                let n = reader.read(&mut buf).map_err(|e| trf!("read stdout: {err}", err = e))?;
                if n == 0 {
                    break;
                }
                if copy_cancel.load(Ordering::Relaxed) {
                    return Ok(());
                }
                bw.write_all(&buf[..n])
                    .map_err(|e| trf!("write backup: {err}", err = e))?;
                copy_progress.add_bytes(n as u64);
            }
            bw.flush().map_err(|e| trf!("flush backup: {err}", err = e))?;
            let f = bw.into_inner().map_err(|e| trf!("flush backup: {err}", err = e))?;
            let _ = f.sync_all();
        }
        Ok(())
    });

    // Main poll loop: responsive to cancel even while stdout/stderr threads are blocked.
    let status = loop {
        if cancel.load(Ordering::Relaxed) {
            let _ = child.kill();
            let _ = child.wait();
            // Join stdout writer so the temp file handle is closed before deleting `tmp_path`.
            let _ = stdout_handle.join();
            drop(stderr_handle);
            let _ = std::fs::remove_file(&tmp_path);
            return Err(BackupError::Cancelled);
        }
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => std::thread::sleep(POLL_INTERVAL),
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = stdout_handle.join();
                let _ = stderr_handle.join();
                let _ = std::fs::remove_file(&tmp_path);
                return Err(BackupError::Io(trf!("process wait failed: {err}", err = e)));
            }
        }
    };

    let copy_res = stdout_handle
        .join()
        .unwrap_or_else(|_| Err("stdout writer panicked".to_string()));
    let _ = stderr_handle.join();

    if cancel.load(Ordering::Relaxed) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(BackupError::Cancelled);
    }
    // Check disk-write errors before `!status.success()` so ENOSPC isn't masked by child SIGPIPE.
    if let Err(err) = copy_res {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(BackupError::Io(err));
    }
    if !status.success() {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(BackupError::ProcessFailed {
            exit_code: status.code(),
            stderr_tail: progress.tail_text(12),
        });
    }

    let bytes_written = std::fs::metadata(&tmp_path).map(|m| m.len()).unwrap_or(0);
    std::fs::rename(&tmp_path, output_path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp_path);
        BackupError::Io(trf!("cannot finalize backup file: {err}", err = e))
    })?;

    Ok(BackupSummary {
        output_path: output_path.to_path_buf(),
        bytes_written,
        elapsed_ms: started.elapsed().as_millis() as u64,
        keys: None,
        notice: None,
    })
}

#[allow(clippy::too_many_arguments)]
fn execute_restore_process(
    spec: &CommandSpec,
    input_path: &Path,
    stream_stdin: bool,
    gzip: bool,
    progress: &BackupProgress,
    cancel: &Arc<AtomicBool>,
    redact: &[String],
    started: Instant,
) -> Result<RestoreSummary, BackupError> {
    let input_size = std::fs::metadata(input_path).map(|m| m.len()).unwrap_or(0);

    let mut cmd = spec.to_std_command();
    cmd.stdin(if stream_stdin {
        Stdio::piped()
    } else {
        Stdio::null()
    })
    .stdout(Stdio::null())
    .stderr(Stdio::piped());

    let mut child = cmd.spawn().map_err(|e| {
        BackupError::Io(trf!("failed to start {program}: {err}", program = spec.program.display(), err = e))
    })?;

    let stderr = child.stderr.take().expect("stderr piped");
    let stderr_handle = spawn_stderr_reader(stderr, progress.clone(), redact.to_vec());

    let stdin_handle = if stream_stdin {
        let mut stdin = child.stdin.take().expect("stdin piped");
        let path = input_path.to_path_buf();
        let feed_progress = progress.clone();
        let feed_cancel = cancel.clone();
        Some(std::thread::spawn(move || -> Result<u64, String> {
            let file = File::open(&path).map_err(|e| trf!("cannot open restore file: {err}", err = e))?;
            let mut reader: Box<dyn Read> = if gzip {
                Box::new(GzDecoder::new(BufReader::new(file)))
            } else {
                Box::new(BufReader::new(file))
            };
            let mut buf = [0u8; 64 * 1024];
            let mut total: u64 = 0;
            loop {
                if feed_cancel.load(Ordering::Relaxed) {
                    return Ok(total);
                }
                let n = reader
                    .read(&mut buf)
                    .map_err(|e| trf!("cannot read restore file: {err}", err = e))?;
                if n == 0 {
                    break;
                }
                match stdin.write_all(&buf[..n]) {
                    Ok(()) => {
                        total += n as u64;
                        feed_progress.add_bytes(n as u64);
                    }
                    // Child exited early (e.g. auth error or ON_ERROR_STOP=1): stop feeding cleanly
                    // so the coordinator surfaces the real stderr + exit code instead of EPIPE.
                    Err(e) if e.kind() == ErrorKind::BrokenPipe => return Ok(total),
                    Err(e) => return Err(trf!("write to database tool stdin failed: {err}", err = e)),
                }
            }
            let _ = stdin.flush();
            Ok(total)
        }))
    } else {
        None
    };

    let status = loop {
        if cancel.load(Ordering::Relaxed) {
            let _ = child.kill();
            let _ = child.wait();
            drop(stdin_handle);
            drop(stderr_handle);
            return Err(BackupError::Cancelled);
        }
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => std::thread::sleep(POLL_INTERVAL),
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                if let Some(h) = stdin_handle {
                    let _ = h.join();
                }
                let _ = stderr_handle.join();
                return Err(BackupError::Io(trf!("process wait failed: {err}", err = e)));
            }
        }
    };

    let feed_res = stdin_handle.map(|h| {
        h.join()
            .unwrap_or_else(|_| Err("stdin feeder panicked".to_string()))
    });
    let _ = stderr_handle.join();

    if cancel.load(Ordering::Relaxed) {
        return Err(BackupError::Cancelled);
    }
    if !status.success() {
        return Err(BackupError::ProcessFailed {
            exit_code: status.code(),
            stderr_tail: progress.tail_text(12),
        });
    }
    let bytes_read = match feed_res {
        Some(Ok(n)) => n,
        Some(Err(err)) => return Err(BackupError::Io(err)),
        None => {
            progress.add_bytes(input_size);
            input_size
        }
    };

    Ok(RestoreSummary {
        input_path: input_path.to_path_buf(),
        bytes_read,
        elapsed_ms: started.elapsed().as_millis() as u64,
        pre_restore_backup: None,
        keys: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use manta_core::connection::{EngineKind, EnvTag};
    use manta_core::driver::DriverRegistry;
    use manta_drivers::store::InMemorySecretStore;

    fn test_ctx(
        dir: &Path,
        cfg: ConnectionConfig,
        secrets: ResolvedSecrets,
        db: &str,
    ) -> BackupContext {
        let store = Arc::new(ConnectionStore::new(
            dir.join("connections.json"),
            Arc::new(InMemorySecretStore::default()),
        ));
        let saved = store.save(cfg, secrets).unwrap();
        let manager = Arc::new(ConnectionManager::new(DriverRegistry::new(), store.clone()));
        let ssh = Arc::new(SshTunnelManager::with_default_paths(dir));
        BackupContext {
            worktree: WorktreeKey::new(saved.id.clone(), db),
            store,
            manager,
            ssh,
            data_dir: dir.join("data"),
            progress: BackupProgress::new(),
            cancel: Arc::new(AtomicBool::new(false)),
            connection: saved,
        }
    }

    #[tokio::test]
    async fn restore_rejects_read_only_connection() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = ConnectionConfig::new("ro", EngineKind::Postgres, EnvTag::Prod);
        cfg.access_mode = AccessMode::ReadOnly;
        let sql = dir.path().join("in.sql");
        std::fs::write(&sql, "SELECT 1;\n").unwrap();

        let ctx = test_ctx(dir.path(), cfg, ResolvedSecrets::default(), "app");
        let err = run_restore(ctx, sql, RestoreOptions::default())
            .await
            .unwrap_err();
        assert_eq!(err, BackupError::ReadOnlyConnection);
    }

    #[tokio::test]
    async fn restore_reads_prod_and_settings_from_the_store() {
        for engine in [EngineKind::Postgres, EngineKind::Sqlite, EngineKind::Redis] {
            for (env_tag, host, says) in [
                (EnvTag::Prod, None, "now Prod"),
                (EnvTag::Local, Some("other"), "settings have changed"),
            ] {
                let dir = tempfile::tempdir().unwrap();
                let cfg = ConnectionConfig::new("c", engine, EnvTag::Local);
                let ctx = test_ctx(dir.path(), cfg, ResolvedSecrets::default(), "app");
                let mut now = ctx.connection.clone();
                now.env_tag = env_tag;
                now.host = host.map(String::from).or(now.host);
                ctx.store.save(now, ResolvedSecrets::default()).unwrap();
                let err = run_restore(ctx, dir.path().join("in"), RestoreOptions::default())
                    .await
                    .unwrap_err();
                assert!(err.to_string().contains(says), "{engine:?}: {err}");
            }
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn mock_pg_cli_verifies_gzip_env_broken_pipe_stderr_and_cancel() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let make_script = |name: &str, body: &str| {
            let p = dir.path().join(name);
            std::fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
            p
        };

        // 1. Mock pg_dump verifies PGPASSWORD env delivery (never in args) + gzip output.
        let dump_bin = make_script(
            "mock_pg_dump",
            r#"
if [ "$1" = "--version" ]; then echo "pg_dump (PostgreSQL) 16.4"; exit 0; fi
echo "SELECT '$PGPASSWORD';"
"#,
        );
        let mut cfg = ConnectionConfig::new("pg", EngineKind::Postgres, EnvTag::Local);
        cfg.host = Some("127.0.0.1".into());
        let secrets = ResolvedSecrets {
            password: Some("super-secret-pg-pw".into()),
            ..Default::default()
        };
        let out_gz = dir.path().join("dump.sql.gz");
        let mut opts = BackupOptions::default_for(EngineKind::Postgres);
        opts.format = BackupFormat::SqlGzip;
        opts.custom_tool_path = Some(dump_bin);

        let ctx = test_ctx(dir.path(), cfg.clone(), secrets.clone(), "app");
        let sum = run_backup(ctx, out_gz.clone(), opts).await.unwrap();
        assert!(sum.bytes_written > 0);
        let mut decoded = String::new();
        GzDecoder::new(File::open(&out_gz).unwrap())
            .read_to_string(&mut decoded)
            .unwrap();
        assert!(decoded.contains("super-secret-pg-pw"));

        // 2. Mock psql failing immediately on large stdin must surface stderr, NOT BrokenPipe!
        let fail_bin = make_script(
            "mock_psql_fail",
            r#"
if [ "$1" = "--version" ]; then echo "psql (PostgreSQL) 16.4"; exit 0; fi
echo "FATAL: password authentication failed" >&2
exit 2
"#,
        );
        let big_sql = dir.path().join("big.sql");
        std::fs::write(&big_sql, "SELECT 1;\n".repeat(50_000)).unwrap();
        let ctx2 = test_ctx(dir.path(), cfg.clone(), secrets.clone(), "app");
        let err = run_restore(
            ctx2,
            big_sql,
            RestoreOptions {
                custom_tool_path: Some(fail_bin),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
        match err {
            BackupError::ProcessFailed {
                exit_code: Some(2),
                stderr_tail,
            } => assert!(stderr_tail.contains("password authentication failed"), "{stderr_tail}"),
            other => panic!("expected ProcessFailed with stderr, got {other:?}"),
        }

        // 3. Cancel kills slow mock pg_dump and cleans up partial file.
        let slow_bin = make_script(
            "mock_pg_slow",
            r#"
if [ "$1" = "--version" ]; then echo "pg_dump (PostgreSQL) 16.4"; exit 0; fi
echo "partial"
exec sleep 30
"#,
        );
        let cancelled_out = dir.path().join("cancelled.sql");
        let ctx3 = test_ctx(dir.path(), cfg, secrets, "app");
        let cancel_trigger = ctx3.cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(120)).await;
            cancel_trigger.store(true, Ordering::Relaxed);
        });
        let mut opts3 = BackupOptions::default_for(EngineKind::Postgres);
        opts3.format = BackupFormat::SqlPlain;
        opts3.custom_tool_path = Some(slow_bin);
        let err3 = run_backup(ctx3, cancelled_out.clone(), opts3)
            .await
            .unwrap_err();
        assert_eq!(err3, BackupError::Cancelled);
        assert!(!cancelled_out.exists());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn mock_mongo_archive_gzip_streams_raw_without_double_gzipping() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let make_script = |name: &str, body: &str| {
            let p = dir.path().join(name);
            std::fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
            p
        };

        // Build a real single-gzipped synthetic MongoDB archive payload.
        let mut raw_archive = Vec::new();
        raw_archive.extend_from_slice(&0x6de2_9981u32.to_le_bytes());
        let make_doc = |k: &str, v: &str| {
            let mut body = vec![0x02];
            body.extend_from_slice(k.as_bytes());
            body.push(0x00);
            body.extend_from_slice(&((v.len() + 1) as i32).to_le_bytes());
            body.extend_from_slice(v.as_bytes());
            body.push(0x00);
            let total = (4 + body.len() + 1) as i32;
            let mut d = Vec::with_capacity(total as usize);
            d.extend_from_slice(&total.to_le_bytes());
            d.extend_from_slice(&body);
            d.push(0x00);
            d
        };
        raw_archive.extend_from_slice(&make_doc("version", "0.1"));
        raw_archive.extend_from_slice(&make_doc("db", "prod"));
        raw_archive.extend_from_slice(&0xFFFF_FFFFu32.to_le_bytes());

        let fixture_gz = dir.path().join("fixture.archive.gz");
        {
            let mut enc = GzEncoder::new(File::create(&fixture_gz).unwrap(), Compression::default());
            enc.write_all(&raw_archive).unwrap();
            enc.finish().unwrap();
        }
        let expected_gz_bytes = std::fs::read(&fixture_gz).unwrap();

        // Mock mongodump: emits already-gzipped bytes on stdout (just like `mongodump --archive --gzip`).
        let mock_dump = make_script(
            "mock_mongodump",
            &format!(
                "if [ \"$1\" = \"--version\" ]; then echo \"mongodump 100.9.4\"; exit 0; fi\ncat \"{}\"",
                fixture_gz.display()
            ),
        );

        let mut cfg = ConnectionConfig::new("mongo", EngineKind::MongoDb, EnvTag::Local);
        cfg.host = Some("127.0.0.1".into());
        cfg.tls.enabled = false;
        let out_gz = dir.path().join("out.archive.gz");
        let mut opts = BackupOptions::default_for(EngineKind::MongoDb);
        opts.format = BackupFormat::MongoArchiveGzip;
        opts.custom_tool_path = Some(mock_dump);

        let ctx = test_ctx(dir.path(), cfg.clone(), ResolvedSecrets::default(), "prod");
        let sum = run_backup(ctx, out_gz.clone(), opts).await.unwrap();
        assert_eq!(sum.bytes_written as usize, expected_gz_bytes.len());
        // Output must be byte-for-byte identical (single gzip, NOT double-gzipped).
        assert_eq!(std::fs::read(&out_gz).unwrap(), expected_gz_bytes);

        // Mock mongorestore: captures raw stdin to a file so we verify raw gzip bytes are piped directly.
        let captured_stdin = dir.path().join("captured_stdin.bin");
        let mock_restore = make_script(
            "mock_mongorestore",
            &format!(
                "if [ \"$1\" = \"--version\" ]; then echo \"mongorestore 100.9.4\"; exit 0; fi\ncat > \"{}\"",
                captured_stdin.display()
            ),
        );
        let ctx2 = test_ctx(dir.path(), cfg, ResolvedSecrets::default(), "staging");
        let restore_sum = run_restore(
            ctx2,
            out_gz,
            RestoreOptions {
                custom_tool_path: Some(mock_restore),
                source_database: Some("prod".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(restore_sum.bytes_read as usize, expected_gz_bytes.len());
        assert_eq!(std::fs::read(&captured_stdin).unwrap(), expected_gz_bytes);
    }

    #[test]
    fn secret_redactions_include_percent_encoded_password() {
        let secrets = ResolvedSecrets {
            password: Some("p@ss:w#rd!".into()),
            ..Default::default()
        };
        let redacted = secret_redactions(&secrets);
        let encoded = utf8_percent_encode("p@ss:w#rd!", NON_ALPHANUMERIC).to_string();
        assert!(redacted.contains(&"p@ss:w#rd!".to_string()));
        assert!(redacted.contains(&encoded));
        // Longest-first order so percent-encoded form precedes shorter raw form
        assert_eq!(redacted[0], encoded);
    }
}
