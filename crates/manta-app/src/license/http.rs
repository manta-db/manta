//! HTTP client for license activation, validation, and deactivation over system `curl`.

use crate::i18n::tr;
use crate::trf;
use std::io::Write;
use std::process::Stdio;

use serde::{Deserialize, Serialize};

use super::{ActiveLicense, MANAGE_URL, verify_lease_with};
use crate::update::fetch::{command, system_tool};
use crate::update::version::VERSION;

const DEFAULT_API_BASE: &str = "https://billing.mantadb.dev";
const ACTIVATE_TIMEOUT_SECS: u32 = 15;
const VALIDATE_TIMEOUT_SECS: u32 = 10;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ActivateError {
    LimitReached {
        message: String,
        active_devices: u32,
        max_devices: u32,
        manage_url: String,
    },
    Rejected(String),
    Network(String),
}

#[derive(Clone, Debug, PartialEq)]
pub enum ValidateOutcome {
    Active {
        lease_token: String,
        lease: ActiveLicense,
    },
    RevokedOrDeactivated(String),
    TransientError(String),
}

#[derive(Serialize)]
struct ActivateRequest<'a> {
    key: &'a str,
    device_id: &'a str,
    device_name: &'a str,
    os: &'a str,
    app_version: &'a str,
}

#[derive(Serialize)]
struct ValidateRequest<'a> {
    key: &'a str,
    activation_id: &'a str,
    device_id: &'a str,
    device_name: &'a str,
    app_version: &'a str,
}

#[derive(Serialize)]
struct DeactivateRequest<'a> {
    key: &'a str,
    activation_id: &'a str,
    device_id: &'a str,
}

#[derive(Deserialize)]
struct LeaseResponse {
    status: String,
    lease: String,
}

#[derive(Deserialize)]
struct DeactivateResponse {
    status: String,
}

#[derive(Deserialize)]
struct ApiErrorBody {
    error: Option<String>,
    message: Option<String>,
    active_devices: Option<u32>,
    max_devices: Option<u32>,
    manage_url: Option<String>,
}

enum LeaseErrorKind {
    Response(String),
    Lease(String),
}

pub fn api_base() -> String {
    #[cfg(debug_assertions)]
    let runtime = std::env::var("MANTA_LICENSE_API_URL").ok();
    #[cfg(not(debug_assertions))]
    let runtime: Option<String> = None;
    resolve_api_base(runtime.as_deref(), option_env!("MANTA_LICENSE_API_URL"))
}

