//! Shared interactive browser OAuth2 / PKCE and Snowflake ExternalBrowser SSO engine.
//!
//! Pure-Rust implementation built on `ring` (`SystemRandom`, `SHA256`) and
//! [`MantaHttpClient`] (`reqwest` + `rustls/ring`), with no external OAuth crates or
//! embedded WebViews.

use std::collections::HashMap;
use std::fmt;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use manta_core::connection::ResolvedSecrets;
use manta_core::driver::{OAuthTokenSet, TokenPersistFn};
use manta_core::error::{MantaError, Result};
use reqwest::header::ACCEPT;
use ring::digest::{SHA256, digest};
use ring::rand::{SecureRandom, SystemRandom};
use serde::Deserialize;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinSet;

use crate::http::MantaHttpClient;

/// Default timeout while waiting for the browser OAuth/SSO loopback callback (180 seconds).
pub const DEFAULT_CALLBACK_TIMEOUT: Duration = Duration::from_secs(180);

/// Access tokens expiring within this window (60 seconds) are refreshed before use.
pub const REFRESH_LEEWAY_SECS: i64 = 60;

/// Fallback token lifetime (1 hour) when an OAuth provider omits `expires_in`.
pub const DEFAULT_TOKEN_EXPIRES_IN_SECS: u64 = 3600;

/// Fallback Snowflake session lifetime (1 hour) if `validityInSeconds` is omitted.
const DEFAULT_SNOWFLAKE_SESSION_SECS: u64 = 3600;

/// Fallback Snowflake master token lifetime (4 hours) if `masterValidityInSeconds` is omitted.
const DEFAULT_SNOWFLAKE_MASTER_SECS: u64 = 14_400;

/// Maximum bytes read from a localhost browser callback HTTP request.
const MAX_CALLBACK_REQUEST_BYTES: usize = 16 * 1024;

/// Per-connection socket read timeout on the loopback callback listener.
const CALLBACK_SOCKET_READ_TIMEOUT: Duration = Duration::from_secs(5);

/// Maximum number of concurrent loopback callback connections processed simultaneously.
const MAX_CONCURRENT_CALLBACK_CONNECTIONS: usize = 16;

/// Maximum character length kept from provider error descriptions in surfaced errors.
const MAX_ERROR_TEXT_CHARS: usize = 200;

const HTML_SUCCESS: &str = "<!doctype html><html><head><meta charset=\"utf-8\"><title>Manta</title></head>\
<body><h1>Signed in to Manta</h1><p>You can close this tab and return to Manta.</p></body></html>";

const HTML_REJECTED_STATE: &str = "<!doctype html><html><head><meta charset=\"utf-8\"><title>Manta</title></head>\
<body><h1>Sign-in rejected</h1><p>Invalid OAuth state parameter. Return to Manta and try again.</p></body></html>";

const HTML_AUTH_FAILED: &str = "<!doctype html><html><head><meta charset=\"utf-8\"><title>Manta</title></head>\
<body><h1>Sign-in not completed</h1><p>Authentication failed or was denied. Return to Manta for details.</p></body></html>";

const HTML_BAD_REQUEST: &str = "<!doctype html><html><head><meta charset=\"utf-8\"><title>Manta</title></head>\
<body><h1>Invalid callback</h1><p>Expected sign-in parameters were missing. Return to Manta and try again.</p></body></html>";

/// RFC 7636 PKCE (`S256`) verifier, challenge, and CSRF `state` token.
#[derive(Clone, PartialEq, Eq)]
pub struct PkceChallenge {
    pub code_verifier: String,
    pub code_challenge: String,
    pub state: String,
}

impl fmt::Debug for PkceChallenge {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PkceChallenge")
            .field("code_verifier", &"<redacted>")
            .field("code_challenge", &"<redacted>")
            .field("state", &"<redacted>")
            .finish()
    }
}

impl PkceChallenge {
    /// Returns the PKCE challenge method identifier (`"S256"`).
    pub const fn code_challenge_method(&self) -> &'static str {
        "S256"
    }
}

/// Computes the RFC 7636 `S256` code challenge (`BASE64URL(SHA256(verifier))`) without padding.
pub fn pkce_s256_challenge(code_verifier: &str) -> String {
    let hash = digest(&SHA256, code_verifier.as_bytes());
    base64url_encode(hash.as_ref())
}

/// Generates a fresh CSPRNG PKCE (`S256`) verifier/challenge pair and CSRF `state`.
pub fn generate_pkce() -> Result<PkceChallenge> {
    let rng = SystemRandom::new();
    let mut verifier_bytes = [0u8; 32];
    let mut state_bytes = [0u8; 32];
    rng.fill(&mut verifier_bytes)
        .map_err(|_| MantaError::Auth("failed to generate CSPRNG PKCE verifier".into()))?;
    rng.fill(&mut state_bytes)
        .map_err(|_| MantaError::Auth("failed to generate CSPRNG OAuth state".into()))?;

    let code_verifier = base64url_encode(&verifier_bytes);
    let code_challenge = pkce_s256_challenge(&code_verifier);
    let state = base64url_encode(&state_bytes);
    Ok(PkceChallenge {
        code_verifier,
        code_challenge,
        state,
    })
}

/// Cancellation handle allowing UI or callers to abort an in-flight browser sign-in flow.
#[derive(Clone, Debug)]
pub struct OAuthFlowHandle {
    cancel_tx: watch::Sender<bool>,
    // Keep one receiver alive on the handle so `cancel()` updates state even before
    // `cancelled().await` subscribes.
    cancel_rx: watch::Receiver<bool>,
}

impl Default for OAuthFlowHandle {
    fn default() -> Self {
        Self::new()
    }
}

impl OAuthFlowHandle {
    /// Creates an active, uncancelled handle.
    pub fn new() -> Self {
        let (cancel_tx, cancel_rx) = watch::channel(false);
        Self {
            cancel_tx,
            cancel_rx,
        }
    }

    /// Requests cancellation of any in-flight flow holding this handle.
    pub fn cancel(&self) {
        let _ = self.cancel_tx.send_replace(true);
    }

    /// Returns `true` if [`Self::cancel`] has been called.
    pub fn is_cancelled(&self) -> bool {
        *self.cancel_rx.borrow()
    }

    /// Completes once [`Self::cancel`] is invoked (or immediately if already cancelled).
    pub async fn cancelled(&self) {
        let mut rx = self.cancel_rx.clone();
        while !*rx.borrow_and_update() {
            if rx.changed().await.is_err() {
                std::future::pending::<()>().await;
            }
        }
    }
}

/// Configuration for a standard OAuth 2.0 Authorization Code + PKCE provider.
#[derive(Clone, PartialEq, Eq)]
pub struct OAuthProviderConfig {
    pub provider_name: String,
    pub authorize_url: String,
    pub token_url: String,
    pub client_id: String,
    pub client_secret: Option<String>,
    pub scopes: Vec<String>,
    pub redirect_port: Option<u16>,
    pub redirect_host: String,
    pub redirect_path: String,
    pub extra_authorize_params: Vec<(String, String)>,
}

impl fmt::Debug for OAuthProviderConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OAuthProviderConfig")
            .field("provider_name", &self.provider_name)
            .field("authorize_url", &self.authorize_url)
            .field("token_url", &self.token_url)
            .field("client_id", &self.client_id)
            .field(
                "client_secret",
                &if self.client_secret.is_some() {
                    "<redacted>"
                } else {
                    "<none>"
                },
            )
            .field("scopes", &self.scopes)
            .field("redirect_port", &self.redirect_port)
            .field("redirect_host", &self.redirect_host)
            .field("redirect_path", &self.redirect_path)
            .field("extra_authorize_params", &self.extra_authorize_params)
            .finish()
    }
}

#[derive(Debug, Deserialize)]
struct OidcMetadata {
    authorization_endpoint: Option<String>,
    token_endpoint: Option<String>,
}

impl OAuthProviderConfig {
    /// Creates a provider configuration with default loopback host `"127.0.0.1"` and ephemeral port.
    pub fn new(
        provider_name: impl Into<String>,
        authorize_url: impl Into<String>,
        token_url: impl Into<String>,
        client_id: impl Into<String>,
    ) -> Self {
        Self {
            provider_name: provider_name.into(),
            authorize_url: authorize_url.into(),
            token_url: token_url.into(),
            client_id: client_id.into(),
            client_secret: None,
            scopes: Vec::new(),
            redirect_port: None,
            redirect_host: "127.0.0.1".into(),
            redirect_path: String::new(),
            extra_authorize_params: Vec::new(),
        }
    }

    /// Sets the optional confidential/desktop OAuth client secret.
    pub fn with_client_secret(mut self, secret: impl Into<String>) -> Self {
        self.client_secret = Some(secret.into());
        self
    }

    /// Sets the OAuth scopes requested in the authorize URL.
    pub fn with_scopes<I, S>(mut self, scopes: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.scopes = scopes.into_iter().map(Into::into).collect();
        self
    }

    /// Fixes the loopback redirect port (`None` uses ephemeral port `0`).
    pub fn with_redirect_port(mut self, port: u16) -> Self {
        self.redirect_port = Some(port);
        self
    }

    /// Sets the loopback host rendered in `redirect_uri` (`"127.0.0.1"` or `"localhost"`).
    pub fn with_redirect_host(mut self, host: impl Into<String>) -> Self {
        self.redirect_host = host.into();
        self
    }

    /// Sets the loopback path rendered in `redirect_uri` (for example `""` or `"/callback"`).
    pub fn with_redirect_path(mut self, path: impl Into<String>) -> Self {
        self.redirect_path = path.into();
        self
    }

    /// Appends an extra query parameter to the authorization request URL.
    pub fn with_extra_authorize_param(
        mut self,
        key: impl Into<String>,
        value: impl Into<String>,
    ) -> Self {
        self.extra_authorize_params.push((key.into(), value.into()));
        self
    }

    /// Builds a Google BigQuery OAuth2 Desktop PKCE provider configuration.
    ///
    /// Falls back to optional build-time `MANTA_GOOGLE_OAUTH_CLIENT_ID` /
    /// `MANTA_GOOGLE_OAUTH_CLIENT_SECRET` env vars when arguments are omitted.
    pub fn bigquery(client_id: Option<&str>, client_secret: Option<&str>) -> Result<Self> {
        let cid = non_empty(client_id)
            .or_else(|| non_empty(option_env!("MANTA_GOOGLE_OAUTH_CLIENT_ID")))
            .ok_or_else(|| {
                MantaError::Auth(
                    "Google BigQuery OAuth PKCE requires an OAuth Client ID (or use Google ADC / Service Account JSON)".into(),
                )
            })?;
        let csec = non_empty(client_secret)
            .or_else(|| non_empty(option_env!("MANTA_GOOGLE_OAUTH_CLIENT_SECRET")))
            .ok_or_else(|| {
                MantaError::Auth(
                    "Google BigQuery Desktop OAuth PKCE requires an OAuth Client Secret (or use Google ADC / Service Account JSON)".into(),
                )
            })?;

        Ok(Self::new(
            "Google BigQuery",
            "https://accounts.google.com/o/oauth2/v2/auth",
            "https://oauth2.googleapis.com/token",
            cid,
        )
        .with_client_secret(csec)
        .with_scopes(["https://www.googleapis.com/auth/bigquery"])
        .with_extra_authorize_param("access_type", "offline")
        .with_extra_authorize_param("prompt", "consent"))
    }

