//! Cross-platform local IPC transport: Unix domain sockets on Linux/macOS and owner-restricted
//! Named Pipes on Windows. One NDJSON request per line, one response per line.

use std::path::Path;
use std::sync::Arc;

use manta_core::ipc::{BridgeRequest, BridgeResponse};
use manta_core::Result;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::watch;
use tokio::task::{JoinHandle, JoinSet};

use crate::Shared;
use crate::router;

#[cfg(unix)]
pub type BridgeStream = tokio::net::UnixStream;

#[cfg(windows)]
pub type BridgeStream = tokio::net::windows::named_pipe::NamedPipeClient;

/// Connects an async client stream to the bridge endpoint for `socket_path`.
#[cfg(unix)]
pub async fn connect(socket_path: &Path) -> Result<BridgeStream> {
    tokio::net::UnixStream::connect(socket_path)
        .await
        .map_err(Into::into)
}

/// Connects an async client stream to the bridge Named Pipe for `socket_path`, retrying
/// `ERROR_PIPE_BUSY` (`231`) briefly under concurrent client bursts.
#[cfg(windows)]
pub async fn connect(socket_path: &Path) -> Result<BridgeStream> {
    use std::time::Duration;
    use tokio::net::windows::named_pipe::ClientOptions;

    let endpoint = manta_core::ipc::resolve_bridge_endpoint(socket_path);
    const ERROR_PIPE_BUSY: i32 = 231;
    for attempt in 0..50 {
        match ClientOptions::new().open(&endpoint) {
            Ok(client) => return Ok(client),
            Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY) && attempt < 49 => {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            Err(e) => return Err(e.into()),
        }
    }
    Err(manta_core::MantaError::Connection(format!(
        "bridge pipe busy: {endpoint}"
    )))
}

/// Binds the local socket/pipe and spawns the accept loop.
#[cfg(unix)]
pub(crate) async fn serve(
    shared: Arc<Shared>,
    mut shutdown: watch::Receiver<bool>,
) -> Result<(String, JoinHandle<()>)> {
    use std::os::unix::fs::PermissionsExt;
    use tokio::net::{UnixListener, UnixStream};

    let path = shared.config.socket_path.clone();
    if std::fs::symlink_metadata(&path).is_ok() {
        if UnixStream::connect(&path).await.is_ok() {
            return Err(manta_core::MantaError::Connection(
                "bridge already running".into(),
            ));
        }
        std::fs::remove_file(&path)?;
    }
    let listener = UnixListener::bind(&path)?;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
    let endpoint = path.to_string_lossy().into_owned();

    let handle = tokio::spawn(async move {
        let mut conns = JoinSet::new();
        loop {
            tokio::select! {
                _ = shutdown.changed() => break,
                accepted = listener.accept() => match accepted {
                    Ok((stream, _)) => {
                        conns.spawn(handle_connection(shared.clone(), stream));
                    }
                    Err(_) => tokio::time::sleep(std::time::Duration::from_millis(50)).await,
                },
                Some(_) = conns.join_next(), if !conns.is_empty() => {}
            }
        }
        conns.shutdown().await;
    });
    Ok((endpoint, handle))
}

#[cfg(windows)]
mod win_pipe {
    use std::ffi::c_void;
    use std::io;
    use std::ptr;

    use tokio::net::windows::named_pipe::{NamedPipeServer, PipeMode, ServerOptions};

    #[repr(C)]
    struct SecurityAttributes {
        n_length: u32,
        lp_security_descriptor: *mut c_void,
        b_inherit_handle: i32,
    }

