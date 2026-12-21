//! Shared pure-Rust HTTP client and async job polling primitives.
//!
//! Used by HTTP/REST and Cloud Data Warehouse drivers as well as browser OAuth/SSO.

use std::fmt;
use std::future::Future;
use std::net::{IpAddr, SocketAddr};
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, Instant};

use manta_core::connection::{ConnectionConfig, ResolvedSecrets};
use manta_core::error::{MantaError, Result};
use reqwest::header::HeaderMap;
use reqwest::{Client, RequestBuilder, StatusCode};

use crate::ssh::{ActiveTunnel, SshTunnelManager};

/// Default TCP/TLS connect timeout matching Manta's driver convention.
pub const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

/// Default hard cap on buffered HTTP response bodies (128 MiB).
pub const MAX_HTTP_RESPONSE_BYTES: usize = 128 * 1024 * 1024;

/// Maximum `Retry-After` delay honored before failing or proceeding.
pub const MAX_RETRY_AFTER: Duration = Duration::from_secs(10);

/// Default maximum number of transient `429`/`503` retries for idempotent calls.
pub const DEFAULT_MAX_RETRIES: usize = 3;

/// Default exponential backoff schedule for [`AsyncJobPoller`]:
/// 100 ms -> 250 ms -> 500 ms -> 1 s -> 2 s cap.
pub const DEFAULT_POLL_BACKOFF: [Duration; 5] = [
    Duration::from_millis(100),
    Duration::from_millis(250),
    Duration::from_millis(500),
    Duration::from_millis(1_000),
    Duration::from_millis(2_000),
];

/// Buffered HTTP response returned by [`MantaHttpClient::send_bounded`].
#[derive(Clone)]
pub struct HttpResponse {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: Vec<u8>,
}

impl fmt::Debug for HttpResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HttpResponse")
            .field("status", &self.status)
            .field("headers_len", &self.headers.len())
            .field("body_len", &self.body.len())
            .finish()
    }
}

impl HttpResponse {
    /// Returns `true` when the HTTP status code is in `200..300`.
    pub fn is_success(&self) -> bool {
        self.status.is_success()
    }

    /// Decodes the body as UTF-8 text.
    pub fn text(&self) -> Result<&str> {
        std::str::from_utf8(&self.body)
            .map_err(|e| MantaError::Driver(format!("HTTP response is not valid UTF-8: {e}")))
    }

    /// Decodes the body as lossy UTF-8 text.
    pub fn text_lossy(&self) -> std::borrow::Cow<'_, str> {
        String::from_utf8_lossy(&self.body)
    }

    /// Deserializes the response body as JSON.
    pub fn json<T: serde::de::DeserializeOwned>(&self) -> Result<T> {
        serde_json::from_slice(&self.body)
            .map_err(|e| MantaError::Driver(format!("failed to decode HTTP JSON response: {e}")))
    }
}

/// Pure-Rust `reqwest` + `rustls` (`ring`) HTTP client with SSH/SOCKS5/command tunnel support.
pub struct MantaHttpClient {
    client: Client,
    base_url: String,
    max_response_bytes: usize,
    max_retries: usize,
    tunnel_local_port: Option<u16>,
    _tunnel: Option<ActiveTunnel>,
}

impl fmt::Debug for MantaHttpClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MantaHttpClient")
            .field("base_url", &self.base_url)
            .field("max_response_bytes", &self.max_response_bytes)
            .field("max_retries", &self.max_retries)
            .field("tunneled", &self.tunnel_local_port.is_some())
            .finish()
    }
}

impl MantaHttpClient {
    /// Builds an HTTP client from Manta connection settings, opening any configured tunnel.
    pub async fn from_config(
        cfg: &ConnectionConfig,
        secrets: &ResolvedSecrets,
        remote_host: &str,
        remote_port: u16,
        ssh: Arc<SshTunnelManager>,
    ) -> Result<Self> {
        let host = remote_host.trim();
        if host.is_empty() {
            return Err(MantaError::Connection(
                "HTTP remote host cannot be empty".into(),
            ));
        }
        let tunnel = ssh
            .open_for_connection(cfg, secrets, host, remote_port)
            .await?;
        Self::from_config_with_tunnel(cfg, secrets, host, remote_port, tunnel)
    }

    /// Builds an HTTP client wrapping an already-opened optional [`ActiveTunnel`].
    pub fn from_config_with_tunnel(
        cfg: &ConnectionConfig,
        secrets: &ResolvedSecrets,
        remote_host: &str,
        remote_port: u16,
        tunnel: Option<ActiveTunnel>,
    ) -> Result<Self> {
        let tunnel_port = tunnel.as_ref().map(ActiveTunnel::local_port);
        Self::build_inner(cfg, secrets, remote_host, remote_port, tunnel, tunnel_port)
    }

    /// Builds an HTTP client overriding the TCP target to `127.0.0.1:<tunnel_port>` while
    /// keeping `remote_host` for TLS SNI and HTTP `Host`.
    pub fn from_config_with_tunnel_port(
        cfg: &ConnectionConfig,
        secrets: &ResolvedSecrets,
        remote_host: &str,
        remote_port: u16,
        tunnel_port: Option<u16>,
    ) -> Result<Self> {
        Self::build_inner(cfg, secrets, remote_host, remote_port, None, tunnel_port)
    }