    /// Builds a Snowflake OAuth2 PKCE provider configuration.
    pub fn snowflake(
        account: &str,
        client_id: &str,
        client_secret: Option<&str>,
        scope: Option<&str>,
        redirect_port: Option<u16>,
    ) -> Result<Self> {
        let (base_url, _) = normalize_snowflake_target(account, None)?;
        let cid = non_empty(Some(client_id))
            .ok_or_else(|| MantaError::Auth("Snowflake OAuth PKCE requires a Client ID".into()))?;
        let mut cfg = Self::new(
            "Snowflake OAuth",
            format!("{base_url}/oauth/authorize"),
            format!("{base_url}/oauth/token-request"),
            cid,
        );
        if let Some(secret) = non_empty(client_secret) {
            cfg = cfg.with_client_secret(secret);
        }
        if let Some(sc) = non_empty(scope) {
            cfg = cfg.with_scopes(sc.split_whitespace());
        }
        if let Some(port) = redirect_port {
            cfg = cfg.with_redirect_port(port);
        }
        Ok(cfg)
    }

    /// Discovers Databricks OAuth2 U2M PKCE endpoints from OIDC metadata with `/oidc/v1` fallback.
    pub async fn discover_databricks(
        http: &MantaHttpClient,
        workspace_host: &str,
        client_id: Option<&str>,
        client_secret: Option<&str>,
        redirect_port: Option<u16>,
    ) -> Result<Self> {
        let base_url = normalize_https_or_loopback_base(workspace_host, "Databricks workspace host")?;
        let discovery_url = format!("{base_url}/oidc/.well-known/oauth-authorization-server");
        let default_auth = format!("{base_url}/oidc/v1/authorize");
        let default_token = format!("{base_url}/oidc/v1/token");

        let (authorize_url, token_url) = match http
            .send_bounded(
                http.client()
                    .get(&discovery_url)
                    .header(ACCEPT, "application/json"),
                true,
            )
            .await
        {
            Ok(resp) if resp.is_success() => {
                if let Ok(meta) = resp.json::<OidcMetadata>()
                    && let (Some(auth), Some(tok)) = (
                        non_empty(meta.authorization_endpoint.as_deref()),
                        non_empty(meta.token_endpoint.as_deref()),
                    )
                    && validate_endpoint_url(auth).is_ok()
                    && validate_endpoint_url(tok).is_ok()
                {
                    (auth.to_string(), tok.to_string())
                } else {
                    (default_auth, default_token)
                }
            }
            _ => (default_auth, default_token),
        };

        let cid = non_empty(client_id).unwrap_or("databricks-cli");
        let mut cfg = Self::new("Databricks OAuth", authorize_url, token_url, cid)
            .with_scopes(["all-apis", "offline_access"])
            .with_redirect_host("localhost")
            .with_redirect_port(redirect_port.unwrap_or(8020));
        if let Some(secret) = non_empty(client_secret) {
            cfg = cfg.with_client_secret(secret);
        }
        Ok(cfg)
    }
}

/// Validates that an endpoint or authorize URL uses `https://` or loopback `http://`,
/// and contains no whitespace, control characters, quotes, or shell metacharacters.
pub fn validate_endpoint_url(url: &str) -> Result<()> {
    if url.is_empty() || url != url.trim() {
        return Err(MantaError::Auth("OAuth URL cannot be empty or padded".into()));
    }
    if url.bytes().any(|b| {
        b < 0x20
            || b == 0x7f
            || b.is_ascii_whitespace()
            || matches!(b, b'"' | b'<' | b'>' | b'`' | b'|' | b'\\')
    }) {
        return Err(MantaError::Auth(
            "OAuth URL contains disallowed control or shell characters".into(),
        ));
    }

    if let Some(rest) = url.strip_prefix("https://") {
        let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
        if authority.is_empty() || authority.contains('@') {
            return Err(MantaError::Auth(
                "OAuth HTTPS URL must contain a valid host without userinfo".into(),
            ));
        }
        return Ok(());
    }

    if let Some(rest) = url.strip_prefix("http://") {
        let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
        if is_loopback_authority(authority) {
            return Ok(());
        }
    }

    Err(MantaError::Auth(
        "OAuth URL must use https:// (or loopback http:// for local callbacks/tests)".into(),
    ))
}

fn is_loopback_authority(authority: &str) -> bool {
    if authority.contains('@') {
        return false;
    }
    if matches!(authority, "127.0.0.1" | "localhost" | "[::1]") {
        return true;
    }
    for prefix in ["127.0.0.1:", "localhost:", "[::1]:"] {
        if let Some(port_str) = authority.strip_prefix(prefix) {
            return !port_str.is_empty()
                && port_str.bytes().all(|b| b.is_ascii_digit())
                && port_str.parse::<u16>().is_ok_and(|p| p > 0);
        }
    }
    false
}

/// Opens `url` in the user's default system browser without embedding a WebView.
pub fn open_system_browser(url: &str) -> Result<()> {
    validate_endpoint_url(url)?;
    spawn_system_browser_command(url)
}

fn spawn_system_browser_command(url: &str) -> Result<()> {
    #[cfg(target_os = "macos")]
    let mut child = Command::new("open")
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| MantaError::Connection(format!("failed to launch system browser (`open`): {e}")))?;

    #[cfg(all(unix, not(target_os = "macos")))]
    let mut child = Command::new("xdg-open")
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| {
            MantaError::Connection(format!("failed to launch system browser (`xdg-open`): {e}"))
        })?;

    #[cfg(target_os = "windows")]
    let mut child = {
        use std::os::windows::process::CommandExt;
        let (empty_title, quoted_url) = windows_cmd_start_raw_args(url);
        Command::new("cmd")
            .args(["/C", "start"])
            .raw_arg(empty_title)
            .raw_arg(quoted_url)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| {
                MantaError::Connection(format!(
                    "failed to launch system browser (`cmd /C start`): {e}"
                ))
            })?
    };

    #[cfg(not(any(unix, target_os = "windows")))]
    return Err(MantaError::Unsupported(format!(
        "browser launch is not supported on this platform ({url})"
    )));

    // Reap the short-lived launcher process on a background thread so we do not leave zombies.
    #[cfg(any(unix, target_os = "windows"))]
    std::thread::spawn(move || {
        let _ = child.wait();
    });

    Ok(())
}

#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
fn windows_cmd_start_raw_args(url: &str) -> (&'static str, String) {
    // Pass literal `""` (empty window title) and `"<url>"` via `raw_arg` so Rust's MSVCRT
    // escaping never turns `""` into `\"\"` on `cmd.exe`'s command line, while `"` around
    // `url` keeps `&` query separators intact.
    ("\"\"", format!("\"{url}\""))
}

/// Runs an interactive OAuth2 Authorization Code + PKCE loopback flow using the OS browser.
pub async fn run_browser_pkce_flow(
    http: &MantaHttpClient,
    provider: &OAuthProviderConfig,
    handle: &OAuthFlowHandle,
) -> Result<OAuthTokenSet> {
    run_browser_pkce_flow_with_opener(http, provider, handle, |url| open_system_browser(&url)).await
}

/// Runs an interactive OAuth2 Authorization Code + PKCE loopback flow using a custom `opener`.
pub async fn run_browser_pkce_flow_with_opener<F>(
    http: &MantaHttpClient,
    provider: &OAuthProviderConfig,
    handle: &OAuthFlowHandle,
    opener: F,
) -> Result<OAuthTokenSet>
where
    F: FnOnce(String) -> Result<()>,
{
    run_browser_pkce_flow_with_timeout(http, provider, handle, DEFAULT_CALLBACK_TIMEOUT, opener).await
}

async fn run_browser_pkce_flow_with_timeout<F>(
    http: &MantaHttpClient,
    provider: &OAuthProviderConfig,
    handle: &OAuthFlowHandle,
    timeout: Duration,
    opener: F,
) -> Result<OAuthTokenSet>
where
    F: FnOnce(String) -> Result<()>,
{
    if handle.is_cancelled() {
        return Err(MantaError::Cancelled);
    }
    validate_provider_config(provider)?;

    let pkce = generate_pkce()?;
    let listener = bind_loopback_listener(&provider.redirect_host, provider.redirect_port).await?;
    let bound_port = listener
        .local_addr()
        .map_err(|e| MantaError::Connection(format!("failed to read OAuth callback port: {e}")))?
        .port();

    let redirect_path = normalize_redirect_path(&provider.redirect_path);
    let redirect_host = provider.redirect_host.trim();
    let redirect_uri = format!("http://{redirect_host}:{bound_port}{redirect_path}");
    let authorize_url = build_authorize_url(provider, &pkce, &redirect_uri)?;

    opener(authorize_url)?;

    let expected_path = if redirect_path.is_empty() {
        "/"
    } else {
        redirect_path.as_str()
    };
    let code = await_loopback_callback(
        listener,
        expected_path,
        LoopbackMode::OAuthPkce {
            expected_state: pkce.state.clone(),
        },
        handle,
        timeout,
    )
    .await?;

    let mut form: Vec<(&str, &str)> = vec![
        ("grant_type", "authorization_code"),
        ("code", code.as_str()),
        ("redirect_uri", redirect_uri.as_str()),
        ("client_id", provider.client_id.trim()),
        ("code_verifier", pkce.code_verifier.as_str()),
    ];
    if let Some(secret) = non_empty(provider.client_secret.as_deref()) {
        form.push(("client_secret", secret));
    }

    tokio::select! {
        _ = handle.cancelled() => Err(MantaError::Cancelled),
        res = post_token_form(http, &provider.token_url, &form, None) => res,
    }
}

/// Non-secret parameters for Snowflake ExternalBrowser SSO login.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnowflakeExternalBrowserConfig {
    pub account: String,
    pub username: Option<String>,
    pub warehouse: Option<String>,
    pub role: Option<String>,
    pub database: Option<String>,
    pub schema: Option<String>,
    pub redirect_port: Option<u16>,
    /// Optional base URL override for local mock testing (`https://<account>.snowflakecomputing.com` when `None`).
    pub base_url_override: Option<String>,
}

/// Session and master tokens issued by Snowflake `/session/v1/login-request`.
#[derive(Clone, PartialEq, Eq)]
pub struct SnowflakeSessionTokens {
    pub session_token: String,
    pub master_token: String,
    pub session_expires_at: i64,
    pub master_expires_at: i64,
    pub id_token: Option<String>,
}

impl fmt::Debug for SnowflakeSessionTokens {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SnowflakeSessionTokens")
            .field("session_token", &"<redacted>")
            .field("master_token", &"<redacted>")
            .field("session_expires_at", &self.session_expires_at)
            .field("master_expires_at", &self.master_expires_at)
            .field(
                "id_token",
                &if self.id_token.is_some() {
                    "<redacted>"
                } else {
                    "<none>"
                },
            )
            .finish()
    }
}

