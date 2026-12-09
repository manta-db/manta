//! Blocking NDJSON client for the bridge's local IPC endpoint (Unix socket or Windows Named Pipe).

use std::io::{BufRead, BufReader, Read, Write};

use manta_core::ipc::{BridgeMethod, BridgeRequest, BridgeResponse};

/// Sends one request and reads one response line.
pub fn call(socket: &str, token: &str, method: BridgeMethod) -> Result<BridgeResponse, String> {
    call_with_client(socket, token, None, method)
}

/// Sends one request with an optional `client_name` (e.g. MCP `clientInfo.name`) and reads one
/// response line.
pub fn call_with_client(
    socket: &str,
    token: &str,
    client_name: Option<&str>,
    method: BridgeMethod,
) -> Result<BridgeResponse, String> {
    let stream = connect_stream(socket)?;
    exchange(stream, token, client_name, method)
}

/// Like `call`, but bounds socket reads and writes to `timeout` (hooks must never hang an agent).
/// shortcut: Windows named pipes get no timeout, add one if hooks run there.
pub fn call_with_timeout(
    socket: &str,
    token: &str,
    timeout: std::time::Duration,
    method: BridgeMethod,
) -> Result<BridgeResponse, String> {
    let stream = connect_stream(socket)?;
    #[cfg(unix)]
    {
        stream
            .set_read_timeout(Some(timeout))
            .and_then(|()| stream.set_write_timeout(Some(timeout)))
            .map_err(|e| format!("cannot set timeout: {e}"))?;
    }
    #[cfg(not(unix))]
    let _ = timeout;
    exchange(stream, token, None, method)
}

#[cfg(unix)]
fn connect_stream(socket: &str) -> Result<std::os::unix::net::UnixStream, String> {
    std::os::unix::net::UnixStream::connect(socket)
        .map_err(|e| format!("cannot connect to {socket}: {e}"))
}

#[cfg(windows)]
fn connect_stream(socket: &str) -> Result<std::fs::File, String> {
    use std::path::Path;
    use std::time::Duration;

    let endpoint = manta_core::ipc::resolve_bridge_endpoint(Path::new(socket));
    const ERROR_PIPE_BUSY: i32 = 231;
    for attempt in 0..50 {
        match std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&endpoint)
        {
            Ok(file) => return Ok(file),
            Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY) && attempt < 49 => {
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(e) => return Err(format!("cannot connect to {endpoint}: {e}")),
        }
    }
    Err(format!("cannot connect to {endpoint}: pipe busy"))
}

fn exchange<S: Read + Write>(
    mut stream: S,
    token: &str,
    client_name: Option<&str>,
    method: BridgeMethod,
) -> Result<BridgeResponse, String> {
    let req = BridgeRequest {
        id: "1".into(),
        token: token.into(),
        client_name: client_name.map(str::to_string),
        method,
    };
    let mut line = serde_json::to_string(&req).map_err(|e| e.to_string())?;
    line.push('\n');
    stream
        .write_all(line.as_bytes())
        .map_err(|e| format!("send failed: {e}"))?;
    stream
        .flush()
        .map_err(|e| format!("flush failed: {e}"))?;
    let mut resp = String::new();
    let n = BufReader::new(stream)
        .read_line(&mut resp)
        .map_err(|e| format!("read failed: {e}"))?;
    if n == 0 {
        return Err("bridge closed the connection without a response".into());
    }
    serde_json::from_str(&resp).map_err(|e| format!("invalid response from bridge: {e}"))
}