    const SDDL_REVISION_1: u32 = 1;
    // Owner (current user) + Local SYSTEM full access; all other local users denied.
    const OWNER_ONLY_SDDL: &str = "D:P(A;;GA;;;OW)(A;;GA;;;SY)\0";

    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn ConvertStringSecurityDescriptorToSecurityDescriptorW(
            string_security_descriptor: *const u16,
            string_sd_revision: u32,
            security_descriptor: *mut *mut c_void,
            security_descriptor_size: *mut u32,
        ) -> i32;
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn LocalFree(hmem: *mut c_void) -> *mut c_void;
    }

    pub(super) fn create_server(pipe_name: &str, first: bool) -> io::Result<NamedPipeServer> {
        let sddl_wide: Vec<u16> = OWNER_ONLY_SDDL.encode_utf16().collect();
        let mut sd: *mut c_void = ptr::null_mut();
        let ok = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl_wide.as_ptr(),
                SDDL_REVISION_1,
                &mut sd,
                ptr::null_mut(),
            )
        };
        if ok == 0 || sd.is_null() {
            return Err(io::Error::last_os_error());
        }

        let mut sa = SecurityAttributes {
            n_length: std::mem::size_of::<SecurityAttributes>() as u32,
            lp_security_descriptor: sd,
            b_inherit_handle: 0,
        };
        let mut opts = ServerOptions::new();
        opts.pipe_mode(PipeMode::Byte)
            .reject_remote_clients(true)
            .first_pipe_instance(first);
        let result = unsafe {
            opts.create_with_security_attributes_raw(pipe_name, (&mut sa as *mut SecurityAttributes).cast())
        };
        unsafe {
            let _ = LocalFree(sd);
        }
        result
    }
}

/// Binds an owner-restricted Windows Named Pipe and spawns the accept loop.
#[cfg(windows)]
pub(crate) async fn serve(
    shared: Arc<Shared>,
    mut shutdown: watch::Receiver<bool>,
) -> Result<(String, JoinHandle<()>)> {
    let endpoint = manta_core::ipc::resolve_bridge_endpoint(&shared.config.socket_path);
    let mut server = match win_pipe::create_server(&endpoint, true) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            return Err(manta_core::MantaError::Connection(
                "bridge already running".into(),
            ));
        }
        Err(e) => return Err(e.into()),
    };

    let pipe_name = endpoint.clone();
    let handle = tokio::spawn(async move {
        let mut conns = JoinSet::new();
        loop {
            tokio::select! {
                _ = shutdown.changed() => break,
                res = server.connect() => match res {
                    Ok(()) => {
                        let connected = server;
                        match win_pipe::create_server(&pipe_name, false) {
                            Ok(next) => {
                                server = next;
                                conns.spawn(handle_connection(shared.clone(), connected));
                            }
                            Err(_) => {
                                conns.spawn(handle_connection(shared.clone(), connected));
                                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                                match win_pipe::create_server(&pipe_name, false) {
                                    Ok(next) => server = next,
                                    Err(_) => break,
                                }
                            }
                        }
                    }
                    Err(_) => {
                        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                        match win_pipe::create_server(&pipe_name, false) {
                            Ok(next) => server = next,
                            Err(_) => break,
                        }
                    }
                },
                Some(_) = conns.join_next(), if !conns.is_empty() => {}
            }
        }
        conns.shutdown().await;
    });
    Ok((endpoint, handle))
}

async fn handle_connection<S>(shared: Arc<Shared>, stream: S)
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let (read, mut write) = tokio::io::split(stream);
    let mut reader = BufReader::new(read);
    let mut line = String::new();
    loop {
        line.clear();
        match reader.read_line(&mut line).await {
            Ok(0) | Err(_) => return,
            Ok(_) => {}
        }
        if line.trim().is_empty() {
            continue;
        }
        let response = match serde_json::from_str::<BridgeRequest>(&line) {
            Ok(req) => {
                let work = router::handle(&shared, req);
                tokio::pin!(work);
                // Watch for EOF while the request is in flight; dropping `work` releases the
                // approval waiter guard but never cancels the approval itself.
                tokio::select! {
                    res = &mut work => res,
                    buf = reader.fill_buf() => match buf {
                        Ok([]) | Err(_) => return,
                        // Pipelined data: leave it buffered and just finish this request.
                        Ok(_) => work.await,
                    }
                }
            }
            Err(e) => BridgeResponse::failure("", "bad_request", format!("invalid request: {e}")),
        };
        let mut out = match serde_json::to_string(&response) {
            Ok(s) => s,
            Err(_) => return,
        };
        out.push('\n');
        if write.write_all(out.as_bytes()).await.is_err() {
            return;
        }
    }
}