impl SnowflakeSessionTokens {
    /// Converts these Snowflake tokens into an [`OAuthTokenSet`] for keyring persistence.
    pub fn into_oauth_token_set(&self) -> OAuthTokenSet {
        OAuthTokenSet {
            access_token: self.session_token.clone(),
            refresh_token: Some(self.master_token.clone()),
            expires_at: self.session_expires_at,
        }
    }
}

#[derive(Deserialize)]
struct SnowflakeEnvelope<T> {
    data: Option<T>,
    code: Option<serde_json::Value>,
    message: Option<String>,
    #[serde(default)]
    success: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SnowflakeAuthResponseData {
    sso_url: Option<String>,
    proof_key: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SnowflakeLoginResponseData {
    token: Option<String>,
    master_token: Option<String>,
    validity_in_seconds: Option<u64>,
    master_validity_in_seconds: Option<u64>,
    id_token: Option<String>,
}

/// Runs Snowflake ExternalBrowser SSO (`/session/authenticator-request` -> browser -> `/session/v1/login-request`).
pub async fn run_snowflake_external_browser_flow(
    http: &MantaHttpClient,
    cfg: &SnowflakeExternalBrowserConfig,
    handle: &OAuthFlowHandle,
) -> Result<SnowflakeSessionTokens> {
    run_snowflake_external_browser_flow_with_opener(http, cfg, handle, |url| {
        open_system_browser(&url)
    })
    .await
}

/// Runs Snowflake ExternalBrowser SSO using an injectable browser `opener`.
pub async fn run_snowflake_external_browser_flow_with_opener<F>(
    http: &MantaHttpClient,
    cfg: &SnowflakeExternalBrowserConfig,
    handle: &OAuthFlowHandle,
    opener: F,
) -> Result<SnowflakeSessionTokens>
where
    F: FnOnce(String) -> Result<()>,
{
    if handle.is_cancelled() {
        return Err(MantaError::Cancelled);
    }

    let (base_url, account_name) =
        normalize_snowflake_target(&cfg.account, cfg.base_url_override.as_deref())?;
    let listener = bind_loopback_listener("127.0.0.1", cfg.redirect_port).await?;
    let callback_port = listener
        .local_addr()
        .map_err(|e| MantaError::Connection(format!("failed to read SSO callback port: {e}")))?
        .port();

    let mut auth_data = base_snowflake_request_data(&account_name, cfg.username.as_deref());
    auth_data.insert(
        "BROWSER_MODE_REDIRECT_PORT".into(),
        serde_json::Value::String(callback_port.to_string()),
    );

    let auth_url = format!("{base_url}/session/authenticator-request");
    let auth_req = http
        .client()
        .post(&auth_url)
        .header(ACCEPT, "application/json")
        .json(&serde_json::json!({ "data": auth_data }));

    let auth_resp = tokio::select! {
        _ = handle.cancelled() => return Err(MantaError::Cancelled),
        res = http.send_bounded(auth_req, false) => res?,
    };
    if !auth_resp.is_success() {
        return Err(snowflake_error_from_response(
            &auth_resp,
            "Snowflake authenticator-request failed",
        ));
    }
    let env: SnowflakeEnvelope<SnowflakeAuthResponseData> = auth_resp.json()?;
    if !env.success {
        return Err(snowflake_envelope_error(
            env.code.as_ref(),
            env.message.as_deref(),
            "Snowflake authenticator-request rejected",
        ));
    }
    let auth_payload = env.data.ok_or_else(|| {
        MantaError::Auth("Snowflake authenticator-request response missing `data`".into())
    })?;
    let sso_url = auth_payload
        .sso_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            MantaError::Auth("Snowflake authenticator-request response missing `ssoUrl`".into())
        })?
        .to_string();
    let proof_key = auth_payload
        .proof_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            MantaError::Auth("Snowflake authenticator-request response missing `proofKey`".into())
        })?
        .to_string();
    validate_endpoint_url(&sso_url)?;

    opener(sso_url)?;

    let callback_token = await_loopback_callback(
        listener,
        "/",
        LoopbackMode::SnowflakeExternalBrowser,
        handle,
        DEFAULT_CALLBACK_TIMEOUT,
    )
    .await?;

    let login_url = build_snowflake_login_url(&base_url, cfg);
    let mut login_data = base_snowflake_request_data(&account_name, cfg.username.as_deref());
    login_data.insert("TOKEN".into(), serde_json::Value::String(callback_token));
    login_data.insert("PROOF_KEY".into(), serde_json::Value::String(proof_key));
    login_data.insert(
        "CLIENT_ENVIRONMENT".into(),
        serde_json::json!({
            "APPLICATION": "Manta",
            "OS": std::env::consts::OS,
        }),
    );

    let login_req = http
        .client()
        .post(&login_url)
        .header(ACCEPT, "application/json")
        .json(&serde_json::json!({ "data": login_data }));

    let login_resp = tokio::select! {
        _ = handle.cancelled() => return Err(MantaError::Cancelled),
        res = http.send_bounded(login_req, false) => res?,
    };
    if !login_resp.is_success() {
        return Err(snowflake_error_from_response(
            &login_resp,
            "Snowflake login-request failed",
        ));
    }

    let login_env: SnowflakeEnvelope<SnowflakeLoginResponseData> = login_resp.json()?;
    if !login_env.success {
        return Err(snowflake_envelope_error(
            login_env.code.as_ref(),
            login_env.message.as_deref(),
            "Snowflake SSO login failed",
        ));
    }
    let payload = login_env.data.ok_or_else(|| {
        MantaError::Auth("Snowflake login-request response missing `data`".into())
    })?;
    let session_token = payload
        .token
        .filter(|s| !s.is_empty())
        .ok_or_else(|| MantaError::Auth("Snowflake login response missing session token".into()))?;
    let master_token = payload
        .master_token
        .filter(|s| !s.is_empty())
        .ok_or_else(|| MantaError::Auth("Snowflake login response missing master token".into()))?;

    let now = now_unix_secs();
    let session_ttl = i64::try_from(
        payload
            .validity_in_seconds
            .unwrap_or(DEFAULT_SNOWFLAKE_SESSION_SECS),
    )
    .unwrap_or(i64::MAX);
    let master_ttl = i64::try_from(
        payload
            .master_validity_in_seconds
            .unwrap_or(DEFAULT_SNOWFLAKE_MASTER_SECS),
    )
    .unwrap_or(i64::MAX);

    Ok(SnowflakeSessionTokens {
        session_token,
        master_token,
        session_expires_at: now.saturating_add(session_ttl),
        master_expires_at: now.saturating_add(master_ttl),
        id_token: payload.id_token.filter(|s| !s.is_empty()),
    })
}

/// Single-flight OAuth2 token holder that refreshes 60 seconds before expiry and persists rotations.
pub struct OAuthSession {
    state: tokio::sync::Mutex<OAuthTokenSet>,
    persist: Option<TokenPersistFn>,
}

impl fmt::Debug for OAuthSession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut s = f.debug_struct("OAuthSession");
        match self.state.try_lock() {
            Ok(guard) => {
                s.field("access_token", &"<redacted>")
                    .field(
                        "refresh_token",
                        &if guard.refresh_token.is_some() {
                            "<redacted>"
                        } else {
                            "<none>"
                        },
                    )
                    .field("expires_at", &guard.expires_at);
            }
            Err(_) => {
                s.field("state", &"<locked>");
            }
        }
        s.field("has_persist", &self.persist.is_some()).finish()
    }
}

impl OAuthSession {
    /// Creates a new session managing `tokens` and persisting refreshed tokens via `persist`.
    pub fn new(tokens: OAuthTokenSet, persist: Option<TokenPersistFn>) -> Self {
        Self {
            state: tokio::sync::Mutex::new(tokens),
            persist,
        }
    }

    /// Builds an [`OAuthSession`] from persisted [`ResolvedSecrets`].
    pub fn from_secrets(
        secrets: &ResolvedSecrets,
        persist: Option<TokenPersistFn>,
    ) -> Result<Self> {
        let access_token = non_empty(secrets.oauth_access_token.as_deref()).map(str::to_string);
        let refresh_token = non_empty(secrets.oauth_refresh_token.as_deref()).map(str::to_string);

        match (access_token, refresh_token) {
            (Some(at), rt) => Ok(Self::new(
                OAuthTokenSet {
                    access_token: at,
                    refresh_token: rt,
                    expires_at: secrets.oauth_expires_at.unwrap_or(0),
                },
                persist,
            )),
            (None, Some(rt)) => Ok(Self::new(
                OAuthTokenSet {
                    access_token: String::new(),
                    refresh_token: Some(rt),
                    expires_at: 0,
                },
                persist,
            )),
            (None, None) => Err(MantaError::Auth(
                "No OAuth session stored — open Manta to sign in".into(),
            )),
        }
    }

    /// Returns a copy of the current token bundle.
    pub async fn snapshot(&self) -> OAuthTokenSet {
        self.state.lock().await.clone()
    }

    /// Returns a valid access token, performing a single-flight refresh if within 60 s of expiry.
    pub async fn valid_access_token(
        &self,
        http: &MantaHttpClient,
        provider: &OAuthProviderConfig,
    ) -> Result<String> {
        let mut guard = self.state.lock().await;
        if is_token_fresh(&guard) {
            return Ok(guard.access_token.clone());
        }
        self.refresh_locked(&mut guard, http, provider).await
    }

    /// Forces a single-flight refresh after an HTTP `401` unless another caller already rotated it.
    pub async fn refresh_after_unauthorized(
        &self,
        http: &MantaHttpClient,
        provider: &OAuthProviderConfig,
        failed_access_token: &str,
    ) -> Result<String> {
        let mut guard = self.state.lock().await;
        if guard.access_token != failed_access_token && is_token_fresh(&guard) {
            return Ok(guard.access_token.clone());
        }
        self.refresh_locked(&mut guard, http, provider).await
    }

    async fn refresh_locked(
        &self,
        guard: &mut OAuthTokenSet,
        http: &MantaHttpClient,
        provider: &OAuthProviderConfig,
    ) -> Result<String> {
        let refresh_token = non_empty(guard.refresh_token.as_deref())
            .ok_or_else(|| {
                MantaError::Auth(
                    "OAuth session expired or missing refresh token — open Manta to sign in again"
                        .into(),
                )
            })?
            .to_string();

        validate_endpoint_url(&provider.token_url)?;
        let client_id = non_empty(Some(&provider.client_id))
            .ok_or_else(|| MantaError::Auth("OAuth provider client_id cannot be empty".into()))?;

        let mut form: Vec<(&str, &str)> = vec![
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh_token.as_str()),
            ("client_id", client_id),
        ];
        if let Some(secret) = non_empty(provider.client_secret.as_deref()) {
            form.push(("client_secret", secret));
        }

        let updated = post_token_form(
            http,
            &provider.token_url,
            &form,
            Some(refresh_token.as_str()),
        )
        .await?;

        *guard = updated.clone();

        if let Some(persist) = self.persist.clone() {
            tokio::task::spawn_blocking(move || persist(updated))
                .await
                .map_err(|e| {
                    MantaError::Auth(format!("failed to join OAuth token persistence task: {e}"))
                })??;
        }

        Ok(guard.access_token.clone())
    }
}

