//! Unix domain socket transport: one NDJSON request per line, one response per line.

use std::os::unix::fs::PermissionsExt;
use std::sync::Arc;

use manta_core::ipc::{BridgeRequest, BridgeResponse};
use manta_core::{MantaError, Result};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::watch;
use tokio::task::{JoinHandle, JoinSet};

use crate::Shared;
use crate::router;

/// Binds the socket (replacing a stale file) and spawns the accept loop.
pub(crate) async fn serve(
    shared: Arc<Shared>,
    mut shutdown: watch::Receiver<bool>,
) -> Result<JoinHandle<()>> {
    let path = shared.config.socket_path.clone();
    if std::fs::symlink_metadata(&path).is_ok() {
        if UnixStream::connect(&path).await.is_ok() {
            return Err(MantaError::Connection("bridge already running".into()));
        }
        std::fs::remove_file(&path)?;
    }
    let listener = UnixListener::bind(&path)?;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;

    Ok(tokio::spawn(async move {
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
    }))
}

async fn handle_connection(shared: Arc<Shared>, stream: UnixStream) {
    let (read, mut write) = stream.into_split();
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