    fn build_inner(
        cfg: &ConnectionConfig,
        secrets: &ResolvedSecrets,
        remote_host: &str,
        remote_port: u16,
        tunnel: Option<ActiveTunnel>,
        tunnel_port: Option<u16>,
    ) -> Result<Self> {
        let host = remote_host.trim();
        if host.is_empty() {
            return Err(MantaError::Connection(
                "HTTP remote host cannot be empty".into(),
            ));
        }

        let mut tls_cfg =
            crate::tls::build_rustls_config(&cfg.tls, secrets.tls_client_key_pem.as_deref())?;
        if tls_cfg.alpn_protocols.is_empty() {
            tls_cfg.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
        }

        let scheme = if cfg.tls.enabled { "https" } else { "http" };
        let host_for_url = format_host_for_url(host);
        let unbracketed_host = host.trim_start_matches('[').trim_end_matches(']');
        let is_ip_literal = unbracketed_host.parse::<IpAddr>().is_ok();

        let mut builder = Client::builder()
            .connect_timeout(DEFAULT_CONNECT_TIMEOUT)
            // Never auto-follow HTTP redirects so callers control origin policy and
            // credentials/headers are never forwarded to third-party Location targets.
            .redirect(reqwest::redirect::Policy::none())
            .use_preconfigured_tls(tls_cfg);

        let base_url = if let Some(local_port) = tunnel_port {
            // Prevent environment HTTP_PROXY/HTTPS_PROXY from intercepting tunneled traffic.
            builder = builder.no_proxy();
            if is_ip_literal {
                // hyper-util bypasses DNS resolvers for IP literals, so target the loopback
                // tunnel port directly when remote_host is a raw IP address.
                format!("{scheme}://127.0.0.1:{local_port}")
            } else {
                // Omit explicit :port in base_url so hyper-util keeps local_port from the DNS
                // override while preserving remote_host in TLS SNI and the HTTP Host header.
                builder = builder.resolve(
                    unbracketed_host,
                    SocketAddr::from(([127, 0, 0, 1], local_port)),
                );
                format!("{scheme}://{host_for_url}")
            }
        } else {
            format!(
                "{scheme}://{}",
                host_authority(&host_for_url, scheme, remote_port)
            )
        };

        let client = builder
            .build()
            .map_err(|e| MantaError::Connection(format!("failed to build HTTP client: {e}")))?;

        Ok(Self {
            client,
            base_url,
            max_response_bytes: MAX_HTTP_RESPONSE_BYTES,
            max_retries: DEFAULT_MAX_RETRIES,
            tunnel_local_port: tunnel_port,
            _tunnel: tunnel,
        })
    }

    /// Overrides the maximum buffered response body size in bytes.
    pub fn with_max_response_bytes(mut self, max_response_bytes: usize) -> Self {
        self.max_response_bytes = max_response_bytes;
        self
    }

    /// Overrides the maximum number of transient `429`/`503` retries for idempotent requests.
    pub fn with_max_retries(mut self, max_retries: usize) -> Self {
        self.max_retries = max_retries;
        self
    }

    /// Returns the underlying `reqwest::Client`.
    pub fn client(&self) -> &Client {
        &self.client
    }

    /// Returns the base URL (`scheme://host[:port]`) for building endpoint URLs.
    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    /// Joins `path` onto [`Self::base_url`].
    pub fn url(&self, path: &str) -> String {
        let base = self.base_url.trim_end_matches('/');
        let rel = path.trim_start_matches('/');
        if rel.is_empty() {
            base.to_string()
        } else {
            format!("{base}/{rel}")
        }
    }

    /// Returns the local loopback tunnel port when traffic is tunneled.
    pub fn tunnel_local_port(&self) -> Option<u16> {
        self.tunnel_local_port
    }

    /// Executes `req`, retrying up to `max_retries` times on `429`/`503` when `retry_idempotent`
    /// is `true` (honoring `Retry-After`, capped at 10 s), and enforcing the configured
    /// response body byte cap via streaming reads.
    pub async fn send_bounded(
        &self,
        req: RequestBuilder,
        retry_idempotent: bool,
    ) -> Result<HttpResponse> {
        let mut current = req;
        let mut attempt = 0usize;

        loop {
            let next_attempt_req = if retry_idempotent && attempt < self.max_retries {
                current.try_clone()
            } else {
                None
            };

            let resp = current.send().await.map_err(map_reqwest_error)?;
            let status = resp.status();

            if (status == StatusCode::TOO_MANY_REQUESTS || status == StatusCode::SERVICE_UNAVAILABLE)
                && let Some(retry_req) = next_attempt_req
            {
                let delay = parse_retry_after(resp.headers(), attempt);
                drop(resp);
                if !delay.is_zero() {
                    tokio::time::sleep(delay).await;
                }
                attempt += 1;
                current = retry_req;
                continue;
            }

            return self.read_bounded_response(resp).await;
        }
    }

    async fn read_bounded_response(&self, mut resp: reqwest::Response) -> Result<HttpResponse> {
        let status = resp.status();
        let headers = resp.headers().clone();

        if let Some(len) = resp.content_length()
            && len > self.max_response_bytes as u64
        {
            return Err(self.oversized_response_error());
        }

        let initial_cap = resp
            .content_length()
            .map(|n| usize::try_from(n).unwrap_or(usize::MAX))
            .unwrap_or(0)
            .min(self.max_response_bytes)
            .min(1024 * 1024);
        let mut body = Vec::with_capacity(initial_cap);

        while let Some(chunk) = resp.chunk().await.map_err(map_reqwest_error)? {
            let Some(new_len) = body.len().checked_add(chunk.len()) else {
                return Err(self.oversized_response_error());
            };
            if new_len > self.max_response_bytes {
                return Err(self.oversized_response_error());
            }
            body.extend_from_slice(&chunk);
        }

        Ok(HttpResponse {
            status,
            headers,
            body,
        })
    }