fn is_token_fresh(tokens: &OAuthTokenSet) -> bool {
    !tokens.access_token.is_empty()
        && now_unix_secs().saturating_add(REFRESH_LEEWAY_SECS) < tokens.expires_at
}

#[derive(Deserialize)]
struct OAuthTokenResponse {
    access_token: Option<String>,
    refresh_token: Option<String>,
    expires_in: Option<u64>,
    expires_at: Option<i64>,
    error: Option<String>,
    error_description: Option<String>,
}

async fn post_token_form(
    http: &MantaHttpClient,
    token_url: &str,
    form: &[(&str, &str)],
    fallback_refresh_token: Option<&str>,
) -> Result<OAuthTokenSet> {
    let req = http
        .client()
        .post(token_url)
        .header(ACCEPT, "application/json")
        .form(form);
    let resp = http.send_bounded(req, false).await?;

    if !resp.is_success() {
        return Err(parse_oauth_error_response(&resp));
    }

    let parsed: OAuthTokenResponse = resp.json()?;
    if parsed.error.is_some() {
        return Err(format_oauth_error(
            parsed.error.as_deref(),
            parsed.error_description.as_deref(),
            resp.status.as_u16(),
        ));
    }

    let access_token = parsed
        .access_token
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            MantaError::Auth("OAuth token endpoint response missing `access_token`".into())
        })?;
    let refresh_token = parsed
        .refresh_token
        .filter(|s| !s.is_empty())
        .or_else(|| fallback_refresh_token.map(str::to_string));

    let now = now_unix_secs();
    let expires_at = if let Some(expires_in) = parsed.expires_in {
        now.saturating_add(i64::try_from(expires_in).unwrap_or(i64::MAX))
    } else if let Some(ts) = parsed.expires_at {
        ts
    } else {
        now.saturating_add(i64::try_from(DEFAULT_TOKEN_EXPIRES_IN_SECS).unwrap_or(3600))
    };

    Ok(OAuthTokenSet {
        access_token,
        refresh_token,
        expires_at,
    })
}

fn parse_oauth_error_response(resp: &crate::http::HttpResponse) -> MantaError {
    if let Ok(parsed) = resp.json::<OAuthTokenResponse>() {
        return format_oauth_error(
            parsed.error.as_deref(),
            parsed.error_description.as_deref(),
            resp.status.as_u16(),
        );
    }
    MantaError::Auth(format!(
        "OAuth token endpoint returned HTTP {}",
        resp.status.as_u16()
    ))
}

fn format_oauth_error(
    error: Option<&str>,
    description: Option<&str>,
    status_code: u16,
) -> MantaError {
    let code = error.map(str::trim).unwrap_or("");
    if matches!(
        code.to_ascii_lowercase().as_str(),
        "invalid_grant" | "invalid_token" | "expired_token"
    ) {
        return MantaError::Auth(
            "OAuth session expired or revoked — open Manta to sign in again".into(),
        );
    }
    if code.is_empty() {
        return MantaError::Auth(format!("OAuth token endpoint returned HTTP {status_code}"));
    }
    let clean_code = sanitize_error_text(code);
    match description.map(str::trim).filter(|s| !s.is_empty()) {
        Some(desc) => MantaError::Auth(format!(
            "OAuth error ({clean_code}): {}",
            sanitize_error_text(desc)
        )),
        None => MantaError::Auth(format!("OAuth error ({clean_code})")),
    }
}

fn snowflake_error_from_response(resp: &crate::http::HttpResponse, context: &str) -> MantaError {
    if let Ok(env) = resp.json::<SnowflakeEnvelope<serde_json::Value>>() {
        return snowflake_envelope_error(env.code.as_ref(), env.message.as_deref(), context);
    }
    MantaError::Auth(format!("{context}: HTTP {}", resp.status.as_u16()))
}

fn snowflake_envelope_error(
    code: Option<&serde_json::Value>,
    message: Option<&str>,
    context: &str,
) -> MantaError {
    let code_str = code.and_then(|c| match c {
        serde_json::Value::String(s) if !s.trim().is_empty() => Some(sanitize_error_text(s)),
        serde_json::Value::Number(n) => Some(n.to_string()),
        _ => None,
    });
    let msg_str = message
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(sanitize_error_text);

    match (code_str, msg_str) {
        (Some(c), Some(m)) => MantaError::Auth(format!("{context} (code {c}): {m}")),
        (None, Some(m)) => MantaError::Auth(format!("{context}: {m}")),
        (Some(c), None) => MantaError::Auth(format!("{context} (code {c})")),
        (None, None) => MantaError::Auth(context.into()),
    }
}

#[derive(Clone)]
enum LoopbackMode {
    OAuthPkce { expected_state: String },
    SnowflakeExternalBrowser,
}

enum LoopbackDisposition {
    RespondAndContinue {
        status: u16,
        reason: &'static str,
        body: &'static str,
    },
    Finish {
        status: u16,
        reason: &'static str,
        body: &'static str,
        outcome: Result<String>,
    },
}

async fn bind_loopback_listener(redirect_host: &str, port: Option<u16>) -> Result<TcpListener> {
    let port = port.unwrap_or(0);
    let addr: SocketAddr = match redirect_host.trim() {
        "127.0.0.1" | "localhost" => SocketAddr::from((Ipv4Addr::LOCALHOST, port)),
        "[::1]" => SocketAddr::from((Ipv6Addr::LOCALHOST, port)),
        _ => {
            return Err(MantaError::Auth(
                "OAuth redirect_host must be loopback (`127.0.0.1`, `localhost`, or `[::1]`)"
                    .into(),
            ));
        }
    };
    TcpListener::bind(addr).await.map_err(|e| {
        MantaError::Connection(format!(
            "failed to bind local OAuth callback listener on {addr}: {e}"
        ))
    })
}

async fn await_loopback_callback(
    listener: TcpListener,
    expected_path: &str,
    mode: LoopbackMode,
    handle: &OAuthFlowHandle,
    timeout: Duration,
) -> Result<String> {
    let deadline = tokio::time::sleep(timeout);
    tokio::pin!(deadline);

    let (outcome_tx, mut outcome_rx) =
        mpsc::channel::<Result<String>>(MAX_CONCURRENT_CALLBACK_CONNECTIONS);
    let mut tasks = JoinSet::new();
    let expected_path: Arc<str> = Arc::from(expected_path);
    let mode = Arc::new(mode);

    let result = loop {
        tokio::select! {
            biased;

            _ = handle.cancelled() => {
                break Err(MantaError::Cancelled);
            }
            _ = &mut deadline => {
                break Err(MantaError::Auth(format!(
                    "Browser sign-in timed out after {}s",
                    timeout.as_secs()
                )));
            }
            Some(outcome) = outcome_rx.recv() => {
                break outcome;
            }
            Some(_) = tasks.join_next(), if !tasks.is_empty() => {}
            accepted = listener.accept(), if tasks.len() < MAX_CONCURRENT_CALLBACK_CONNECTIONS => {
                match accepted {
                    Ok((mut stream, _)) => {
                        let expected_path = Arc::clone(&expected_path);
                        let mode = Arc::clone(&mode);
                        let outcome_tx = outcome_tx.clone();
                        tasks.spawn(async move {
                            let disposition =
                                handle_callback_connection(&mut stream, &expected_path, &mode).await;
                            match disposition {
                                LoopbackDisposition::RespondAndContinue { status, reason, body } => {
                                    let _ = tokio::time::timeout(
                                        CALLBACK_SOCKET_READ_TIMEOUT,
                                        write_http_html(&mut stream, status, reason, body),
                                    )
                                    .await;
                                }
                                LoopbackDisposition::Finish {
                                    status,
                                    reason,
                                    body,
                                    outcome,
                                } => {
                                    let _ = tokio::time::timeout(
                                        CALLBACK_SOCKET_READ_TIMEOUT,
                                        write_http_html(&mut stream, status, reason, body),
                                    )
                                    .await;
                                    let _ = outcome_tx.send(outcome).await;
                                }
                            }
                        });
                    }
                    Err(e) => {
                        break Err(MantaError::Connection(format!(
                            "OAuth loopback listener failed: {e}"
                        )));
                    }
                }
            }
        }
    };

    tasks.shutdown().await;
    result
}

async fn handle_callback_connection(
    stream: &mut TcpStream,
    expected_path: &str,
    mode: &LoopbackMode,
) -> LoopbackDisposition {
    let Ok(Ok(request_head)) =
        tokio::time::timeout(CALLBACK_SOCKET_READ_TIMEOUT, read_http_head(stream)).await
    else {
        return LoopbackDisposition::RespondAndContinue {
            status: 400,
            reason: "Bad Request",
            body: HTML_BAD_REQUEST,
        };
    };

    let Some(first_line) = request_head.lines().next() else {
        return LoopbackDisposition::RespondAndContinue {
            status: 400,
            reason: "Bad Request",
            body: HTML_BAD_REQUEST,
        };
    };

    let mut parts = first_line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let target = parts.next().unwrap_or("");
    if !method.eq_ignore_ascii_case("GET") {
        return LoopbackDisposition::RespondAndContinue {
            status: 405,
            reason: "Method Not Allowed",
            body: HTML_BAD_REQUEST,
        };
    }

    let (raw_path, raw_query) = target.split_once('?').unwrap_or((target, ""));
    let path = strip_origin_if_absolute(raw_path);
    if path == "/favicon.ico" {
        return LoopbackDisposition::RespondAndContinue {
            status: 204,
            reason: "No Content",
            body: "",
        };
    }
    if path != expected_path {
        return LoopbackDisposition::RespondAndContinue {
            status: 404,
            reason: "Not Found",
            body: HTML_BAD_REQUEST,
        };
    }

    let params = parse_query_pairs(raw_query);
    match mode {
        LoopbackMode::OAuthPkce { expected_state } => {
            let state_ok = params
                .get("state")
                .is_some_and(|s| constant_time_eq(s.as_bytes(), expected_state.as_bytes()));
            if !state_ok {
                return LoopbackDisposition::RespondAndContinue {
                    status: 400,
                    reason: "Bad Request",
                    body: HTML_REJECTED_STATE,
                };
            }
            if let Some(err_disp) = check_callback_error(&params) {
                return err_disp;
            }
            accept_callback_param(&params, "code")
        }
        LoopbackMode::SnowflakeExternalBrowser => {
            if let Some(err_disp) = check_callback_error(&params) {
                return err_disp;
            }
            accept_callback_param(&params, "token")
        }
    }
}

fn check_callback_error(params: &HashMap<String, String>) -> Option<LoopbackDisposition> {
    let err = params.get("error").filter(|s| !s.is_empty())?;
    Some(LoopbackDisposition::Finish {
        status: 400,
        reason: "Bad Request",
        body: HTML_AUTH_FAILED,
        outcome: Err(format_oauth_error(
            Some(err),
            params.get("error_description").map(String::as_str),
            400,
        )),
    })
}

fn accept_callback_param(params: &HashMap<String, String>, key: &str) -> LoopbackDisposition {
    match params.get(key).filter(|s| !s.is_empty()) {
        Some(value) => LoopbackDisposition::Finish {
            status: 200,
            reason: "OK",
            body: HTML_SUCCESS,
            outcome: Ok(value.clone()),
        },
        None => LoopbackDisposition::RespondAndContinue {
            status: 400,
            reason: "Bad Request",
            body: HTML_BAD_REQUEST,
        },
    }
}

