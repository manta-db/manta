//! Blocking NDJSON client for the bridge's Unix socket.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;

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
    let mut stream =
        UnixStream::connect(socket).map_err(|e| format!("cannot connect to {socket}: {e}"))?;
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
    let mut resp = String::new();
    let n = BufReader::new(stream)
        .read_line(&mut resp)
        .map_err(|e| format!("read failed: {e}"))?;
    if n == 0 {
        return Err("bridge closed the connection without a response".into());
    }
    serde_json::from_str(&resp).map_err(|e| format!("invalid response from bridge: {e}"))
}