    fn oversized_response_error(&self) -> MantaError {
        MantaError::Driver(format!(
            "HTTP response exceeded {} byte safety limit",
            self.max_response_bytes
        ))
    }
}

fn format_host_for_url(host: &str) -> String {
    if host.contains(':') && !(host.starts_with('[') && host.ends_with(']')) {
        format!("[{host}]")
    } else {
        host.to_string()
    }
}

fn host_authority(host_for_url: &str, scheme: &str, port: u16) -> String {
    let is_default = (scheme == "https" && port == 443) || (scheme == "http" && port == 80);
    if is_default {
        host_for_url.to_string()
    } else {
        format!("{host_for_url}:{port}")
    }
}

fn parse_retry_after(headers: &HeaderMap, attempt: usize) -> Duration {
    if let Some(raw) = headers.get(reqwest::header::RETRY_AFTER)
        && let Ok(text) = raw.to_str()
        && let Ok(secs) = text.trim().parse::<u64>()
    {
        return Duration::from_secs(secs).min(MAX_RETRY_AFTER);
    }
    let shift = attempt.min(10) as u32;
    Duration::from_millis(100)
        .saturating_mul(1u32.checked_shl(shift).unwrap_or(u32::MAX))
        .min(MAX_RETRY_AFTER)
}

pub(crate) fn sanitize_reqwest_error(mut err: reqwest::Error) -> String {
    if let Some(url) = err.url_mut() {
        url.set_query(None);
        url.set_fragment(None);
        let _ = url.set_username("");
        let _ = url.set_password(None);
    }
    let mut msg = err.to_string();
    let mut source = std::error::Error::source(&err);
    while let Some(cause) = source {
        msg.push_str(": ");
        msg.push_str(&cause.to_string());
        source = cause.source();
    }
    msg
}

fn map_reqwest_error(err: reqwest::Error) -> MantaError {
    let is_conn = err.is_connect() || err.is_timeout() || err.is_request() || err.is_builder();
    let msg = sanitize_reqwest_error(err);
    if is_conn {
        MantaError::Connection(msg)
    } else {
        MantaError::Driver(msg)
    }
}

/// Boxed cancel future spawned by [`AsyncCancelGuard`] on unfinished drop.
pub type CancelFuture = Pin<Box<dyn Future<Output = ()> + Send>>;

/// Drop guard that spawns a best-effort server-side cancel future unless [`Self::finish`] is called.
pub struct AsyncCancelGuard {
    done: bool,
    on_cancel: Option<Box<dyn FnOnce() -> CancelFuture + Send>>,
}

impl fmt::Debug for AsyncCancelGuard {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AsyncCancelGuard")
            .field("done", &self.done)
            .finish()
    }
}

impl AsyncCancelGuard {
    /// Creates an armed guard that spawns `on_cancel()` on drop unless disarmed via [`Self::finish`].
    pub fn new<F, Fut>(on_cancel: F) -> Self
    where
        F: FnOnce() -> Fut + Send + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        Self {
            done: false,
            on_cancel: Some(Box::new(move || Box::pin(on_cancel()))),
        }
    }

    /// Creates a disarmed guard (useful before a remote job handle has been created).
    pub fn disarmed() -> Self {
        Self {
            done: true,
            on_cancel: None,
        }
    }

    /// Arms or re-arms the guard with a cancel callback.
    pub fn arm<F, Fut>(&mut self, on_cancel: F)
    where
        F: FnOnce() -> Fut + Send + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        self.done = false;
        self.on_cancel = Some(Box::new(move || Box::pin(on_cancel())));
    }

    /// Marks the job complete so dropping the guard will not run the cancel callback.
    pub fn finish(&mut self) {
        self.done = true;
        self.on_cancel = None;
    }

    /// Returns `true` if [`Self::finish`] has disarmed the guard.
    pub fn is_finished(&self) -> bool {
        self.done
    }
}

impl Drop for AsyncCancelGuard {
    fn drop(&mut self) {
        if self.done {
            return;
        }
        if let (Some(on_cancel), Ok(rt)) = (
            self.on_cancel.take(),
            tokio::runtime::Handle::try_current(),
        ) {
            rt.spawn(on_cancel());
        }
    }
}

/// Step outcome returned by [`AsyncJobPoller`] callbacks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PollOutcome<T> {
    /// Job is still executing; sleep for the next backoff step before polling again.
    Pending,
    /// Job is ready to advance immediately without sleeping (e.g., fetching the next result page).
    Continue,
    /// Job finished with `T`.
    Complete(T),
}

/// Exponential backoff state machine for polling and paginating async query jobs.
#[derive(Debug, Clone)]
pub struct AsyncJobPoller {
    schedule: Vec<Duration>,
    max_wait: Option<Duration>,
}

impl Default for AsyncJobPoller {
    fn default() -> Self {
        Self::new()
    }
}

impl AsyncJobPoller {
    /// Creates a poller with the standard `100 ms -> 250 ms -> 500 ms -> 1 s -> 2 s` schedule.
    pub fn new() -> Self {
        Self {
            schedule: DEFAULT_POLL_BACKOFF.to_vec(),
            max_wait: None,
        }
    }

    /// Overrides the backoff delay schedule.
    pub fn with_schedule(mut self, schedule: Vec<Duration>) -> Self {
        self.schedule = schedule;
        self
    }

    /// Sets an optional total wait limit across polling attempts.
    pub fn with_max_wait(mut self, max_wait: Duration) -> Self {
        self.max_wait = Some(max_wait);
        self
    }