async fn read_http_head(stream: &mut TcpStream) -> std::io::Result<String> {
    let mut buf = Vec::with_capacity(1024);
    let mut tmp = [0u8; 1024];
    loop {
        let n = stream.read(&mut tmp).await?;
        if n == 0 {
            break;
        }
        let take = n.min(MAX_CALLBACK_REQUEST_BYTES.saturating_sub(buf.len()));
        buf.extend_from_slice(&tmp[..take]);
        if buf.windows(4).any(|w| w == b"\r\n\r\n") || buf.len() >= MAX_CALLBACK_REQUEST_BYTES {
            break;
        }
    }
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

async fn write_http_html(
    stream: &mut TcpStream,
    status: u16,
    reason: &str,
    body: &str,
) -> std::io::Result<()> {
    let resp = if body.is_empty() {
        format!("HTTP/1.1 {status} {reason}\r\nConnection: close\r\n\r\n")
    } else {
        format!(
            "HTTP/1.1 {status} {reason}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
    };
    stream.write_all(resp.as_bytes()).await?;
    stream.flush().await?;
    let _ = stream.shutdown().await;
    Ok(())
}

fn validate_provider_config(provider: &OAuthProviderConfig) -> Result<()> {
    validate_endpoint_url(&provider.authorize_url)?;
    validate_endpoint_url(&provider.token_url)?;
    if non_empty(Some(&provider.client_id)).is_none() {
        return Err(MantaError::Auth(
            "OAuth provider client_id cannot be empty".into(),
        ));
    }
    let host = provider.redirect_host.trim();
    if !matches!(host, "127.0.0.1" | "localhost" | "[::1]") {
        return Err(MantaError::Auth(
            "OAuth redirect_host must be loopback (`127.0.0.1`, `localhost`, or `[::1]`)".into(),
        ));
    }
    if provider
        .redirect_path
        .bytes()
        .any(|b| b < 0x20 || b.is_ascii_whitespace() || matches!(b, b'?' | b'#' | b'"'))
    {
        return Err(MantaError::Auth(
            "OAuth redirect_path contains invalid characters".into(),
        ));
    }
    Ok(())
}

fn normalize_redirect_path(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "/" {
        String::new()
    } else if trimmed.starts_with('/') {
        trimmed.to_string()
    } else {
        format!("/{trimmed}")
    }
}

fn build_authorize_url(
    provider: &OAuthProviderConfig,
    pkce: &PkceChallenge,
    redirect_uri: &str,
) -> Result<String> {
    let mut query_parts: Vec<String> = Vec::new();
    let mut push_param = |k: &str, v: &str| {
        query_parts.push(format!(
            "{}={}",
            percent_encode_query(k),
            percent_encode_query(v)
        ));
    };

    push_param("response_type", "code");
    push_param("client_id", provider.client_id.trim());
    push_param("redirect_uri", redirect_uri);
    push_param("code_challenge", &pkce.code_challenge);
    push_param("code_challenge_method", pkce.code_challenge_method());
    push_param("state", &pkce.state);

    let joined_scopes: String = provider
        .scopes
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    if !joined_scopes.is_empty() {
        push_param("scope", &joined_scopes);
    }

    for (k, v) in &provider.extra_authorize_params {
        let key = k.trim();
        if !key.is_empty() {
            push_param(key, v);
        }
    }

    let sep = if provider.authorize_url.contains('?') {
        "&"
    } else {
        "?"
    };
    let full = format!("{}{sep}{}", provider.authorize_url, query_parts.join("&"));
    validate_endpoint_url(&full)?;
    Ok(full)
}

fn normalize_https_or_loopback_base(raw: &str, label: &str) -> Result<String> {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return Err(MantaError::Auth(format!("{label} cannot be empty")));
    }
    let with_scheme = if trimmed.starts_with("https://") || trimmed.starts_with("http://") {
        trimmed.to_string()
    } else {
        format!("https://{trimmed}")
    };
    if with_scheme.contains(['?', '#']) {
        return Err(MantaError::Auth(format!(
            "{label} must be a host/base URL without query or fragment"
        )));
    }
    validate_endpoint_url(&with_scheme)?;
    Ok(with_scheme)
}

fn normalize_snowflake_target(
    account: &str,
    base_url_override: Option<&str>,
) -> Result<(String, String)> {
    let raw = account.trim();
    if raw.is_empty() {
        return Err(MantaError::Auth(
            "Snowflake account identifier cannot be empty".into(),
        ));
    }
    let host_part = raw
        .strip_prefix("https://")
        .or_else(|| raw.strip_prefix("http://"))
        .unwrap_or(raw)
        .trim_end_matches('/');
    if host_part.is_empty()
        || host_part
            .bytes()
            .any(|b| b < 0x20 || b.is_ascii_whitespace() || matches!(b, b'/' | b'?' | b'#' | b'@'))
    {
        return Err(MantaError::Auth(
            "Snowflake account identifier contains invalid characters".into(),
        ));
    }

    let lower = host_part.to_ascii_lowercase();
    let account_name = host_part
        .split('.')
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or(host_part)
        .to_string();

    let base_url = match base_url_override.map(str::trim).filter(|s| !s.is_empty()) {
        Some(ovr) => normalize_https_or_loopback_base(ovr, "Snowflake base URL")?,
        None => {
            let full_host = if lower.contains(".snowflakecomputing.") {
                host_part.to_string()
            } else {
                format!("{host_part}.snowflakecomputing.com")
            };
            let url = format!("https://{full_host}");
            validate_endpoint_url(&url)?;
            url
        }
    };

    Ok((base_url, account_name))
}

fn base_snowflake_request_data(
    account_name: &str,
    username: Option<&str>,
) -> serde_json::Map<String, serde_json::Value> {
    let mut data = serde_json::Map::new();
    data.insert(
        "CLIENT_APP_ID".into(),
        serde_json::Value::String("Manta".into()),
    );
    data.insert(
        "CLIENT_APP_VERSION".into(),
        serde_json::Value::String(env!("CARGO_PKG_VERSION").into()),
    );
    data.insert(
        "ACCOUNT_NAME".into(),
        serde_json::Value::String(account_name.to_string()),
    );
    if let Some(user) = non_empty(username) {
        data.insert("LOGIN_NAME".into(), serde_json::Value::String(user.into()));
    }
    data.insert(
        "AUTHENTICATOR".into(),
        serde_json::Value::String("EXTERNALBROWSER".into()),
    );
    data
}

fn build_snowflake_login_url(base_url: &str, cfg: &SnowflakeExternalBrowserConfig) -> String {
    let mut query = Vec::new();
    for (k, val) in [
        ("warehouse", cfg.warehouse.as_deref()),
        ("roleName", cfg.role.as_deref()),
        ("databaseName", cfg.database.as_deref()),
        ("schemaName", cfg.schema.as_deref()),
    ] {
        if let Some(v) = non_empty(val) {
            query.push(format!("{k}={}", percent_encode_query(v)));
        }
    }
    if query.is_empty() {
        format!("{base_url}/session/v1/login-request")
    } else {
        format!("{base_url}/session/v1/login-request?{}", query.join("&"))
    }
}

fn strip_origin_if_absolute(raw_path: &str) -> &str {
    if let Some(after_scheme) = raw_path
        .strip_prefix("http://")
        .or_else(|| raw_path.strip_prefix("https://"))
    {
        match after_scheme.find('/') {
            Some(idx) => &after_scheme[idx..],
            None => "/",
        }
    } else {
        raw_path
    }
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    std::hint::black_box(diff) == 0
}

fn non_empty(val: Option<&str>) -> Option<&str> {
    val.map(str::trim).filter(|s| !s.is_empty())
}

fn sanitize_error_text(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(MAX_ERROR_TEXT_CHARS)
        .collect();
    cleaned.trim().to_string()
}

fn now_unix_secs() -> i64 {
    i64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs(),
    )
    .unwrap_or(0)
}

/// Unpadded URL-safe Base64 encoding (RFC 4648 §5).
fn base64url_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0];
        let b1 = *chunk.get(1).unwrap_or(&0);
        let b2 = *chunk.get(2).unwrap_or(&0);

        out.push(TABLE[(b0 >> 2) as usize] as char);
        out.push(TABLE[(((b0 & 0x03) << 4) | (b1 >> 4)) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[(((b1 & 0x0F) << 2) | (b2 >> 6)) as usize] as char);
        }
        if chunk.len() > 2 {
            out.push(TABLE[(b2 & 0x3F) as usize] as char);
        }
    }
    out
}