fn resolve_api_base(runtime_env: Option<&str>, compile_env: Option<&str>) -> String {
    for candidate in [runtime_env, compile_env].into_iter().flatten() {
        let trimmed = candidate.trim().trim_end_matches('/');
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    DEFAULT_API_BASE.to_string()
}

fn host(url: &str) -> &str {
    url.strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .unwrap_or(url)
        .split('/')
        .next()
        .unwrap_or(url)
}

fn non_empty(s: Option<String>) -> Option<String> {
    s.map(|v| v.trim().to_string()).filter(|v| !v.is_empty())
}

fn json_error_message(body: &[u8]) -> Option<String> {
    serde_json::from_slice::<ApiErrorBody>(body)
        .ok()
        .and_then(|e| non_empty(e.message))
}

fn post_json<T: Serialize>(
    base_url: &str,
    path: &str,
    body: &T,
    timeout_secs: u32,
) -> Result<(u16, Vec<u8>), String> {
    let url = format!("{}{}", base_url.trim().trim_end_matches('/'), path);
    if !url.starts_with("https://") && !url.starts_with("http://") {
        return Err(trf!("{host}: invalid license server URL", host = host(&url)));
    }
    let payload =
        serde_json::to_vec(body).map_err(|e| trf!("failed to encode license request: {err}", err = e))?;
    let timeout = timeout_secs.to_string();
    let user_agent = format!("Manta/{VERSION}");

    // Pass JSON over stdin so license keys never appear in process command-line arguments.
    let mut child = command(system_tool("curl"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .args([
            "-sS",
            "--max-time",
            &timeout,
            "-X",
            "POST",
            "-H",
            "Content-Type: application/json",
            "-A",
            &user_agent,
            "--data-binary",
            "@-",
            "-w",
            "\n%{http_code}",
            &url,
        ])
        .spawn()
        .map_err(|e| format!("{}: {e}", host(&url)))?;

    let mut write_err = None;
    if let Some(mut stdin) = child.stdin.take()
        && let Err(e) = stdin.write_all(&payload).and_then(|()| stdin.flush())
    {
        write_err = Some(e);
    }

    let out = child
        .wait_with_output()
        .map_err(|e| format!("{}: {e}", host(&url)))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let detail = stderr.trim();
        if detail.is_empty() {
            return Err(trf!("{host}: request failed ({status})", host = host(&url), status = out.status));
        }
        return Err(format!("{}: {detail}", host(&url)));
    }
    if let Some(e) = write_err {
        return Err(trf!("{host}: failed to send request body: {err}", host = host(&url), err = e));
    }

    let Some(split_at) = out.stdout.iter().rposition(|&b| b == b'\n') else {
        return Err(trf!("{host}: unexpected response from curl", host = host(&url)));
    };
    let body_bytes = out.stdout[..split_at].to_vec();
    let code_str = std::str::from_utf8(&out.stdout[split_at + 1..])
        .map(str::trim)
        .map_err(|_| trf!("{host}: invalid HTTP status from curl", host = host(&url)))?;
    let status: u16 = code_str
        .parse()
        .ok()
        .filter(|c| (100..=599).contains(c))
        .ok_or_else(|| trf!("{host}: invalid HTTP status from curl", host = host(&url)))?;
    Ok((status, body_bytes))
}

fn parse_verified_lease(
    public_key: &[u8; 32],
    device_id: &str,
    body: &[u8],
) -> Result<(String, ActiveLicense), LeaseErrorKind> {
    let resp: LeaseResponse = serde_json::from_slice(body)
        .map_err(|_| LeaseErrorKind::Response(tr("Unexpected response from license server.").into()))?;
    if resp.status != "active" {
        return Err(LeaseErrorKind::Response(
            tr("Unexpected response from license server.").into(),
        ));
    }
    let lease = verify_lease_with(public_key, &resp.lease)
        .map_err(|e| LeaseErrorKind::Lease(trf!("Invalid activation lease from server: {err}", err = e)))?;
    if lease.device_id != device_id {
        return Err(LeaseErrorKind::Lease(
            tr("License server returned an activation lease for a different device.").into(),
        ));
    }
    Ok((resp.lease, lease))
}

pub fn request_activate(
    base_url: &str,
    public_key: &[u8; 32],
    key: &str,
    device_id: &str,
    device_name: &str,
    os: &str,
) -> Result<(String, ActiveLicense), ActivateError> {
    let req = ActivateRequest {
        key,
        device_id,
        device_name,
        os,
        app_version: VERSION,
    };
    let (status, body) = post_json(base_url, "/v1/activate", &req, ACTIVATE_TIMEOUT_SECS)
        .map_err(ActivateError::Network)?;

    if status == 200 {
        return parse_verified_lease(public_key, device_id, &body).map_err(|e| match e {
            LeaseErrorKind::Response(msg) => ActivateError::Network(msg),
            LeaseErrorKind::Lease(msg) => ActivateError::Rejected(msg),
        });
    }

    let Ok(err) = serde_json::from_slice::<ApiErrorBody>(&body) else {
        return Err(ActivateError::Network(trf!("License server returned HTTP {status}.", status = status)));
    };
    match (status, err.error.as_deref()) {
        (403, Some("device_limit_reached")) => Err(ActivateError::LimitReached {
            message: non_empty(err.message)
                .unwrap_or_else(|| tr("This license has reached its device limit.").into()),
            active_devices: err.active_devices.unwrap_or(0),
            max_devices: err.max_devices.unwrap_or(0),
            manage_url: non_empty(err.manage_url)
                .filter(|u| {
                    u.starts_with("https://")
                        || (cfg!(debug_assertions) && u.starts_with("http://"))
                })
                .unwrap_or_else(|| MANAGE_URL.to_string()),
        }),
        (403, Some("revoked")) => Err(ActivateError::Rejected(
            non_empty(err.message).unwrap_or_else(|| tr("This license key has been revoked.").into()),
        )),
        (400, Some("invalid_key")) => Err(ActivateError::Rejected(
            non_empty(err.message).unwrap_or_else(|| tr("This license key is invalid.").into()),
        )),
        (400, Some("invalid_request")) => Err(ActivateError::Rejected(
            non_empty(err.message).unwrap_or_else(|| tr("Invalid activation request.").into()),
        )),
        _ => Err(ActivateError::Network(
            non_empty(err.message)
                .unwrap_or_else(|| trf!("License server returned HTTP {status}.", status = status)),
        )),
    }
}

pub fn request_validate(
    base_url: &str,
    public_key: &[u8; 32],
    key: &str,
    activation_id: &str,
    device_id: &str,
    device_name: &str,
) -> ValidateOutcome {
    let req = ValidateRequest {
        key,
        activation_id,
        device_id,
        device_name,
        app_version: VERSION,
    };
    let (status, body) = match post_json(base_url, "/v1/validate", &req, VALIDATE_TIMEOUT_SECS) {
        Ok(res) => res,
        Err(e) => return ValidateOutcome::TransientError(e),
    };

    if status == 200 {
        return match parse_verified_lease(public_key, device_id, &body) {
            Ok((lease_token, lease)) => ValidateOutcome::Active { lease_token, lease },
            Err(LeaseErrorKind::Response(msg) | LeaseErrorKind::Lease(msg)) => {
                ValidateOutcome::TransientError(msg)
            }
        };
    }

    // Only explicit JSON 403 revoked or 410 deactivated may downgrade Pro; HTML captive portals stay transient.
    if status == 403 || status == 410 {
        if let Ok(err) = serde_json::from_slice::<ApiErrorBody>(&body)
            && matches!(err.error.as_deref(), Some("deactivated" | "revoked"))
        {
            let fallback = if err.error.as_deref() == Some("deactivated") {
                super::DEVICE_REMOVED
            } else {
                super::KEY_REVOKED
            };
            return ValidateOutcome::RevokedOrDeactivated(
                non_empty(err.message).unwrap_or_else(|| fallback.to_string()),
            );
        }
    }

    let detail = json_error_message(&body)
        .unwrap_or_else(|| trf!("License validation failed (HTTP {status}).", status = status));
    ValidateOutcome::TransientError(detail)
}

pub fn request_deactivate(
    base_url: &str,
    key: &str,
    activation_id: &str,
    device_id: &str,
) -> Result<(), String> {
    let req = DeactivateRequest {
        key,
        activation_id,
        device_id,
    };
    let (status, body) = post_json(base_url, "/v1/deactivate", &req, ACTIVATE_TIMEOUT_SECS)?;
    if status == 200 {
        let resp: DeactivateResponse = serde_json::from_slice(&body)
            .map_err(|_| tr("Unexpected response from license server.").to_string())?;
        if resp.status == "deactivated" {
            return Ok(());
        }
        return Err(tr("Unexpected response from license server.").to_string());
    }
    let detail =
        json_error_message(&body).unwrap_or_else(|| trf!("License server returned HTTP {status}.", status = status));
    Err(detail)
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    use tokio::net::{TcpListener, TcpStream};
    use tokio::sync::oneshot;

    use super::*;
    use crate::license::{ActivationLeasePayload, generate_keypair, sign_lease};

    #[derive(Clone, Debug)]
    struct CapturedRequest {
        method: String,
        path: String,
        headers: HashMap<String, String>,
        body: Vec<u8>,
    }

    #[derive(Clone)]
    struct MockReply {
        status: u16,
        reason: &'static str,
        content_type: &'static str,
        body: String,
    }

    impl MockReply {
        fn json(status: u16, body: impl Into<String>) -> Self {
            Self {
                status,
                reason: reason_phrase(status),
                content_type: "application/json",
                body: body.into(),
            }
        }

        fn html(status: u16, body: impl Into<String>) -> Self {
            Self {
                status,
                reason: reason_phrase(status),
                content_type: "text/html; charset=utf-8",
                body: body.into(),
            }
        }
    }

    fn reason_phrase(status: u16) -> &'static str {
        match status {
            200 => "OK",
            400 => "Bad Request",
            403 => "Forbidden",
            410 => "Gone",
            429 => "Too Many Requests",
            500 => "Internal Server Error",
            _ => "Status",
        }
    }

    struct MockServer {
        url: String,
        requests: Arc<Mutex<Vec<CapturedRequest>>>,
        shutdown: Option<oneshot::Sender<()>>,
        rt: Option<tokio::runtime::Runtime>,
    }

    impl MockServer {
        fn start(replies: Vec<MockReply>) -> Self {
            let rt = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(1)
                .enable_all()
                .build()
                .expect("build tokio runtime");
            let listener = rt
                .block_on(TcpListener::bind("127.0.0.1:0"))
                .expect("bind mock listener");
            let addr = listener.local_addr().expect("mock local addr");
            let requests = Arc::new(Mutex::new(Vec::new()));
            let req_log = Arc::clone(&requests);
            let queue = Arc::new(Mutex::new(std::collections::VecDeque::from(replies)));
            let (tx, mut rx) = oneshot::channel::<()>();

            rt.spawn(async move {
                loop {
                    tokio::select! {
                        _ = &mut rx => break,
                        accepted = listener.accept() => {
                            let Ok((stream, _)) = accepted else {
                                break;
                            };
                            let reply = queue.lock().unwrap().pop_front().unwrap_or_else(|| {
                                MockReply::json(500, r#"{"error":"no_mock_reply"}"#)
                            });
                            let req_log = Arc::clone(&req_log);
                            tokio::spawn(async move {
                                let _ = tokio::time::timeout(
                                    Duration::from_secs(5),
                                    handle_connection(stream, reply, req_log),
                                )
                                .await;
                            });
                        }
                    }
                }
            });

            Self {
                url: format!("http://{addr}"),
                requests,
                shutdown: Some(tx),
                rt: Some(rt),
            }
        }

        fn requests(&self) -> Vec<CapturedRequest> {
            self.requests.lock().unwrap().clone()
        }
    }

    impl Drop for MockServer {
        fn drop(&mut self) {
            if let Some(tx) = self.shutdown.take() {
                let _ = tx.send(());
            }
            if let Some(rt) = self.rt.take() {
                rt.shutdown_timeout(Duration::from_secs(2));
            }
        }
    }

    async fn handle_connection(
        stream: TcpStream,
        reply: MockReply,
        req_log: Arc<Mutex<Vec<CapturedRequest>>>,
    ) -> std::io::Result<()> {
        let mut reader = BufReader::new(stream);
        let mut request_line = String::new();
        if reader.read_line(&mut request_line).await? == 0 {
            return Ok(());
        }
        let mut parts = request_line.trim_end_matches(['\r', '\n']).split_whitespace();
        let method = parts.next().unwrap_or("").to_string();
        let path = parts.next().unwrap_or("").to_string();

        let mut headers = HashMap::new();
        loop {
            let mut line = String::new();
            if reader.read_line(&mut line).await? == 0 {
                break;
            }
            let trimmed = line.trim_end_matches(['\r', '\n']);
            if trimmed.is_empty() {
                break;
            }
            if let Some((name, val)) = trimmed.split_once(':') {
                headers.insert(name.trim().to_ascii_lowercase(), val.trim().to_string());
            }
        }

        if headers
            .get("expect")
            .is_some_and(|v| v.eq_ignore_ascii_case("100-continue"))
        {
            reader
                .get_mut()
                .write_all(b"HTTP/1.1 100 Continue\r\n\r\n")
                .await?;
            reader.get_mut().flush().await?;
        }

        let body = if headers
            .get("transfer-encoding")
            .is_some_and(|v| v.to_ascii_lowercase().contains("chunked"))
        {
            read_chunked_body(&mut reader).await?
        } else if let Some(len) = headers
            .get("content-length")
            .and_then(|v| v.parse::<usize>().ok())
        {
            let mut buf = vec![0u8; len];
            reader.read_exact(&mut buf).await?;
            buf
        } else {
            Vec::new()
        };

        req_log.lock().unwrap().push(CapturedRequest {
            method,
            path,
            headers,
            body,
        });

        let raw_resp = format!(
            "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            reply.status,
            reply.reason,
            reply.content_type,
            reply.body.len(),
            reply.body
        );
        let stream = reader.get_mut();
        stream.write_all(raw_resp.as_bytes()).await?;
        stream.flush().await?;
        stream.shutdown().await?;
        Ok(())
    }

    async fn read_chunked_body(reader: &mut BufReader<TcpStream>) -> std::io::Result<Vec<u8>> {
        let mut out = Vec::new();
        loop {
            let mut size_line = String::new();
            if reader.read_line(&mut size_line).await? == 0 {
                break;
            }
            let hex_part = size_line
                .trim_end_matches(['\r', '\n'])
                .split(';')
                .next()
                .unwrap_or("")
                .trim();
            let size = usize::from_str_radix(hex_part, 16).unwrap_or(0);
            if size == 0 {
                loop {
                    let mut trailer = String::new();
                    if reader.read_line(&mut trailer).await? == 0 {
                        break;
                    }
                    if trailer == "\r\n" || trailer == "\n" {
                        break;
                    }
                }
                break;
            }
            let mut chunk = vec![0u8; size];
            reader.read_exact(&mut chunk).await?;
            out.extend_from_slice(&chunk);
            let mut crlf = [0u8; 2];
            reader.read_exact(&mut crlf).await?;
        }
        Ok(out)
    }

    fn closed_port_url() -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        format!("http://127.0.0.1:{port}")
    }

    fn sample_lease(sk: &[u8], device_id: &str) -> String {
        sign_lease(
            sk,
            &ActivationLeasePayload {
                v: 1,
                activation_id: "act_123".into(),
                email: "user@example.com".into(),
                device_id: device_id.into(),
                updates_until: "2027-12-11".into(),
                max_devices: 3,
                active_devices: 2,
                checked_at: 1_700_000_000,
            },
        )
        .unwrap()
    }

    #[test]
    fn resolve_api_base_applies_precedence_and_trims_slashes() {
        assert_eq!(resolve_api_base(None, None), "https://billing.mantadb.dev");
        assert_eq!(resolve_api_base(Some("  "), Some("")), "https://billing.mantadb.dev");
        assert_eq!(
            resolve_api_base(None, Some("https://compile.example.com///")),
            "https://compile.example.com"
        );
        assert_eq!(
            resolve_api_base(
                Some(" http://127.0.0.1:8787/ "),
                Some("https://compile.example.com")
            ),
            "http://127.0.0.1:8787"
        );
        assert!(!api_base().ends_with('/'));
    }

    #[test]
    fn request_activate_sends_json_over_stdin_and_verifies_lease() {
        let (sk, pk) = generate_keypair().unwrap();
        let dev_id = "a".repeat(64);
        let lease_token = sample_lease(&sk, &dev_id);
        let resp_body = serde_json::json!({
            "status": "active",
            "lease": lease_token,
            "active_devices": 2,
            "max_devices": 3,
        })
        .to_string();
        let server = MockServer::start(vec![MockReply::json(200, resp_body)]);

        let (got_token, got_lease) = request_activate(
            &server.url,
            &pk,
            "MANTA1-secret.key",
            &dev_id,
            "MacBook Pro",
            "macos",
        )
        .expect("activate should succeed");

        assert_eq!(got_token, lease_token);
        assert_eq!(got_lease.activation_id, "act_123");
        assert_eq!(got_lease.device_id, dev_id);
        assert_eq!(got_lease.active_devices, 2);
        assert_eq!(got_lease.max_devices, 3);

        let reqs = server.requests();
        assert_eq!(reqs.len(), 1);
        assert_eq!(reqs[0].method, "POST");
        assert_eq!(reqs[0].path, "/v1/activate");
        assert_eq!(
            reqs[0].headers.get("content-type").map(String::as_str),
            Some("application/json")
        );
        assert_eq!(
            reqs[0].headers.get("user-agent").map(String::as_str),
            Some(format!("Manta/{VERSION}").as_str())
        );
        let sent: serde_json::Value = serde_json::from_slice(&reqs[0].body).unwrap();
        assert_eq!(
            sent,
            serde_json::json!({
                "key": "MANTA1-secret.key",
                "device_id": dev_id,
                "device_name": "MacBook Pro",
                "os": "macos",
                "app_version": VERSION,
            })
        );
    }

    #[test]
    fn request_activate_rejects_bad_signature_or_wrong_device_id() {
        let (sk, pk) = generate_keypair().unwrap();
        let (_, wrong_pk) = generate_keypair().unwrap();
        let dev_id = "b".repeat(64);
        let other_dev = "c".repeat(64);

        let bad_sig_body = serde_json::json!({
            "status": "active",
            "lease": sample_lease(&sk, &dev_id),
        })
        .to_string();
        let wrong_dev_body = serde_json::json!({
            "status": "active",
            "lease": sample_lease(&sk, &other_dev),
        })
        .to_string();

        let server = MockServer::start(vec![
            MockReply::json(200, bad_sig_body),
            MockReply::json(200, wrong_dev_body),
        ]);

        let err1 = request_activate(&server.url, &wrong_pk, "MANTA1-k", &dev_id, "Box", "linux")
            .unwrap_err();
        assert!(matches!(err1, ActivateError::Rejected(_)));

        let err2 = request_activate(&server.url, &pk, "MANTA1-k", &dev_id, "Box", "linux")
            .unwrap_err();
        assert!(matches!(err2, ActivateError::Rejected(_)));
    }

    #[test]
    fn request_activate_maps_device_limit_reached() {
        let (_, pk) = generate_keypair().unwrap();
        let dev_id = "d".repeat(64);
        let body = serde_json::json!({
            "error": "device_limit_reached",
            "message": "This license is already active on 3 of 3 devices.",
            "active_devices": 3,
            "max_devices": 3,
            "manage_url": "https://billing.mantadb.dev/manage",
        })
        .to_string();
        let fallback_body = serde_json::json!({
            "error": "device_limit_reached",
            "message": "Limit hit",
            "active_devices": 3,
            "max_devices": 3,
        })
        .to_string();
        let server = MockServer::start(vec![
            MockReply::json(403, body),
            MockReply::json(403, fallback_body),
        ]);

        let err = request_activate(&server.url, &pk, "MANTA1-k", &dev_id, "PC", "windows")
            .unwrap_err();
        assert_eq!(
            err,
            ActivateError::LimitReached {
                message: "This license is already active on 3 of 3 devices.".into(),
                active_devices: 3,
                max_devices: 3,
                manage_url: "https://billing.mantadb.dev/manage".into(),
            }
        );

        let err_fallback = request_activate(&server.url, &pk, "MANTA1-k", &dev_id, "PC", "windows")
            .unwrap_err();
        assert_eq!(
            err_fallback,
            ActivateError::LimitReached {
                message: "Limit hit".into(),
                active_devices: 3,
                max_devices: 3,
                manage_url: MANAGE_URL.into(),
            }
        );
    }

    #[test]
    fn request_activate_rejects_unsafe_manage_url_schemes() {
        let (_, pk) = generate_keypair().unwrap();
        let dev_id = "d".repeat(64);
        let file_body = serde_json::json!({
            "error": "device_limit_reached",
            "message": "Limit hit",
            "active_devices": 3,
            "max_devices": 3,
            "manage_url": "file:///etc/passwd",
        })
        .to_string();
        let js_body = serde_json::json!({
            "error": "device_limit_reached",
            "message": "Limit hit",
            "active_devices": 3,
            "max_devices": 3,
            "manage_url": "javascript:alert(1)",
        })
        .to_string();
        let server = MockServer::start(vec![
            MockReply::json(403, file_body),
            MockReply::json(403, js_body),
        ]);

        for _ in 0..2 {
            let err = request_activate(&server.url, &pk, "MANTA1-k", &dev_id, "PC", "windows")
                .unwrap_err();
            assert_eq!(
                err,
                ActivateError::LimitReached {
                    message: "Limit hit".into(),
                    active_devices: 3,
                    max_devices: 3,
                    manage_url: MANAGE_URL.into(),
                }
            );
        }
    }

    #[test]
    fn request_activate_maps_revoked_and_invalid_key_to_rejected() {
        let (_, pk) = generate_keypair().unwrap();
        let dev_id = "e".repeat(64);
        let server = MockServer::start(vec![
            MockReply::json(
                403,
                r#"{"error":"revoked","message":"This license key has been revoked."}"#,
            ),
            MockReply::json(
                400,
                r#"{"error":"invalid_key","message":"This license key is invalid."}"#,
            ),
            MockReply::json(
                400,
                r#"{"error":"invalid_request","message":"Invalid request payload."}"#,
            ),
        ]);

        assert_eq!(
            request_activate(&server.url, &pk, "MANTA1-k", &dev_id, "PC", "windows"),
            Err(ActivateError::Rejected(
                "This license key has been revoked.".into()
            ))
        );
        assert_eq!(
            request_activate(&server.url, &pk, "MANTA1-bad", &dev_id, "PC", "windows"),
            Err(ActivateError::Rejected(
                "This license key is invalid.".into()
            ))
        );
        assert_eq!(
            request_activate(&server.url, &pk, "MANTA1-bad", &dev_id, "PC", "windows"),
            Err(ActivateError::Rejected(
                "Invalid request payload.".into()
            ))
        );
    }

    #[test]
    fn request_activate_maps_html_500_and_connection_error_to_network() {
        let (_, pk) = generate_keypair().unwrap();
        let dev_id = "f".repeat(64);
        let secret_key = "MANTA1-do-not-echo-secret";
        let server = MockServer::start(vec![
            MockReply::html(200, "<html>Captive Portal Login</html>"),
            MockReply::html(403, "<html>Captive Portal</html>"),
            MockReply::json(500, r#"{"error":"internal"}"#),
        ]);

        let err_200_html = request_activate(&server.url, &pk, secret_key, &dev_id, "PC", "windows")
            .unwrap_err();
        assert!(matches!(err_200_html, ActivateError::Network(_)));

        let err_html = request_activate(&server.url, &pk, secret_key, &dev_id, "PC", "windows")
            .unwrap_err();
        assert!(matches!(err_html, ActivateError::Network(_)));

        let err_500 = request_activate(&server.url, &pk, secret_key, &dev_id, "PC", "windows")
            .unwrap_err();
        assert!(matches!(err_500, ActivateError::Network(_)));

        let err_conn = request_activate(
            &closed_port_url(),
            &pk,
            secret_key,
            &dev_id,
            "PC",
            "windows",
        )
        .unwrap_err();
        match err_conn {
            ActivateError::Network(msg) => assert!(!msg.contains(secret_key)),
            other => panic!("expected Network, got {other:?}"),
        }
    }

    #[test]
    fn request_validate_handles_active_deactivated_and_revoked() {
        let (sk, pk) = generate_keypair().unwrap();
        let dev_id = "1".repeat(64);
        let lease_token = sample_lease(&sk, &dev_id);
        let server = MockServer::start(vec![
            MockReply::json(
                200,
                serde_json::json!({
                    "status": "active",
                    "lease": lease_token,
                    "active_devices": 2,
                    "max_devices": 3,
                })
                .to_string(),
            ),
            MockReply::json(
                410,
                r#"{"error":"deactivated","message":"This device was removed from your license."}"#,
            ),
            MockReply::json(
                403,
                r#"{"error":"revoked","message":"This license key has been revoked."}"#,
            ),
        ]);

        let active = request_validate(
            &server.url,
            &pk,
            "MANTA1-secret.key",
            "act_123",
            &dev_id,
            "Workstation",
        );
        match active {
            ValidateOutcome::Active {
                lease_token: got_tok,
                lease,
            } => {
                assert_eq!(got_tok, lease_token);
                assert_eq!(lease.activation_id, "act_123");
                assert_eq!(lease.device_id, dev_id);
            }
            other => panic!("expected Active, got {other:?}"),
        }

        assert_eq!(
            request_validate(
                &server.url,
                &pk,
                "MANTA1-secret.key",
                "act_123",
                &dev_id,
                "Workstation",
            ),
            ValidateOutcome::RevokedOrDeactivated(
                "This device was removed from your license.".into()
            )
        );
        assert_eq!(
            request_validate(
                &server.url,
                &pk,
                "MANTA1-secret.key",
                "act_123",
                &dev_id,
                "Workstation",
            ),
            ValidateOutcome::RevokedOrDeactivated("This license key has been revoked.".into())
        );

        let reqs = server.requests();
        assert_eq!(reqs[0].method, "POST");
        assert_eq!(reqs[0].path, "/v1/validate");
        let sent: serde_json::Value = serde_json::from_slice(&reqs[0].body).unwrap();
        assert_eq!(
            sent,
            serde_json::json!({
                "key": "MANTA1-secret.key",
                "activation_id": "act_123",
                "device_id": dev_id,
                "device_name": "Workstation",
                "app_version": VERSION,
            })
        );
    }

    #[test]
    fn request_validate_preserves_pro_on_captive_portal_html_and_transient_errors() {
        let (sk, pk) = generate_keypair().unwrap();
        let (_, wrong_pk) = generate_keypair().unwrap();
        let dev_id = "2".repeat(64);
        let secret_key = "MANTA1-super-secret";
        let server = MockServer::start(vec![
            MockReply::html(403, "<html>Captive Portal</html>"),
            MockReply::html(410, "<html>Proxy Gone</html>"),
            MockReply::json(403, r#"{"error":"proxy_blocked","message":"Blocked"}"#),
            MockReply::json(500, r#"{"error":"internal_error"}"#),
            MockReply::json(429, r#"{"error":"rate_limited","message":"Slow down"}"#),
            MockReply::json(
                200,
                serde_json::json!({
                    "status": "active",
                    "lease": sample_lease(&sk, &dev_id),
                })
                .to_string(),
            ),
            MockReply::json(
                200,
                serde_json::json!({
                    "status": "active",
                    "lease": sample_lease(&sk, &"3".repeat(64)),
                })
                .to_string(),
            ),
        ]);

        for _ in 0..5 {
            let outcome = request_validate(
                &server.url,
                &pk,
                secret_key,
                "act_123",
                &dev_id,
                "Workstation",
            );
            assert!(
                matches!(outcome, ValidateOutcome::TransientError(ref m) if !m.contains(secret_key)),
                "expected TransientError without key, got {outcome:?}"
            );
        }

        let bad_sig = request_validate(
            &server.url,
            &wrong_pk,
            secret_key,
            "act_123",
            &dev_id,
            "Workstation",
        );
        assert!(matches!(bad_sig, ValidateOutcome::TransientError(_)));

        let wrong_dev = request_validate(
            &server.url,
            &pk,
            secret_key,
            "act_123",
            &dev_id,
            "Workstation",
        );
        assert!(matches!(wrong_dev, ValidateOutcome::TransientError(_)));

        let conn_err = request_validate(
            &closed_port_url(),
            &pk,
            secret_key,
            "act_123",
            &dev_id,
            "Workstation",
        );
        match conn_err {
            ValidateOutcome::TransientError(msg) => assert!(!msg.contains(secret_key)),
            other => panic!("expected TransientError, got {other:?}"),
        }
    }

    #[test]
    fn request_deactivate_sends_json_and_handles_errors() {
        let dev_id = "4".repeat(64);
        let secret_key = "MANTA1-deactivate-secret";
        let server = MockServer::start(vec![
            MockReply::json(200, r#"{"status":"deactivated"}"#),
            MockReply::html(200, "<html>Captive Portal</html>"),
            MockReply::json(500, r#"{"error":"boom"}"#),
        ]);

        request_deactivate(&format!("{}/", server.url), secret_key, "act_123", &dev_id)
            .expect("200 deactivate should succeed");

        let reqs = server.requests();
        assert_eq!(reqs.len(), 1);
        assert_eq!(reqs[0].method, "POST");
        assert_eq!(reqs[0].path, "/v1/deactivate");
        let sent: serde_json::Value = serde_json::from_slice(&reqs[0].body).unwrap();
        assert_eq!(
            sent,
            serde_json::json!({
                "key": secret_key,
                "activation_id": "act_123",
                "device_id": dev_id,
            })
        );

        assert!(request_deactivate(&server.url, secret_key, "act_123", &dev_id).is_err());

        let err_500 = request_deactivate(&server.url, secret_key, "act_123", &dev_id).unwrap_err();
        assert!(!err_500.contains(secret_key));

        let err_conn =
            request_deactivate(&closed_port_url(), secret_key, "act_123", &dev_id).unwrap_err();
        assert!(!err_conn.contains(secret_key));
    }
}