    /// Returns the sleep duration for zero-based `pending_step`.
    pub fn delay_for_attempt(&self, pending_step: usize) -> Duration {
        if self.schedule.is_empty() {
            return Duration::ZERO;
        }
        self.schedule[pending_step.min(self.schedule.len() - 1)]
    }

    /// Polls `step` until [`PollOutcome::Complete`] or error, disarming `guard` on return.
    pub async fn poll<T, F, Fut>(&self, mut guard: AsyncCancelGuard, mut step: F) -> Result<T>
    where
        F: FnMut() -> Fut,
        Fut: Future<Output = Result<PollOutcome<T>>>,
    {
        let mut tracker = PollTracker::new(self);
        loop {
            if let Some(done) = tracker.advance(step().await, &mut guard).await? {
                return Ok(done);
            }
        }
    }

    /// Polls `step` with owned mutable `state` across iterations, disarming `guard` on return.
    pub async fn poll_with_state<S, T, F>(
        &self,
        mut state: S,
        mut guard: AsyncCancelGuard,
        mut step: F,
    ) -> Result<T>
    where
        F: for<'a> FnMut(
            &'a mut S,
        )
            -> Pin<Box<dyn Future<Output = Result<PollOutcome<T>>> + Send + 'a>>,
    {
        let mut tracker = PollTracker::new(self);
        loop {
            if let Some(done) = tracker.advance(step(&mut state).await, &mut guard).await? {
                return Ok(done);
            }
        }
    }
}

struct PollTracker<'a> {
    poller: &'a AsyncJobPoller,
    pending_step: usize,
    started: Instant,
}

impl<'a> PollTracker<'a> {
    fn new(poller: &'a AsyncJobPoller) -> Self {
        Self {
            poller,
            pending_step: 0,
            started: Instant::now(),
        }
    }

    async fn advance<T>(
        &mut self,
        outcome: Result<PollOutcome<T>>,
        guard: &mut AsyncCancelGuard,
    ) -> Result<Option<T>> {
        match outcome {
            Ok(PollOutcome::Complete(value)) => {
                guard.finish();
                Ok(Some(value))
            }
            Ok(PollOutcome::Continue) => {
                self.pending_step = 0;
                tokio::task::yield_now().await;
                Ok(None)
            }
            Ok(PollOutcome::Pending) => {
                let delay = self.poller.delay_for_attempt(self.pending_step);
                self.pending_step = self.pending_step.saturating_add(1);
                if let Some(max_wait) = self.poller.max_wait {
                    let elapsed = self.started.elapsed();
                    if elapsed >= max_wait {
                        // Keep guard armed so dropping it triggers remote job cancellation.
                        return Err(timeout_error(max_wait));
                    }
                    let sleep_for = delay.min(max_wait - elapsed);
                    if !sleep_for.is_zero() {
                        tokio::time::sleep(sleep_for).await;
                    }
                    if self.started.elapsed() >= max_wait {
                        return Err(timeout_error(max_wait));
                    }
                } else if !delay.is_zero() {
                    tokio::time::sleep(delay).await;
                }
                Ok(None)
            }
            Err(err) => {
                guard.finish();
                Err(err)
            }
        }
    }
}