fn percent_encode_query(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn percent_decode_query(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                if let (Some(hi), Some(lo)) = (
                    (bytes[i + 1] as char).to_digit(16),
                    (bytes[i + 2] as char).to_digit(16),
                ) {
                    out.push(((hi << 4) | lo) as u8);
                    i += 3;
                    continue;
                }
                out.push(bytes[i]);
                i += 1;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn parse_query_pairs(query: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for pair in query.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        map.insert(percent_decode_query(k), percent_decode_query(v));
    }
    map
}

#[cfg(test)]
mod tests {
    use super::*;
    use manta_core::connection::{ConnectionConfig, EngineKind, EnvTag};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    fn now_secs() -> i64 {
        now_unix_secs()
    }

    fn test_http_client(host: &str, port: u16) -> MantaHttpClient {
        let mut cfg = ConnectionConfig::new("oauth-test", EngineKind::ClickHouse, EnvTag::Local);
        cfg.host = Some(host.into());
        cfg.port = Some(port);
        cfg.tls.enabled = false;
        MantaHttpClient::from_config_with_tunnel_port(
            &cfg,
            &ResolvedSecrets::default(),
            host,
            port,
            None,
        )
        .unwrap()
    }

    async fn read_raw_http_request(stream: &mut (impl AsyncReadExt + Unpin)) -> (String, String) {
        let mut buf = Vec::new();
        let mut tmp = [0u8; 2048];
        let mut header_end = None;
        while let Ok(n) = stream.read(&mut tmp).await {
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&tmp[..n]);
            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                header_end = Some(pos + 4);
                break;
            }
        }
        let header_end = header_end.unwrap_or(buf.len());
        let head = String::from_utf8_lossy(&buf[..header_end]).into_owned();
        let content_len = head
            .lines()
            .find_map(|line| {
                let (k, v) = line.split_once(':')?;
                k.eq_ignore_ascii_case("content-length")
                    .then(|| v.trim().parse::<usize>().ok())
                    .flatten()
            })
            .unwrap_or(0);
        while buf.len() < header_end + content_len {
            let n = stream.read(&mut tmp).await.unwrap_or(0);
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&tmp[..n]);
        }
        let body = String::from_utf8_lossy(&buf[header_end..buf.len().min(header_end + content_len)])
            .into_owned();
        (head, body)
    }

    fn parse_query_map(url: &str) -> HashMap<String, String> {
        let query = url.split_once('?').map(|(_, q)| q).unwrap_or("");
        parse_query_pairs(query)
    }

    #[test]
    fn generate_pkce_produces_rfc7636_s256_challenge_and_csrf_state() {
        // Official RFC 7636 Appendix B test vector.
        assert_eq!(
            pkce_s256_challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );

        let a = generate_pkce().unwrap();
        let b = generate_pkce().unwrap();
        assert_ne!(a.code_verifier, b.code_verifier);
        assert_ne!(a.state, b.state);
        assert_eq!(a.code_challenge_method(), "S256");

        for s in [&a.code_verifier, &a.code_challenge, &a.state] {
            assert!(s.len() >= 43, "expected length >= 43, got {}", s.len());
            assert!(!s.contains('='), "base64url must be unpadded: {s}");
            assert!(
                s.bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_')),
                "non-base64url character in {s}"
            );
        }
        assert_eq!(pkce_s256_challenge(&a.code_verifier), a.code_challenge);

        let dbg = format!("{a:?}");
        assert!(!dbg.contains(&a.code_verifier));
        assert!(!dbg.contains(&a.code_challenge));
        assert!(!dbg.contains(&a.state));
        assert!(dbg.contains("<redacted>"));
    }

    #[tokio::test]
    async fn browser_pkce_loopback_exchanges_code_and_rejects_mismatched_state() {
        let token_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let token_port = token_listener.local_addr().unwrap().port();
        let token_hits = Arc::new(AtomicUsize::new(0));
        let last_form = Arc::new(std::sync::Mutex::new(HashMap::<String, String>::new()));

        let hits_srv = token_hits.clone();
        let form_srv = last_form.clone();
        let srv = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = token_listener.accept().await else {
                    break;
                };
                let hits_srv = hits_srv.clone();
                let form_srv = form_srv.clone();
                tokio::spawn(async move {
                    let (_head, body) = read_raw_http_request(&mut sock).await;
                    hits_srv.fetch_add(1, Ordering::SeqCst);
                    let parsed = parse_query_map(&format!("?{body}"));
                    *form_srv.lock().unwrap() = parsed;
                    let json = r#"{"access_token":"tok-access-xyz","refresh_token":"tok-refresh-xyz","expires_in":3600,"token_type":"Bearer"}"#;
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{json}",
                        json.len()
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                });
            }
        });

        let http = test_http_client("127.0.0.1", token_port);
        let provider = OAuthProviderConfig::new(
            "Test Provider",
            "https://accounts.example.test/oauth/authorize",
            format!("http://127.0.0.1:{token_port}/token"),
            "test-client-id",
        )
        .with_client_secret("super-secret-client-secret")
        .with_scopes(["openid", "https://www.googleapis.com/auth/bigquery"])
        .with_extra_authorize_param("access_type", "offline");

        let provider_dbg = format!("{provider:?}");
        assert!(!provider_dbg.contains("super-secret-client-secret"));
        assert!(provider_dbg.contains("<redacted>"));

        let handle = OAuthFlowHandle::new();
        let bad_status = Arc::new(std::sync::Mutex::new(None::<u16>));
        let ok_status = Arc::new(std::sync::Mutex::new(None::<u16>));
        let seen_challenge = Arc::new(std::sync::Mutex::new(None::<String>));
        let bad_status_hook = bad_status.clone();
        let ok_status_hook = ok_status.clone();
        let seen_challenge_hook = seen_challenge.clone();
        let hits_before_good = Arc::new(AtomicUsize::new(usize::MAX));
        let hits_before_hook = hits_before_good.clone();
        let token_hits_hook = token_hits.clone();
        let client_for_hook = http.client().clone();

        let tokens = run_browser_pkce_flow_with_opener(&http, &provider, &handle, move |auth_url| {
            let params = parse_query_map(&auth_url);
            assert_eq!(params.get("response_type").map(String::as_str), Some("code"));
            assert_eq!(
                params.get("client_id").map(String::as_str),
                Some("test-client-id")
            );
            assert_eq!(
                params.get("code_challenge_method").map(String::as_str),
                Some("S256")
            );
            assert_eq!(
                params.get("access_type").map(String::as_str),
                Some("offline")
            );
            let redirect_uri = params.get("redirect_uri").unwrap().clone();
            let state = params.get("state").unwrap().clone();
            *seen_challenge_hook.lock().unwrap() = params.get("code_challenge").cloned();

            tokio::spawn(async move {
                let base_origin = redirect_uri
                    .split('/')
                    .take(3)
                    .collect::<Vec<_>>()
                    .join("/");
                let fav = client_for_hook
                    .get(format!("{base_origin}/favicon.ico"))
                    .send()
                    .await
                    .unwrap();
                assert_eq!(fav.status().as_u16(), 204);

                let bad_resp = client_for_hook
                    .get(format!("{redirect_uri}?code=evil-code&state=wrong-state"))
                    .send()
                    .await
                    .unwrap();
                *bad_status_hook.lock().unwrap() = Some(bad_resp.status().as_u16());
                hits_before_hook.store(token_hits_hook.load(Ordering::SeqCst), Ordering::SeqCst);

                let ok_resp = client_for_hook
                    .get(format!("{redirect_uri}?code=auth-code-123&state={state}"))
                    .send()
                    .await
                    .unwrap();
                *ok_status_hook.lock().unwrap() = Some(ok_resp.status().as_u16());
            });
            Ok(())
        })
        .await
        .unwrap();

        assert_eq!(*bad_status.lock().unwrap(), Some(400));
        assert_eq!(hits_before_good.load(Ordering::SeqCst), 0);
        assert_eq!(*ok_status.lock().unwrap(), Some(200));
        assert_eq!(token_hits.load(Ordering::SeqCst), 1);

        assert_eq!(tokens.access_token, "tok-access-xyz");
        assert_eq!(tokens.refresh_token.as_deref(), Some("tok-refresh-xyz"));
        assert!(tokens.expires_at > now_secs() + 3000);

        let form = last_form.lock().unwrap();
        assert_eq!(
            form.get("grant_type").map(String::as_str),
            Some("authorization_code")
        );
        assert_eq!(form.get("code").map(String::as_str), Some("auth-code-123"));
        assert_eq!(
            form.get("client_id").map(String::as_str),
            Some("test-client-id")
        );
        assert_eq!(
            form.get("client_secret").map(String::as_str),
            Some("super-secret-client-secret")
        );
        let verifier = form.get("code_verifier").unwrap();
        assert_eq!(
            Some(pkce_s256_challenge(verifier)),
            *seen_challenge.lock().unwrap()
        );

        srv.abort();
    }

    #[tokio::test]
    async fn oauth_session_single_flight_refreshes_once_and_fails_fast_when_missing_refresh_token()
    {
        let token_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let token_port = token_listener.local_addr().unwrap().port();
        let refresh_hits = Arc::new(AtomicUsize::new(0));
        let last_form = Arc::new(std::sync::Mutex::new(HashMap::<String, String>::new()));
        let return_invalid_grant = Arc::new(AtomicBool::new(false));

        let hits_srv = refresh_hits.clone();
        let form_srv = last_form.clone();
        let inv_srv = return_invalid_grant.clone();
        let srv = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = token_listener.accept().await else {
                    break;
                };
                let hits_srv = hits_srv.clone();
                let form_srv = form_srv.clone();
                let inv_srv = inv_srv.clone();
                tokio::spawn(async move {
                    let (_head, body) = read_raw_http_request(&mut sock).await;
                    let hit_num = hits_srv.fetch_add(1, Ordering::SeqCst);
                    *form_srv.lock().unwrap() = parse_query_map(&format!("?{body}"));
                    tokio::time::sleep(Duration::from_millis(25)).await;
                    if inv_srv.load(Ordering::SeqCst) {
                        let json = r#"{"error":"invalid_grant","error_description":"Token has been expired or revoked."}"#;
                        let resp = format!(
                            "HTTP/1.1 400 Bad Request\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{json}",
                            json.len()
                        );
                        let _ = sock.write_all(resp.as_bytes()).await;
                    } else if hit_num == 0 {
                        let json = r#"{"access_token":"fresh-access-1","refresh_token":"rotated-refresh-2","expires_in":3600}"#;
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{json}",
                            json.len()
                        );
                        let _ = sock.write_all(resp.as_bytes()).await;
                    } else {
                        // Simulate IdP omitting `refresh_token` on refresh (e.g., Google OAuth2).
                        let json = r#"{"access_token":"fresh-access-2","expires_in":3600}"#;
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{json}",
                            json.len()
                        );
                        let _ = sock.write_all(resp.as_bytes()).await;
                    }
                });
            }
        });

        let http = Arc::new(test_http_client("127.0.0.1", token_port));
        let provider = Arc::new(
            OAuthProviderConfig::new(
                "Test",
                "https://accounts.example.test/auth",
                format!("http://127.0.0.1:{token_port}/token"),
                "cid-1",
            )
            .with_client_secret("csec-1"),
        );

        let persist_calls = Arc::new(AtomicUsize::new(0));
        let persisted_tokens = Arc::new(std::sync::Mutex::new(Vec::<OAuthTokenSet>::new()));
        let pc = persist_calls.clone();
        let pt = persisted_tokens.clone();
        let persist_fn: TokenPersistFn = Arc::new(move |tokens| {
            pc.fetch_add(1, Ordering::SeqCst);
            pt.lock().unwrap().push(tokens);
            Ok(())
        });

        let session = Arc::new(OAuthSession::new(
            OAuthTokenSet {
                access_token: "stale-access".into(),
                refresh_token: Some("rt-initial".into()),
                expires_at: now_secs() + 30,
            },
            Some(persist_fn),
        ));

        let dbg = format!("{session:?}");
        assert!(!dbg.contains("stale-access"));
        assert!(!dbg.contains("rt-initial"));
        assert!(dbg.contains("<redacted>"));

        let mut tasks = Vec::new();
        for _ in 0..5 {
            let s = session.clone();
            let h = http.clone();
            let p = provider.clone();
            tasks.push(tokio::spawn(async move { s.valid_access_token(&h, &p).await }));
        }
        for t in tasks {
            let tok = t.await.unwrap().unwrap();
            assert_eq!(tok, "fresh-access-1");
        }

        assert_eq!(refresh_hits.load(Ordering::SeqCst), 1);
        assert_eq!(persist_calls.load(Ordering::SeqCst), 1);
        {
            let saved = persisted_tokens.lock().unwrap();
            assert_eq!(saved[0].access_token, "fresh-access-1");
            assert_eq!(saved[0].refresh_token.as_deref(), Some("rotated-refresh-2"));
        }
        {
            let form = last_form.lock().unwrap();
            assert_eq!(
                form.get("grant_type").map(String::as_str),
                Some("refresh_token")
            );
            assert_eq!(
                form.get("refresh_token").map(String::as_str),
                Some("rt-initial")
            );
            assert_eq!(form.get("client_id").map(String::as_str), Some("cid-1"));
            assert_eq!(
                form.get("client_secret").map(String::as_str),
                Some("csec-1")
            );
        }

        // Subsequent call reuses cached fresh token without hitting server.
        let tok6 = session.valid_access_token(&http, &provider).await.unwrap();
        assert_eq!(tok6, "fresh-access-1");
        assert_eq!(refresh_hits.load(Ordering::SeqCst), 1);

        // Single-flight 401 refresh preserves existing refresh_token when omitted by server.
        let tok7 = session
            .refresh_after_unauthorized(&http, &provider, "fresh-access-1")
            .await
            .unwrap();
        assert_eq!(tok7, "fresh-access-2");
        assert_eq!(refresh_hits.load(Ordering::SeqCst), 2);
        assert_eq!(
            session.snapshot().await.refresh_token.as_deref(),
            Some("rotated-refresh-2")
        );
        // Second caller reporting the old token skips duplicate refresh.
        let tok8 = session
            .refresh_after_unauthorized(&http, &provider, "fresh-access-1")
            .await
            .unwrap();
        assert_eq!(tok8, "fresh-access-2");
        assert_eq!(refresh_hits.load(Ordering::SeqCst), 2);

        // Missing refresh_token fails fast with MantaError::Auth without hitting server or browser.
        let no_rt_session = OAuthSession::new(
            OAuthTokenSet {
                access_token: "expired-access".into(),
                refresh_token: None,
                expires_at: now_secs() - 10,
            },
            None,
        );
        let err = no_rt_session
            .valid_access_token(&http, &provider)
            .await
            .unwrap_err();
        assert!(matches!(err, MantaError::Auth(_)), "{err:?}");
        assert_eq!(refresh_hits.load(Ordering::SeqCst), 2);

        // `invalid_grant` fails fast with MantaError::Auth and never leaks tokens/secrets.
        return_invalid_grant.store(true, Ordering::SeqCst);
        let revoked_session = OAuthSession::new(
            OAuthTokenSet {
                access_token: "expired-access".into(),
                refresh_token: Some("secret-revoked-rt".into()),
                expires_at: now_secs() - 10,
            },
            None,
        );
        let rev_err = revoked_session
            .valid_access_token(&http, &provider)
            .await
            .unwrap_err();
        assert!(matches!(rev_err, MantaError::Auth(_)), "{rev_err:?}");
        let rev_msg = format!("{rev_err} | {rev_err:?}");
        assert!(!rev_msg.contains("secret-revoked-rt"));
        assert!(!rev_msg.contains("csec-1"));

        // `OAuthSession::from_secrets` validates presence of tokens.
        assert!(OAuthSession::from_secrets(&ResolvedSecrets::default(), None).is_err());
        let from_rt_only = OAuthSession::from_secrets(
            &ResolvedSecrets {
                oauth_refresh_token: Some("only-rt".into()),
                ..Default::default()
            },
            None,
        )
        .unwrap();
        assert_eq!(
            from_rt_only.snapshot().await.refresh_token.as_deref(),
            Some("only-rt")
        );

        srv.abort();
    }

    #[tokio::test]
    async fn snowflake_external_browser_flow_exchanges_sso_token_and_redacts_secrets() {
        let sf_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let sf_port = sf_listener.local_addr().unwrap().port();
        let seen_login_body = Arc::new(std::sync::Mutex::new(None::<serde_json::Value>));
        let login_body_srv = seen_login_body.clone();

        let srv = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = sf_listener.accept().await else {
                    break;
                };
                let login_body_srv = login_body_srv.clone();
                let sf_port_inner = sf_port;
                tokio::spawn(async move {
                    let (head, body) = read_raw_http_request(&mut sock).await;
                    let first_line = head.lines().next().unwrap_or("");
                    if first_line.starts_with("POST /session/authenticator-request ") {
                        let req: serde_json::Value = serde_json::from_str(&body).unwrap();
                        let cb_port = req["data"]["BROWSER_MODE_REDIRECT_PORT"]
                            .as_str()
                            .unwrap()
                            .to_string();
                        assert_eq!(req["data"]["AUTHENTICATOR"], "EXTERNALBROWSER");
                        assert_eq!(req["data"]["ACCOUNT_NAME"], "xy12345");
                        let json = serde_json::json!({
                            "data": {
                                "ssoUrl": format!("http://127.0.0.1:{sf_port_inner}/idp?cb={cb_port}"),
                                "proofKey": "sf-proof-key-secret"
                            },
                            "code": null,
                            "message": null,
                            "success": true
                        })
                        .to_string();
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{json}",
                            json.len()
                        );
                        let _ = sock.write_all(resp.as_bytes()).await;
                    } else if first_line.starts_with("POST /session/v1/login-request") {
                        let req: serde_json::Value = serde_json::from_str(&body).unwrap();
                        *login_body_srv.lock().unwrap() = Some(req);
                        let json = serde_json::json!({
                            "data": {
                                "token": "sf-session-token-secret",
                                "masterToken": "sf-master-token-secret",
                                "validityInSeconds": 3600,
                                "masterValidityInSeconds": 14400,
                                "idToken": "sf-id-token-secret"
                            },
                            "code": null,
                            "message": null,
                            "success": true
                        })
                        .to_string();
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{json}",
                            json.len()
                        );
                        let _ = sock.write_all(resp.as_bytes()).await;
                    }
                });
            }
        });

        let http = test_http_client("127.0.0.1", sf_port);
        let cfg = SnowflakeExternalBrowserConfig {
            account: "xy12345".into(),
            username: Some("alice".into()),
            warehouse: Some("COMPUTE_WH".into()),
            role: Some("ANALYST".into()),
            database: None,
            schema: None,
            redirect_port: None,
            base_url_override: Some(format!("http://127.0.0.1:{sf_port}")),
        };
        let handle = OAuthFlowHandle::new();
        let client_for_hook = http.client().clone();

        let tokens = run_snowflake_external_browser_flow_with_opener(
            &http,
            &cfg,
            &handle,
            move |sso_url| {
                let q = parse_query_map(&sso_url);
                let cb_port = q.get("cb").unwrap().clone();
                tokio::spawn(async move {
                    let resp = client_for_hook
                        .get(format!("http://127.0.0.1:{cb_port}/?token=sf-one-time-tok"))
                        .send()
                        .await
                        .unwrap();
                    assert_eq!(resp.status().as_u16(), 200);
                });
                Ok(())
            },
        )
        .await
        .unwrap();

        assert_eq!(tokens.session_token, "sf-session-token-secret");
        assert_eq!(tokens.master_token, "sf-master-token-secret");
        assert_eq!(tokens.id_token.as_deref(), Some("sf-id-token-secret"));

        let dbg = format!("{tokens:?}");
        assert!(!dbg.contains("sf-session-token-secret"));
        assert!(!dbg.contains("sf-master-token-secret"));
        assert!(!dbg.contains("sf-id-token-secret"));
        assert!(dbg.contains("<redacted>"));

        let oauth_set = tokens.into_oauth_token_set();
        assert_eq!(oauth_set.access_token, "sf-session-token-secret");
        assert_eq!(
            oauth_set.refresh_token.as_deref(),
            Some("sf-master-token-secret")
        );

        let login = seen_login_body.lock().unwrap().clone().unwrap();
        assert_eq!(login["data"]["TOKEN"], "sf-one-time-tok");
        assert_eq!(login["data"]["PROOF_KEY"], "sf-proof-key-secret");
        assert_eq!(login["data"]["LOGIN_NAME"], "alice");

        srv.abort();
    }

    #[tokio::test]
    async fn browser_pkce_flow_honors_cancellation_handle() {
        let http = test_http_client("127.0.0.1", 8080);
        let provider = OAuthProviderConfig::new(
            "Cancel Test",
            "https://accounts.example.test/authorize",
            "https://accounts.example.test/token",
            "cid",
        );
        let handle = OAuthFlowHandle::new();
        let cancel_trigger = handle.clone();
        let err = run_browser_pkce_flow_with_opener(&http, &provider, &handle, move |_url| {
            cancel_trigger.cancel();
            Ok(())
        })
        .await
        .unwrap_err();
        assert!(matches!(err, MantaError::Cancelled), "{err:?}");
    }

    #[tokio::test]
    async fn browser_pkce_flow_times_out_when_callback_never_arrives() {
        let http = test_http_client("127.0.0.1", 8080);
        let provider = OAuthProviderConfig::new(
            "Timeout Test",
            "https://accounts.example.test/authorize",
            "https://accounts.example.test/token",
            "cid",
        );
        let timeout_handle = OAuthFlowHandle::new();
        let to_err = run_browser_pkce_flow_with_timeout(
            &http,
            &provider,
            &timeout_handle,
            Duration::from_millis(30),
            |_url| Ok(()),
        )
        .await
        .unwrap_err();
        assert!(matches!(to_err, MantaError::Auth(_)), "{to_err:?}");
    }

    #[tokio::test]
    async fn browser_pkce_loopback_succeeds_promptly_while_idle_socket_is_open() {
        let token_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let token_port = token_listener.local_addr().unwrap().port();
        let srv = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = token_listener.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let (_head, _body) = read_raw_http_request(&mut sock).await;
                    let json = r#"{"access_token":"tok-concurrent","refresh_token":"rt-concurrent","expires_in":3600}"#;
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{json}",
                        json.len()
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                });
            }
        });

        let http = test_http_client("127.0.0.1", token_port);
        let provider = OAuthProviderConfig::new(
            "Concurrent Test",
            "https://accounts.example.test/oauth/authorize",
            format!("http://127.0.0.1:{token_port}/token"),
            "cid-concurrent",
        );

        let handle = OAuthFlowHandle::new();
        let idle_socket: Arc<tokio::sync::Mutex<Option<TcpStream>>> =
            Arc::new(tokio::sync::Mutex::new(None));
        let idle_for_hook = idle_socket.clone();
        let client_for_hook = http.client().clone();

        let started = std::time::Instant::now();
        // Use a 3s flow timeout (< 5s CALLBACK_SOCKET_READ_TIMEOUT) so any head-of-line
        // blocking on the idle socket fails deterministically.
        let tokens = run_browser_pkce_flow_with_timeout(
            &http,
            &provider,
            &handle,
            Duration::from_secs(3),
            move |auth_url| {
                let params = parse_query_map(&auth_url);
                let redirect_uri = params.get("redirect_uri").unwrap().clone();
                let state = params.get("state").unwrap().clone();
                let authority = redirect_uri
                    .strip_prefix("http://")
                    .unwrap()
                    .split('/')
                    .next()
                    .unwrap()
                    .to_string();

                tokio::spawn(async move {
                    // Connect an idle socket (simulating a browser speculative preconnect) and
                    // keep it open without sending any bytes.
                    let idle = TcpStream::connect(&authority).await.unwrap();
                    *idle_for_hook.lock().await = Some(idle);
                    tokio::time::sleep(Duration::from_millis(50)).await;

                    let resp = client_for_hook
                        .get(format!("{redirect_uri}?code=concurrent-code&state={state}"))
                        .send()
                        .await
                        .unwrap();
                    assert_eq!(resp.status().as_u16(), 200);
                });
                Ok(())
            },
        )
        .await
        .unwrap();

        let elapsed = started.elapsed();
        assert_eq!(tokens.access_token, "tok-concurrent");
        assert_eq!(tokens.refresh_token.as_deref(), Some("rt-concurrent"));
        assert!(
            elapsed < Duration::from_secs(2),
            "loopback callback stalled behind idle socket for {elapsed:?}"
        );
        assert!(idle_socket.lock().await.is_some());

        drop(idle_socket);
        srv.abort();
    }

    #[tokio::test]
    async fn browser_pkce_loopback_cancels_promptly_with_idle_socket_connected() {
        let http = test_http_client("127.0.0.1", 8080);
        let provider = OAuthProviderConfig::new(
            "Async Cancel Test",
            "https://accounts.example.test/authorize",
            "https://accounts.example.test/token",
            "cid-cancel",
        );

        let handle = OAuthFlowHandle::new();
        let handle_for_hook = handle.clone();
        let idle_socket: Arc<tokio::sync::Mutex<Option<TcpStream>>> =
            Arc::new(tokio::sync::Mutex::new(None));
        let idle_for_hook = idle_socket.clone();

        let started = std::time::Instant::now();
        let err = run_browser_pkce_flow_with_timeout(
            &http,
            &provider,
            &handle,
            Duration::from_secs(10),
            move |auth_url| {
                let params = parse_query_map(&auth_url);
                let redirect_uri = params.get("redirect_uri").unwrap().clone();
                let authority = redirect_uri
                    .strip_prefix("http://")
                    .unwrap()
                    .split('/')
                    .next()
                    .unwrap()
                    .to_string();

                tokio::spawn(async move {
                    let idle = TcpStream::connect(&authority).await.unwrap();
                    *idle_for_hook.lock().await = Some(idle);
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    handle_for_hook.cancel();
                });
                Ok(())
            },
        )
        .await
        .unwrap_err();

        let elapsed = started.elapsed();
        assert!(matches!(err, MantaError::Cancelled), "{err:?}");
        assert!(
            elapsed < Duration::from_secs(2),
            "cancellation stalled behind idle socket for {elapsed:?}"
        );
        drop(idle_socket);
    }

    #[tokio::test]
    async fn databricks_oidc_discovery_and_fallback_and_provider_presets() {
        let dbx_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let dbx_port = dbx_listener.local_addr().unwrap().port();
        let return_404 = Arc::new(AtomicBool::new(false));
        let r404 = return_404.clone();
        let srv = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = dbx_listener.accept().await else {
                    break;
                };
                let r404 = r404.clone();
                tokio::spawn(async move {
                    let _ = read_raw_http_request(&mut sock).await;
                    if r404.load(Ordering::SeqCst) {
                        let _ = sock
                            .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                            .await;
                    } else {
                        let json = r#"{"authorization_endpoint":"https://dbx.example.test/custom/auth","token_endpoint":"https://dbx.example.test/custom/token"}"#;
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{json}",
                            json.len()
                        );
                        let _ = sock.write_all(resp.as_bytes()).await;
                    }
                });
            }
        });

        let dbx_http = test_http_client("127.0.0.1", dbx_port);
        let discovered = OAuthProviderConfig::discover_databricks(
            &dbx_http,
            &format!("http://127.0.0.1:{dbx_port}"),
            None,
            None,
            None,
        )
        .await
        .unwrap();
        assert_eq!(
            discovered.authorize_url,
            "https://dbx.example.test/custom/auth"
        );
        assert_eq!(discovered.token_url, "https://dbx.example.test/custom/token");
        assert_eq!(discovered.client_id, "databricks-cli");
        assert_eq!(discovered.redirect_host, "localhost");
        assert_eq!(discovered.redirect_port, Some(8020));
        assert_eq!(
            discovered.scopes,
            vec!["all-apis".to_string(), "offline_access".to_string()]
        );

        return_404.store(true, Ordering::SeqCst);
        let fallback = OAuthProviderConfig::discover_databricks(
            &dbx_http,
            &format!("http://127.0.0.1:{dbx_port}"),
            Some("custom-cid"),
            Some("custom-sec"),
            Some(9090),
        )
        .await
        .unwrap();
        assert_eq!(
            fallback.authorize_url,
            format!("http://127.0.0.1:{dbx_port}/oidc/v1/authorize")
        );
        assert_eq!(
            fallback.token_url,
            format!("http://127.0.0.1:{dbx_port}/oidc/v1/token")
        );
        assert_eq!(fallback.client_id, "custom-cid");
        assert_eq!(fallback.client_secret.as_deref(), Some("custom-sec"));
        assert_eq!(fallback.redirect_port, Some(9090));
        srv.abort();

        let bq_ok = OAuthProviderConfig::bigquery(Some("bq-cid"), Some("bq-secret")).unwrap();
        assert_eq!(bq_ok.client_id, "bq-cid");
        assert_eq!(bq_ok.client_secret.as_deref(), Some("bq-secret"));
        assert!(OAuthProviderConfig::bigquery(Some("bq-cid"), None).is_err());

        let sf_oauth = OAuthProviderConfig::snowflake(
            "xy12345.us-east-1",
            "sf-cid",
            Some("sf-sec"),
            Some("session:role:ANALYST"),
            Some(8085),
        )
        .unwrap();
        assert_eq!(
            sf_oauth.authorize_url,
            "https://xy12345.us-east-1.snowflakecomputing.com/oauth/authorize"
        );
        assert_eq!(
            sf_oauth.token_url,
            "https://xy12345.us-east-1.snowflakecomputing.com/oauth/token-request"
        );
        assert_eq!(sf_oauth.scopes, vec!["session:role:ANALYST".to_string()]);
        assert_eq!(sf_oauth.redirect_port, Some(8085));
    }

    #[tokio::test]
    async fn snowflake_external_browser_rejects_unsafe_sso_url_and_surfaces_auth_errors() {
        let sf_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let sf_port = sf_listener.local_addr().unwrap().port();
        let mode = Arc::new(AtomicUsize::new(0));
        let mode_srv = mode.clone();

        let srv = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = sf_listener.accept().await else {
                    break;
                };
                let mode_srv = mode_srv.clone();
                tokio::spawn(async move {
                    let (_head, _body) = read_raw_http_request(&mut sock).await;
                    let json = if mode_srv.load(Ordering::SeqCst) == 0 {
                        serde_json::json!({
                            "data": {
                                "ssoUrl": "javascript:alert(1)",
                                "proofKey": "secret-proof"
                            },
                            "success": true
                        })
                        .to_string()
                    } else {
                        serde_json::json!({
                            "data": null,
                            "code": "390100",
                            "message": "Incorrect username or password",
                            "success": false
                        })
                        .to_string()
                    };
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{json}",
                        json.len()
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                });
            }
        });

        let http = test_http_client("127.0.0.1", sf_port);
        let cfg = SnowflakeExternalBrowserConfig {
            account: "xy12345".into(),
            username: None,
            warehouse: None,
            role: None,
            database: None,
            schema: None,
            redirect_port: None,
            base_url_override: Some(format!("http://127.0.0.1:{sf_port}")),
        };
        let opener_called = Arc::new(AtomicBool::new(false));
        let oc = opener_called.clone();
        let err = run_snowflake_external_browser_flow_with_opener(
            &http,
            &cfg,
            &OAuthFlowHandle::new(),
            move |_| {
                oc.store(true, Ordering::SeqCst);
                Ok(())
            },
        )
        .await
        .unwrap_err();
        assert!(matches!(err, MantaError::Auth(_)), "{err:?}");
        assert!(!opener_called.load(Ordering::SeqCst));

        mode.store(1, Ordering::SeqCst);
        let err2 = run_snowflake_external_browser_flow_with_opener(
            &http,
            &cfg,
            &OAuthFlowHandle::new(),
            |_| Ok(()),
        )
        .await
        .unwrap_err();
        assert!(matches!(err2, MantaError::Auth(_)), "{err2:?}");
        assert!(err2.to_string().contains("390100"));
        assert!(err2.to_string().contains("Incorrect username"));

        srv.abort();
    }

    #[tokio::test]
    async fn browser_pkce_loopback_binds_and_exchanges_on_ipv6_loopback_when_supported() {
        let ipv6_available = TcpListener::bind((std::net::Ipv6Addr::LOCALHOST, 0))
            .await
            .is_ok();

        let token_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let token_port = token_listener.local_addr().unwrap().port();
        let srv = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = token_listener.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let _ = read_raw_http_request(&mut sock).await;
                    let json = r#"{"access_token":"tok-v6","refresh_token":"rt-v6","expires_in":3600}"#;
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{json}",
                        json.len()
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                });
            }
        });

        let http = test_http_client("127.0.0.1", token_port);
        let provider = OAuthProviderConfig::new(
            "IPv6 Loopback Provider",
            "https://accounts.example.test/oauth/authorize",
            format!("http://127.0.0.1:{token_port}/token"),
            "cid-v6",
        )
        .with_redirect_host("[::1]");

        let handle = OAuthFlowHandle::new();
        if ipv6_available {
            let client_for_hook = http.client().clone();
            let tokens = run_browser_pkce_flow_with_timeout(
                &http,
                &provider,
                &handle,
                Duration::from_secs(2),
                move |auth_url| {
                    let params = parse_query_map(&auth_url);
                    let redirect_uri = params.get("redirect_uri").unwrap().clone();
                    let state = params.get("state").unwrap().clone();
                    assert!(
                        redirect_uri.starts_with("http://[::1]:"),
                        "expected IPv6 loopback redirect_uri, got {redirect_uri}"
                    );
                    tokio::spawn(async move {
                        let resp = client_for_hook
                            .get(format!("{redirect_uri}?code=v6-code&state={state}"))
                            .send()
                            .await
                            .unwrap();
                        assert_eq!(resp.status().as_u16(), 200);
                    });
                    Ok(())
                },
            )
            .await
            .unwrap();
            assert_eq!(tokens.access_token, "tok-v6");
            assert_eq!(tokens.refresh_token.as_deref(), Some("rt-v6"));
        } else {
            let err = run_browser_pkce_flow_with_timeout(
                &http,
                &provider,
                &handle,
                Duration::from_millis(50),
                |_url| Ok(()),
            )
            .await
            .unwrap_err();
            assert!(matches!(err, MantaError::Connection(_)), "{err:?}");
            assert!(err.to_string().contains("::1"), "{err}");
        }

        srv.abort();
    }

    #[test]
    fn windows_cmd_start_raw_args_avoids_escaped_empty_title_quotes() {
        let (title, target) =
            windows_cmd_start_raw_args("https://accounts.example.com/auth?a=1&b=2");
        assert_eq!(title, "\"\"");
        assert!(!title.contains('\\'));
        assert_eq!(target, "\"https://accounts.example.com/auth?a=1&b=2\"");
    }

    #[test]
    fn validate_endpoint_url_rejects_non_loopback_http_and_unsafe_schemes() {
        assert!(validate_endpoint_url("https://accounts.google.com/o/oauth2/v2/auth").is_ok());
        assert!(validate_endpoint_url("http://127.0.0.1:8020/callback").is_ok());
        assert!(validate_endpoint_url("http://localhost:8020").is_ok());
        assert!(validate_endpoint_url("http://evil.example.com/auth").is_err());
        assert!(validate_endpoint_url("http://localhost.evil.com/auth").is_err());
        assert!(validate_endpoint_url("javascript:alert(1)").is_err());
        assert!(validate_endpoint_url("file:///etc/passwd").is_err());
        assert!(validate_endpoint_url("https://example.com/auth\"bad").is_err());
        assert!(validate_endpoint_url("https://example.com/auth\nbad").is_err());
        assert!(open_system_browser("javascript:alert(1)").is_err());
    }
}