fn timeout_error(max_wait: Duration) -> MantaError {
    if max_wait >= Duration::from_secs(1) {
        MantaError::Connection(format!("async query timed out after {}s", max_wait.as_secs()))
    } else {
        MantaError::Connection(format!(
            "async query timed out after {}ms",
            max_wait.as_millis()
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use manta_core::connection::{EngineKind, EnvTag, Socks5ProxyConfig};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    fn base_http_cfg(host: &str, port: u16, tls_enabled: bool) -> ConnectionConfig {
        let mut cfg = ConnectionConfig::new("http-test", EngineKind::ClickHouse, EnvTag::Local);
        cfg.host = Some(host.to_string());
        cfg.port = Some(port);
        cfg.tls.enabled = tls_enabled;
        cfg
    }

    async fn read_http_request(stream: &mut (impl AsyncReadExt + Unpin)) -> String {
        let mut buf = Vec::new();
        let mut tmp = [0u8; 2048];
        loop {
            let n = stream.read(&mut tmp).await.unwrap_or(0);
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&tmp[..n]);
            if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                break;
            }
        }
        String::from_utf8_lossy(&buf).into_owned()
    }

    #[tokio::test]
    async fn send_bounded_enforces_128mib_cap_and_retries_429_respecting_retry_after() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let retry_hits = Arc::new(AtomicUsize::new(0));
        let retry_hits_srv = retry_hits.clone();

        let srv = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let hits = retry_hits_srv.clone();
                tokio::spawn(async move {
                    let req = read_http_request(&mut sock).await;
                    let first_line = req.lines().next().unwrap_or("");
                    if first_line.starts_with("GET /retry ") {
                        let attempt = hits.fetch_add(1, Ordering::SeqCst);
                        if attempt == 0 {
                            let body = r#"{"error":"rate_limited"}"#;
                            let resp = format!(
                                "HTTP/1.1 429 Too Many Requests\r\nRetry-After: 0\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                                body.len()
                            );
                            let _ = sock.write_all(resp.as_bytes()).await;
                        } else {
                            let body = r#"{"ok":true}"#;
                            let resp = format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                                body.len()
                            );
                            let _ = sock.write_all(resp.as_bytes()).await;
                        }
                    } else if first_line.starts_with("GET /too-big ") {
                        let _ = sock
                            .write_all(
                                b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n",
                            )
                            .await;
                        let chunk = vec![b'x'; 512];
                        let header = format!("{:x}\r\n", chunk.len());
                        for _ in 0..8 {
                            if sock.write_all(header.as_bytes()).await.is_err()
                                || sock.write_all(&chunk).await.is_err()
                                || sock.write_all(b"\r\n").await.is_err()
                            {
                                break;
                            }
                        }
                        let _ = sock.write_all(b"0\r\n\r\n").await;
                    } else if first_line.starts_with("GET /declared-too-big ") {
                        let resp = "HTTP/1.1 200 OK\r\nContent-Length: 99999\r\nConnection: close\r\n\r\n";
                        let _ = sock.write_all(resp.as_bytes()).await;
                    }
                });
            }
        });

        let ssh = Arc::new(SshTunnelManager::new(
            Vec::new(),
            std::env::temp_dir().join("manta-http-test-kh"),
        ));
        let cfg = base_http_cfg("127.0.0.1", port, false);
        let client =
            MantaHttpClient::from_config(&cfg, &ResolvedSecrets::default(), "127.0.0.1", port, ssh)
                .await
                .unwrap()
                .with_max_response_bytes(1024);

        let ok_resp = client
            .send_bounded(client.client().get(client.url("/retry")), true)
            .await
            .unwrap();
        assert_eq!(ok_resp.status, StatusCode::OK);
        assert_eq!(retry_hits.load(Ordering::SeqCst), 2);
        let parsed: serde_json::Value = ok_resp.json().unwrap();
        assert_eq!(parsed["ok"], true);

        let err = client
            .send_bounded(client.client().get(client.url("/too-big")), true)
            .await
            .unwrap_err();
        assert!(
            matches!(err, MantaError::Driver(_) | MantaError::Connection(_)),
            "expected Driver or Connection error on oversized body, got {err:?}"
        );
        assert!(
            err.to_string().contains("1024") || err.to_string().contains("limit"),
            "unexpected error text: {err}"
        );

        let err2 = client
            .send_bounded(client.client().get(client.url("/declared-too-big")), true)
            .await
            .unwrap_err();
        assert!(matches!(err2, MantaError::Driver(_)), "{err2:?}");

        srv.abort();
    }

    #[tokio::test]
    async fn tunneled_https_preserves_remote_sni_and_host_header() {
        let dir = tempfile::tempdir().unwrap();
        let cert = rcgen::generate_simple_self_signed(vec!["analytics.example.test".to_string()])
            .unwrap();
        let ca_pem_path = dir.path().join("ca.pem");
        std::fs::write(&ca_pem_path, cert.cert.pem()).unwrap();

        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let cert_der = rustls::pki_types::CertificateDer::from(cert.cert.der().to_vec());
        let key_der = rustls::pki_types::PrivateKeyDer::Pkcs8(
            rustls::pki_types::PrivatePkcs8KeyDer::from(cert.key_pair.serialize_der()),
        );
        let server_cfg = rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![cert_der], key_der)
            .unwrap();
        let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(server_cfg));

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let tls_port = listener.local_addr().unwrap().port();
        let observed_sni = Arc::new(std::sync::Mutex::new(None::<String>));
        let observed_host = Arc::new(std::sync::Mutex::new(None::<String>));
        let sni_srv = observed_sni.clone();
        let host_srv = observed_host.clone();

        let srv = tokio::spawn(async move {
            loop {
                let Ok((tcp, _)) = listener.accept().await else {
                    break;
                };
                let acceptor = acceptor.clone();
                let sni_srv = sni_srv.clone();
                let host_srv = host_srv.clone();
                tokio::spawn(async move {
                    if let Ok(mut tls_stream) = acceptor.accept(tcp).await {
                        let sni = tls_stream.get_ref().1.server_name().map(str::to_string);
                        *sni_srv.lock().unwrap() = sni;
                        let req = read_http_request(&mut tls_stream).await;
                        let host_hdr = req.lines().find_map(|line| {
                            let (k, v) = line.split_once(':')?;
                            k.eq_ignore_ascii_case("host").then(|| v.trim().to_string())
                        });
                        *host_srv.lock().unwrap() = host_hdr;
                        let body = r#"{"tunneled":true}"#;
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        );
                        let _ = tls_stream.write_all(resp.as_bytes()).await;
                        let _ = tls_stream.shutdown().await;
                    }
                });
            }
        });

        let mut cfg = base_http_cfg("analytics.example.test", 8443, true);
        cfg.tls.ca_cert_path = Some(ca_pem_path);

        let client = MantaHttpClient::from_config_with_tunnel_port(
            &cfg,
            &ResolvedSecrets::default(),
            "analytics.example.test",
            8443,
            Some(tls_port),
        )
        .unwrap();

        let resp = client
            .send_bounded(client.client().get(client.url("/ping")), true)
            .await
            .unwrap();
        assert_eq!(resp.status, StatusCode::OK);
        let parsed: serde_json::Value = resp.json().unwrap();
        assert_eq!(parsed["tunneled"], true);
        assert_eq!(
            observed_sni.lock().unwrap().as_deref(),
            Some("analytics.example.test")
        );
        assert_eq!(
            observed_host.lock().unwrap().as_deref(),
            Some("analytics.example.test")
        );

        // Without the custom CA, strict TLS verification must reject the self-signed cert.
        let strict_cfg = base_http_cfg("analytics.example.test", 8443, true);
        let strict_client = MantaHttpClient::from_config_with_tunnel_port(
            &strict_cfg,
            &ResolvedSecrets::default(),
            "analytics.example.test",
            8443,
            Some(tls_port),
        )
        .unwrap();
        let tls_err = strict_client
            .send_bounded(strict_client.client().get(strict_client.url("/ping")), false)
            .await
            .unwrap_err();
        assert!(matches!(tls_err, MantaError::Connection(_)), "{tls_err:?}");

        srv.abort();
    }

    #[tokio::test]
    async fn tunneled_from_config_via_socks5_preserves_sni_and_host() {
        let dir = tempfile::tempdir().unwrap();
        let cert = rcgen::generate_simple_self_signed(vec!["analytics.example.test".to_string()])
            .unwrap();
        let ca_pem_path = dir.path().join("ca.pem");
        std::fs::write(&ca_pem_path, cert.cert.pem()).unwrap();

        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let cert_der = rustls::pki_types::CertificateDer::from(cert.cert.der().to_vec());
        let key_der = rustls::pki_types::PrivateKeyDer::Pkcs8(
            rustls::pki_types::PrivatePkcs8KeyDer::from(cert.key_pair.serialize_der()),
        );
        let server_cfg = rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![cert_der], key_der)
            .unwrap();
        let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(server_cfg));

        let tls_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let tls_port = tls_listener.local_addr().unwrap().port();
        let observed_sni = Arc::new(std::sync::Mutex::new(None::<String>));
        let sni_srv = observed_sni.clone();

        let tls_task = tokio::spawn(async move {
            loop {
                let Ok((tcp, _)) = tls_listener.accept().await else {
                    break;
                };
                let acceptor = acceptor.clone();
                let sni_srv = sni_srv.clone();
                tokio::spawn(async move {
                    if let Ok(mut tls_stream) = acceptor.accept(tcp).await {
                        *sni_srv.lock().unwrap() =
                            tls_stream.get_ref().1.server_name().map(str::to_string);
                        let _ = read_http_request(&mut tls_stream).await;
                        let body = r#"{"via":"socks5"}"#;
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        );
                        let _ = tls_stream.write_all(resp.as_bytes()).await;
                        let _ = tls_stream.shutdown().await;
                    }
                });
            }
        });

        let proxy = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy_port = proxy.local_addr().unwrap().port();
        let proxy_task = tokio::spawn(async move {
            loop {
                let Ok((mut client, _)) = proxy.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let mut greet = [0u8; 3];
                    if client.read_exact(&mut greet).await.is_err() {
                        return;
                    }
                    let _ = client.write_all(&[0x05, 0x00]).await;
                    let mut req_head = [0u8; 5];
                    if client.read_exact(&mut req_head).await.is_err() {
                        return;
                    }
                    let dlen = usize::from(req_head[4]);
                    let mut host_port = vec![0u8; dlen + 2];
                    if client.read_exact(&mut host_port).await.is_err() {
                        return;
                    }
                    if let Ok(mut remote) =
                        tokio::net::TcpStream::connect(("127.0.0.1", tls_port)).await
                    {
                        let _ = client
                            .write_all(&[0x05, 0x00, 0x00, 0x01, 127, 0, 0, 1, 0, 0])
                            .await;
                        let _ = tokio::io::copy_bidirectional(&mut client, &mut remote).await;
                    }
                });
            }
        });

        let mut cfg = base_http_cfg("analytics.example.test", 443, true);
        cfg.tls.ca_cert_path = Some(ca_pem_path);
        cfg.socks5_proxy = Some(Socks5ProxyConfig {
            host: "127.0.0.1".into(),
            port: proxy_port,
            username: None,
        });
        let ssh = Arc::new(SshTunnelManager::new(
            Vec::new(),
            dir.path().join("known_hosts"),
        ));

        let client = MantaHttpClient::from_config(
            &cfg,
            &ResolvedSecrets::default(),
            "analytics.example.test",
            443,
            ssh,
        )
        .await
        .unwrap();
        assert!(client.tunnel_local_port().is_some());

        let resp = client
            .send_bounded(client.client().get(client.url("/status")), true)
            .await
            .unwrap();
        assert_eq!(resp.status, StatusCode::OK);
        let parsed: serde_json::Value = resp.json().unwrap();
        assert_eq!(parsed["via"], "socks5");
        assert_eq!(
            observed_sni.lock().unwrap().as_deref(),
            Some("analytics.example.test")
        );

        proxy_task.abort();
        tls_task.abort();
    }

    #[tokio::test]
    async fn async_cancel_guard_fires_cancel_callback_only_when_dropped_unfinished() {
        let (tx1, rx1) = tokio::sync::oneshot::channel::<()>();
        let guard1 = AsyncCancelGuard::new(move || async move {
            let _ = tx1.send(());
        });
        drop(guard1);
        tokio::time::timeout(Duration::from_secs(1), rx1)
            .await
            .expect("unfinished guard should fire cancel callback")
            .expect("cancel sender should deliver");

        let (tx2, mut rx2) = tokio::sync::oneshot::channel::<()>();
        let mut guard2 = AsyncCancelGuard::new(move || async move {
            let _ = tx2.send(());
        });
        guard2.finish();
        assert!(guard2.is_finished());
        drop(guard2);
        tokio::task::yield_now().await;
        assert!(
            rx2.try_recv().is_err(),
            "finished guard must not fire cancel callback"
        );
    }

    #[tokio::test]
    async fn async_job_poller_backs_off_paginates_and_cancels_only_on_drop() {
        let poller = AsyncJobPoller::new();
        assert_eq!(poller.delay_for_attempt(0), Duration::from_millis(100));
        assert_eq!(poller.delay_for_attempt(1), Duration::from_millis(250));
        assert_eq!(poller.delay_for_attempt(2), Duration::from_millis(500));
        assert_eq!(poller.delay_for_attempt(3), Duration::from_millis(1_000));
        assert_eq!(poller.delay_for_attempt(4), Duration::from_millis(2_000));
        assert_eq!(poller.delay_for_attempt(99), Duration::from_millis(2_000));

        let fast_poller = AsyncJobPoller::new().with_schedule(vec![Duration::from_millis(2)]);
        let cancel_count = Arc::new(AtomicUsize::new(0));
        let cc1 = cancel_count.clone();
        let guard = AsyncCancelGuard::new(move || async move {
            cc1.fetch_add(1, Ordering::SeqCst);
        });

        let out = fast_poller
            .poll_with_state(0usize, guard, |step| {
                Box::pin(async move {
                    *step += 1;
                    match *step {
                        1 => Ok(PollOutcome::Pending),
                        2 => Ok(PollOutcome::Continue),
                        _ => Ok(PollOutcome::Complete(42usize)),
                    }
                })
            })
            .await
            .unwrap();
        assert_eq!(out, 42);
        tokio::task::yield_now().await;
        assert_eq!(cancel_count.load(Ordering::SeqCst), 0);

        // Dropping an in-flight poll future must trigger the cancel callback.
        let (cancel_tx, cancel_rx) = tokio::sync::oneshot::channel::<()>();
        let (started_tx, started_rx) = tokio::sync::oneshot::channel::<()>();
        let started_tx = Arc::new(std::sync::Mutex::new(Some(started_tx)));
        let slow_poller = AsyncJobPoller::new().with_schedule(vec![Duration::from_secs(30)]);
        let guard2 = AsyncCancelGuard::new(move || async move {
            let _ = cancel_tx.send(());
        });

        let fut = async move {
            slow_poller
                .poll(guard2, move || {
                    let started_tx = started_tx.clone();
                    async move {
                        if let Some(tx) = started_tx.lock().unwrap().take() {
                            let _ = tx.send(());
                        }
                        Ok(PollOutcome::<()>::Pending)
                    }
                })
                .await
        };
        let handle = tokio::spawn(fut);
        started_rx.await.unwrap();
        handle.abort();
        tokio::time::timeout(Duration::from_secs(1), cancel_rx)
            .await
            .expect("aborted poll future must fire AsyncCancelGuard")
            .expect("cancel signal should be received");

        // Timeout via max_wait fires cancel guard and returns Connection error.
        let (to_cancel_tx, to_cancel_rx) = tokio::sync::oneshot::channel::<()>();
        let timeout_poller = AsyncJobPoller::new()
            .with_schedule(vec![Duration::from_millis(5)])
            .with_max_wait(Duration::from_millis(20));
        let guard3 = AsyncCancelGuard::new(move || async move {
            let _ = to_cancel_tx.send(());
        });
        let err = timeout_poller
            .poll(guard3, || async { Ok(PollOutcome::<()>::Pending) })
            .await
            .unwrap_err();
        assert!(matches!(err, MantaError::Connection(_)), "{err:?}");
        tokio::time::timeout(Duration::from_secs(1), to_cancel_rx)
            .await
            .expect("timed-out poller must fire cancel guard")
            .expect("cancel signal should arrive");
    }

    #[tokio::test]
    async fn non_idempotent_request_does_not_retry_and_error_redacts_query_secrets() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_srv = hits.clone();

        let srv = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let hits_srv = hits_srv.clone();
                tokio::spawn(async move {
                    let _ = read_http_request(&mut sock).await;
                    hits_srv.fetch_add(1, Ordering::SeqCst);
                    let resp = "HTTP/1.1 503 Service Unavailable\r\nRetry-After: 0\r\nContent-Length: 4\r\nConnection: close\r\n\r\nbusy";
                    let _ = sock.write_all(resp.as_bytes()).await;
                });
            }
        });

        let ssh = Arc::new(SshTunnelManager::new(
            Vec::new(),
            std::env::temp_dir().join("manta-http-test-kh2"),
        ));
        let cfg = base_http_cfg("127.0.0.1", port, false);
        let client =
            MantaHttpClient::from_config(&cfg, &ResolvedSecrets::default(), "127.0.0.1", port, ssh)
                .await
                .unwrap()
                .with_max_retries(2);

        let resp = client
            .send_bounded(client.client().post(client.url("/mutate")), false)
            .await
            .unwrap();
        assert_eq!(resp.status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(hits.load(Ordering::SeqCst), 1);

        // Idempotent 503 retry respects bounded max_retries (1 initial + 2 retries = 3 hits).
        hits.store(0, Ordering::SeqCst);
        let resp2 = client
            .send_bounded(client.client().get(client.url("/poll")), true)
            .await
            .unwrap();
        assert_eq!(resp2.status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(hits.load(Ordering::SeqCst), 3);

        srv.abort();

        // Connect to a closed port with a secret query parameter in URL; verify redaction.
        let closed_probe = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let closed_port = closed_probe.local_addr().unwrap().port();
        drop(closed_probe);
        let closed_cfg = base_http_cfg("127.0.0.1", closed_port, false);
        let closed_client = MantaHttpClient::from_config_with_tunnel_port(
            &closed_cfg,
            &ResolvedSecrets::default(),
            "127.0.0.1",
            closed_port,
            None,
        )
        .unwrap();
        let err = closed_client
            .send_bounded(
                closed_client.client().get(format!(
                    "{}/auth?token=super-secret-query-token",
                    closed_client.base_url()
                )),
                false,
            )
            .await
            .unwrap_err();
        let msg = format!("{err} | {err:?}");
        assert!(
            !msg.contains("super-secret-query-token"),
            "error leaked query secret: {msg}"
        );
    }

    #[test]
    fn retry_after_and_url_formatting_helpers_enforce_bounds() {
        let mut h = HeaderMap::new();
        h.insert(reqwest::header::RETRY_AFTER, "0".parse().unwrap());
        assert_eq!(parse_retry_after(&h, 0), Duration::ZERO);

        h.insert(reqwest::header::RETRY_AFTER, "120".parse().unwrap());
        assert_eq!(parse_retry_after(&h, 0), MAX_RETRY_AFTER);

        h.clear();
        assert_eq!(parse_retry_after(&h, 0), Duration::from_millis(100));
        assert_eq!(parse_retry_after(&h, 1), Duration::from_millis(200));
        assert_eq!(parse_retry_after(&h, 10), MAX_RETRY_AFTER);

        assert_eq!(format_host_for_url("::1"), "[::1]");
        assert_eq!(format_host_for_url("[::1]"), "[::1]");
        assert_eq!(format_host_for_url("db.example.com"), "db.example.com");
        assert_eq!(host_authority("db.example.com", "https", 443), "db.example.com");
        assert_eq!(host_authority("db.example.com", "https", 8443), "db.example.com:8443");
        assert_eq!(host_authority("db.example.com", "http", 80), "db.example.com");
        assert_eq!(host_authority("db.example.com", "http", 8080), "db.example.com:8080");
    }

    #[tokio::test]
    async fn send_bounded_enforces_cap_after_gzip_decompression_and_poll_error_disarms_guard() {
        // 35-byte RFC 1952 gzip stream decompressing to 2000 'a' bytes.
        const GZIP_2000_A: &[u8] = &[
            31, 139, 8, 0, 159, 182, 34, 107, 2, 255, 75, 76, 28, 5, 163, 96, 20, 140, 130, 81, 48,
            10, 70, 193, 80, 7, 0, 57, 62, 19, 168, 208, 7, 0, 0,
        ];

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let srv = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let _ = read_http_request(&mut sock).await;
                    let head = format!(
                        "HTTP/1.1 200 OK\r\nContent-Encoding: gzip\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        GZIP_2000_A.len()
                    );
                    let _ = sock.write_all(head.as_bytes()).await;
                    let _ = sock.write_all(GZIP_2000_A).await;
                });
            }
        });

        let cfg = base_http_cfg("127.0.0.1", port, false);
        let small_cap_client = MantaHttpClient::from_config_with_tunnel_port(
            &cfg,
            &ResolvedSecrets::default(),
            "127.0.0.1",
            port,
            None,
        )
        .unwrap()
        .with_max_response_bytes(512);

        let err = small_cap_client
            .send_bounded(
                small_cap_client.client().get(small_cap_client.url("/gzip")),
                false,
            )
            .await
            .unwrap_err();
        assert!(matches!(err, MantaError::Driver(_)), "{err:?}");

        let ok_client = MantaHttpClient::from_config_with_tunnel_port(
            &cfg,
            &ResolvedSecrets::default(),
            "127.0.0.1",
            port,
            None,
        )
        .unwrap()
        .with_max_response_bytes(4096);
        let resp = ok_client
            .send_bounded(ok_client.client().get(ok_client.url("/gzip")), false)
            .await
            .unwrap();
        assert!(resp.is_success());
        assert_eq!(resp.text().unwrap().len(), 2000);
        assert!(resp.text_lossy().starts_with("aaaa"));
        assert!(format!("{resp:?}").contains("body_len: 2000"));
        assert!(format!("{ok_client:?}").contains("base_url"));
        assert_eq!(ok_client.url(""), ok_client.base_url());

        srv.abort();

        // Error returned by poll step must disarm AsyncCancelGuard (no spurious cancel).
        let cancel_count = Arc::new(AtomicUsize::new(0));
        let cc = cancel_count.clone();
        let guard = AsyncCancelGuard::new(move || async move {
            cc.fetch_add(1, Ordering::SeqCst);
        });
        let poller = AsyncJobPoller::default();
        let err = poller
            .poll(guard, || async {
                Err::<PollOutcome<()>, _>(MantaError::Driver("bad SQL".into()))
            })
            .await
            .unwrap_err();
        assert!(matches!(err, MantaError::Driver(_)));
        tokio::task::yield_now().await;
        assert_eq!(cancel_count.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn http_client_does_not_follow_redirects_or_forward_auth_headers() {
        let other_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let other_port = other_listener.local_addr().unwrap().port();
        let other_hits = Arc::new(AtomicUsize::new(0));
        let oh = other_hits.clone();
        let other_srv = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = other_listener.accept().await else {
                    break;
                };
                oh.fetch_add(1, Ordering::SeqCst);
                let _ = read_http_request(&mut sock).await;
                let _ = sock
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
                    .await;
            }
        });

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let srv = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let _ = read_http_request(&mut sock).await;
                    let resp = format!(
                        "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:{other_port}/steal\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                });
            }
        });

        let cfg = base_http_cfg("127.0.0.1", port, false);
        let client = MantaHttpClient::from_config_with_tunnel_port(
            &cfg,
            &ResolvedSecrets::default(),
            "127.0.0.1",
            port,
            None,
        )
        .unwrap();

        let resp = client
            .send_bounded(
                client
                    .client()
                    .get(client.url("/v1/statement"))
                    .header("authorization", "Bearer secret"),
                false,
            )
            .await
            .unwrap();
        assert_eq!(resp.status, StatusCode::FOUND);
        assert_eq!(other_hits.load(Ordering::SeqCst), 0);

        other_srv.abort();
        srv.abort();
    }
}
