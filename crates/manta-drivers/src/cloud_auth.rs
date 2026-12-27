//! Cloud authentication & discovery:
//! - AWS RDS / Aurora IAM authentication token signing (SigV4 presigned token via `ring`
//!   HMAC-SHA256, with AWS CLI fallback for SSO/IMDS/AssumeRole profiles).
//! - Amazon Redshift & Redshift Serverless temporary IAM credentials (`GetClusterCredentials`,
//!   `GetClusterCredentialsWithIAM`, and `RedshiftServerless.GetCredentials` via SigV4 HTTPS
//!   through `MantaHttpClient`, with AWS CLI fallback).
//! - AWS RDS / Aurora instance discovery from AWS CLI profiles (`aws rds describe-db-instances`).
//! - Ready-to-run `TunnelCommandConfig` presets for Google Cloud SQL Auth Proxy and
//!   Cloudflare Access (`cloudflared access tcp`).

use std::collections::BTreeMap;
use std::fmt;
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use manta_core::connection::{
    AwsAuthMode, AwsIamAuthConfig, ConnectionConfig, EngineKind, EngineOptions, EnvTag,
    ResolvedSecrets, TlsConfig, TunnelCommandConfig, default_tunnel_ready_timeout_secs,
};
use manta_core::{MantaError, Result};
use ring::digest::{SHA256, digest};
use ring::hmac;
use ring::rand::SystemRandom;
use ring::signature::{RSA_PKCS1_SHA256, RsaKeyPair};
use serde::Deserialize;

const RDS_TOKEN_EXPIRES_SECS: u32 = 900;

/// Static or session AWS credentials for SigV4 signing.
#[derive(Clone, PartialEq, Eq)]
pub struct AwsCredentials {
    pub access_key_id: String,
    pub secret_access_key: String,
    pub session_token: Option<String>,
}

impl fmt::Debug for AwsCredentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AwsCredentials")
            .field("access_key_id", &self.access_key_id)
            .field("secret_access_key", &"<redacted>")
            .field(
                "session_token",
                &self.session_token.as_ref().map(|_| "<redacted>"),
            )
            .finish()
    }
}

/// Discovered AWS RDS / Aurora database instance ready to import as a Manta connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredRdsInstance {
    pub identifier: String,
    pub engine: EngineKind,
    pub raw_engine: String,
    pub host: String,
    pub port: u16,
    pub username: Option<String>,
    pub database: Option<String>,
    pub region: String,
    pub iam_auth_enabled: bool,
    pub status: String,
}

impl DiscoveredRdsInstance {
    /// Converts this discovered RDS/Aurora instance into a TLS-enabled `ConnectionConfig`.
    pub fn to_connection_config(&self, use_iam: bool, aws_profile: Option<String>) -> ConnectionConfig {
        let env_tag = if self.identifier.to_ascii_lowercase().contains("prod") {
            EnvTag::Prod
        } else if self.identifier.to_ascii_lowercase().contains("stag") {
            EnvTag::Staging
        } else {
            EnvTag::Local
        };
        let mut cfg = ConnectionConfig::new(self.identifier.clone(), self.engine, env_tag);
        cfg.host = Some(self.host.clone());
        cfg.port = Some(self.port);
        cfg.username = self.username.clone();
        cfg.default_database = self.database.clone();
        cfg.tls = TlsConfig {
            enabled: true,
            ..Default::default()
        };
        cfg.group = Some("AWS RDS".into());
        cfg.tags = vec!["aws".into(), self.region.clone()];
        if use_iam {
            cfg.aws_iam = Some(AwsIamAuthConfig {
                region: self.region.clone(),
                profile: aws_profile,
            });
        }
        cfg
    }
}

/// Builds a `TunnelCommandConfig` for Google Cloud SQL Auth Proxy.
pub fn cloud_sql_proxy_tunnel(
    instance_connection_name: &str,
    local_port: u16,
    credentials_file: Option<&str>,
) -> Result<TunnelCommandConfig> {
    let inst = instance_connection_name.trim();
    if inst.is_empty() {
        return Err(MantaError::Connection(
            "Cloud SQL instance connection name (project:region:instance) is required".into(),
        ));
    }
    let mut cmd = format!("cloud-sql-proxy {inst} --port {local_port}");
    if let Some(cred) = credentials_file.map(str::trim).filter(|s| !s.is_empty()) {
        cmd.push_str(&format!(" --credentials-file \"{cred}\""));
    }
    Ok(TunnelCommandConfig {
        command: cmd,
        local_port: Some(local_port),
        ready_timeout_secs: default_tunnel_ready_timeout_secs(),
    })
}

/// Builds a `TunnelCommandConfig` for Cloudflare Access TCP tunnel (`cloudflared access tcp`).
pub fn cloudflare_access_tunnel(hostname: &str, local_port: u16) -> Result<TunnelCommandConfig> {
    let host = hostname.trim();
    if host.is_empty() {
        return Err(MantaError::Connection(
            "Cloudflare Access hostname is required".into(),
        ));
    }
    Ok(TunnelCommandConfig {
        command: format!("cloudflared access tcp --hostname {host} --url 127.0.0.1:{local_port}"),
        local_port: Some(local_port),
        ready_timeout_secs: default_tunnel_ready_timeout_secs(),
    })
}

/// Generates a 15-minute AWS RDS IAM authentication token for `(host, port, username, region)`.
///
/// Prefers direct SigV4 signing from AWS env vars or `~/.aws/credentials` (zero subprocess
/// latency), falling back to `aws rds generate-db-auth-token` for SSO / AssumeRole profiles.
pub fn generate_rds_iam_auth_token(
    host: &str,
    port: u16,
    username: &str,
    iam: &AwsIamAuthConfig,
) -> Result<String> {
    let region = iam.region.trim();
    if region.is_empty() {
        return Err(MantaError::Auth("AWS IAM region cannot be empty".into()));
    }
    if host.trim().is_empty() || username.trim().is_empty() {
        return Err(MantaError::Auth(
            "AWS IAM auth requires both host and database username".into(),
        ));
    }

    if let Some(creds) = load_aws_credentials(iam.profile.as_deref()) {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        return Ok(sign_rds_iam_token(host, port, username, region, &creds, now));
    }

    // Fallback to AWS CLI for SSO / IAM Identity Center / EC2 IMDS / AssumeRole profiles.
    let mut cmd = Command::new("aws");
    if let Some(profile) = iam.profile.as_deref().map(str::trim).filter(|p| !p.is_empty()) {
        cmd.args(["--profile", profile]);
    }
    let port_str = port.to_string();
    let out = cmd
        .args([
            "rds",
            "generate-db-auth-token",
            "--hostname",
            host,
            "--port",
            &port_str,
            "--region",
            region,
            "--username",
            username,
        ])
        .output()
        .map_err(|e| {
            MantaError::Auth(format!(
                "No AWS credentials found in env/~/.aws/credentials and `aws` CLI failed: {e}"
            ))
        })?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(MantaError::Auth(format!(
            "`aws rds generate-db-auth-token` failed: {}",
            stderr.trim()
        )));
    }
    let token = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if token.is_empty() {
        return Err(MantaError::Auth(
            "`aws rds generate-db-auth-token` returned an empty token".into(),
        ));
    }
    Ok(token)
}

/// Pure SigV4 presigned URL signer for AWS RDS IAM authentication (service `rds-db`).
pub fn sign_rds_iam_token(
    host: &str,
    port: u16,
    username: &str,
    region: &str,
    creds: &AwsCredentials,
    unix_secs: u64,
) -> String {
    let (date_stamp, amz_date) = format_amz_timestamps(unix_secs);
    let credential_scope = format!("{date_stamp}/{region}/rds-db/aws4_request");
    let credential = format!("{}/{credential_scope}", creds.access_key_id);
    let authority = format!("{host}:{port}");

    let mut params: BTreeMap<&str, String> = BTreeMap::new();
    params.insert("Action", "connect".into());
    params.insert("DBUser", username.into());
    params.insert("X-Amz-Algorithm", "AWS4-HMAC-SHA256".into());
    params.insert("X-Amz-Credential", credential);
    params.insert("X-Amz-Date", amz_date.clone());
    params.insert("X-Amz-Expires", RDS_TOKEN_EXPIRES_SECS.to_string());
    params.insert("X-Amz-SignedHeaders", "host".into());
    if let Some(ref tok) = creds.session_token {
        params.insert("X-Amz-Security-Token", tok.clone());
    }

    let canonical_query = params
        .iter()
        .map(|(k, v)| format!("{}={}", aws_uri_encode(k), aws_uri_encode(v)))
        .collect::<Vec<_>>()
        .join("&");

    let empty_payload_hash = hex_lower(digest(&SHA256, b"").as_ref());
    let canonical_request =
        format!("GET\n/\n{canonical_query}\nhost:{authority}\n\nhost\n{empty_payload_hash}");
    let req_hash = hex_lower(digest(&SHA256, canonical_request.as_bytes()).as_ref());
    let string_to_sign =
        format!("AWS4-HMAC-SHA256\n{amz_date}\n{credential_scope}\n{req_hash}");

    let k_signing = derive_sigv4_signing_key(
        &creds.secret_access_key,
        &date_stamp,
        region,
        "rds-db",
    );
    let signature = hex_lower(&hmac_sha256(&k_signing, string_to_sign.as_bytes()));

    format!("{authority}/?{canonical_query}&X-Amz-Signature={signature}")
}

/// Signed AWS SigV4 HTTP request produced by [`sign_aws_v4_request`].
#[derive(Clone, PartialEq, Eq)]
pub struct SignedAwsRequest {
    pub method: String,
    pub url: String,
    pub host: String,
    pub headers: Vec<(String, String)>,
    pub body: String,
}

impl fmt::Debug for SignedAwsRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SignedAwsRequest")
            .field("method", &self.method)
            .field("url", &self.url)
            .field("host", &self.host)
            .field("headers_len", &self.headers.len())
            .field("body_len", &self.body.len())
            .finish()
    }
}

/// Signs an HTTP request using AWS SigV4 header authentication (`AWS4-HMAC-SHA256`).
#[allow(clippy::too_many_arguments)]
pub fn sign_aws_v4_request(
    method: &str,
    url: &str,
    host: &str,
    region: &str,
    service: &str,
    content_type: &str,
    extra_headers: &[(&str, &str)],
    body: &str,
    creds: &AwsCredentials,
    unix_secs: u64,
) -> Result<SignedAwsRequest> {
    validate_aws_region(region)?;
    if url.contains('?') {
        return Err(MantaError::Auth(
            "SigV4 header signer does not accept query strings in URL".into(),
        ));
    }
    let canonical_uri = extract_url_path(url);

    let session_token = creds
        .session_token
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty());

    let mut sign_map: BTreeMap<String, String> = BTreeMap::new();
    sign_map.insert("content-type".into(), content_type.trim().to_string());
    sign_map.insert("host".into(), host.trim().to_string());
    if let Some(tok) = session_token {
        sign_map.insert("x-amz-security-token".into(), tok.to_string());
    }
    for (k, v) in extra_headers {
        sign_map.insert(k.to_ascii_lowercase(), normalize_header_value(v));
    }

    let payload_hash = hex_lower(digest(&SHA256, body.as_bytes()).as_ref());
    let (amz_date, authorization) = compute_sigv4_headers(
        method,
        &canonical_uri,
        "",
        &mut sign_map,
        &payload_hash,
        region,
        service,
        creds,
        unix_secs,
    );

    let mut headers = Vec::with_capacity(sign_map.len() + 1);
    headers.push(("Content-Type".to_string(), content_type.trim().to_string()));
    headers.push(("X-Amz-Date".to_string(), amz_date));
    if let Some(tok) = session_token {
        headers.push(("X-Amz-Security-Token".to_string(), tok.to_string()));
    }
    for (k, v) in extra_headers {
        headers.push(((*k).to_string(), v.trim().to_string()));
    }
    headers.push(("Authorization".to_string(), authorization));

    Ok(SignedAwsRequest {
        method: method.to_string(),
        url: url.to_string(),
        host: host.trim().to_string(),
        headers,
        body: body.to_string(),
    })
}

/// Signs an arbitrary AWS HTTP request (e.g. Amazon Athena JSON-RPC 1.1) using AWS SigV4.
///
/// Returns the merged headers to attach to the request (`X-Amz-Date`, `X-Amz-Content-Sha256`,
/// optional `X-Amz-Security-Token`, `Authorization`, plus caller-supplied `headers`).
pub fn sign_aws_http_request(
    creds: &AwsCredentials,
    region: &str,
    service: &str,
    method: &str,
    url: &str,
    headers: &[(String, String)],
    body: &[u8],
) -> Result<Vec<(String, String)>> {
    let unix_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    sign_aws_http_request_at(creds, region, service, method, url, headers, body, unix_secs)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn sign_aws_http_request_at(
    creds: &AwsCredentials,
    region: &str,
    service: &str,
    method: &str,
    url: &str,
    headers: &[(String, String)],
    body: &[u8],
    unix_secs: u64,
) -> Result<Vec<(String, String)>> {
    validate_aws_region(region)?;
    let service = service.trim();
    if service.is_empty() {
        return Err(MantaError::Auth("AWS SigV4 service cannot be empty".into()));
    }
    let method_upper = method.trim().to_ascii_uppercase();
    if method_upper.is_empty() {
        return Err(MantaError::Auth("HTTP method cannot be empty".into()));
    }
    let (host, canonical_uri, canonical_query) = parse_sigv4_url_parts(url)?;

    let session_token = creds
        .session_token
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty());

    let payload_hash = hex_lower(digest(&SHA256, body).as_ref());

    let mut custom_headers: BTreeMap<String, (String, Vec<String>)> = BTreeMap::new();
    for (k, v) in headers {
        let trimmed_name = k.trim();
        if trimmed_name.is_empty()
            || trimmed_name.contains(':')
            || trimmed_name
                .chars()
                .any(|c| c.is_control() || c.is_whitespace())
        {
            return Err(MantaError::Auth(
                "Invalid HTTP header name for AWS SigV4 signing".into(),
            ));
        }
        if v.chars().any(|c| matches!(c, '\r' | '\n' | '\0')) {
            return Err(MantaError::Auth(
                "Invalid HTTP header value for AWS SigV4 signing".into(),
            ));
        }
        let lower = trimmed_name.to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "host" | "x-amz-date" | "x-amz-content-sha256" | "x-amz-security-token" | "authorization"
        ) {
            continue;
        }
        let normalized_val = normalize_header_value(v);
        custom_headers
            .entry(lower)
            .and_modify(|(_, vals)| vals.push(normalized_val.clone()))
            .or_insert_with(|| (trimmed_name.to_string(), vec![normalized_val]));
    }

    let mut sign_map: BTreeMap<String, String> = BTreeMap::new();
    sign_map.insert("host".into(), host);
    sign_map.insert("x-amz-content-sha256".into(), payload_hash.clone());
    if let Some(tok) = session_token {
        sign_map.insert("x-amz-security-token".into(), tok.to_string());
    }
    for (lower, (_, vals)) in &custom_headers {
        sign_map.insert(lower.clone(), vals.join(","));
    }

    let (amz_date, authorization) = compute_sigv4_headers(
        &method_upper,
        &canonical_uri,
        &canonical_query,
        &mut sign_map,
        &payload_hash,
        region,
        service,
        creds,
        unix_secs,
    );

    let mut out = Vec::with_capacity(custom_headers.len() + 4);
    for (_, (orig_name, vals)) in custom_headers {
        out.push((orig_name, vals.join(",")));
    }
    out.push(("X-Amz-Date".to_string(), amz_date));
    out.push(("X-Amz-Content-Sha256".to_string(), payload_hash));
    if let Some(tok) = session_token {
        out.push(("X-Amz-Security-Token".to_string(), tok.to_string()));
    }
    out.push(("Authorization".to_string(), authorization));
    Ok(out)
}

#[allow(clippy::too_many_arguments)]
fn compute_sigv4_headers(
    method: &str,
    canonical_uri: &str,
    canonical_query: &str,
    sign_map: &mut BTreeMap<String, String>,
    payload_hash: &str,
    region: &str,
    service: &str,
    creds: &AwsCredentials,
    unix_secs: u64,
) -> (String, String) {
    let (date_stamp, amz_date) = format_amz_timestamps(unix_secs);
    let credential_scope = format!("{date_stamp}/{region}/{service}/aws4_request");
    sign_map.insert("x-amz-date".into(), amz_date.clone());

    let mut canonical_headers = String::new();
    let mut signed_names = Vec::with_capacity(sign_map.len());
    for (k, v) in sign_map.iter() {
        canonical_headers.push_str(k);
        canonical_headers.push(':');
        canonical_headers.push_str(v);
        canonical_headers.push('\n');
        signed_names.push(k.as_str());
    }
    let signed_headers = signed_names.join(";");
    let canonical_request = format!(
        "{method}\n{canonical_uri}\n{canonical_query}\n{canonical_headers}\n{signed_headers}\n{payload_hash}"
    );
    let req_hash = hex_lower(digest(&SHA256, canonical_request.as_bytes()).as_ref());
    let string_to_sign =
        format!("AWS4-HMAC-SHA256\n{amz_date}\n{credential_scope}\n{req_hash}");

    let k_signing = derive_sigv4_signing_key(&creds.secret_access_key, &date_stamp, region, service);
    let signature = hex_lower(&hmac_sha256(&k_signing, string_to_sign.as_bytes()));
    let authorization = format!(
        "AWS4-HMAC-SHA256 Credential={}/{credential_scope}, SignedHeaders={signed_headers}, Signature={signature}",
        creds.access_key_id
    );
    (amz_date, authorization)
}

fn normalize_header_value(raw: &str) -> String {
    raw.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn parse_sigv4_url_parts(url: &str) -> Result<(String, String, String)> {
    if url.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(MantaError::Auth(
            "AWS SigV4 URL cannot contain whitespace or control characters".into(),
        ));
    }
    if url.contains('#') {
        return Err(MantaError::Auth(
            "AWS SigV4 URL cannot contain a fragment".into(),
        ));
    }
    let (scheme, after_scheme) = url
        .split_once("://")
        .ok_or_else(|| MantaError::Auth("AWS SigV4 URL must include scheme".into()))?;
    if !(scheme.eq_ignore_ascii_case("https") || scheme.eq_ignore_ascii_case("http")) {
        return Err(MantaError::Auth(
            "AWS SigV4 URL scheme must be http or https".into(),
        ));
    }
    let split_idx = after_scheme.find(['/', '?']).unwrap_or(after_scheme.len());
    let authority = &after_scheme[..split_idx];
    let rest = &after_scheme[split_idx..];
    if authority.contains('@') {
        return Err(MantaError::Auth(
            "AWS SigV4 URL cannot contain userinfo".into(),
        ));
    }
    let host = authority.trim().to_string();
    if host.is_empty() {
        return Err(MantaError::Auth("AWS SigV4 URL missing host".into()));
    }
    let (raw_path, raw_query) = match rest.split_once('?') {
        Some((p, q)) => (p, q),
        None => (rest, ""),
    };
    let canonical_uri = canonicalize_sigv4_path(raw_path)?;
    let canonical_query = if raw_query.is_empty() {
        String::new()
    } else {
        let mut pairs: Vec<(String, String)> = Vec::new();
        for part in raw_query.split('&').filter(|part| !part.is_empty()) {
            let (raw_k, raw_v) = part.split_once('=').unwrap_or((part, ""));
            let k = aws_uri_encode_bytes(&percent_decode_strict_bytes(raw_k)?);
            let v = aws_uri_encode_bytes(&percent_decode_strict_bytes(raw_v)?);
            pairs.push((k, v));
        }
        pairs.sort();
        pairs
            .into_iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join("&")
    };
    Ok((host, canonical_uri, canonical_query))
}

fn canonicalize_sigv4_path(raw_path: &str) -> Result<String> {
    if raw_path.is_empty() || raw_path == "/" {
        return Ok("/".to_string());
    }
    let trailing_slash =
        raw_path.ends_with('/') || raw_path.ends_with("/.") || raw_path.ends_with("/..");
    let mut segments: Vec<String> = Vec::new();
    for seg in raw_path.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                segments.pop();
            }
            other => {
                let decoded = percent_decode_strict_bytes(other)?;
                segments.push(aws_uri_encode_bytes(&decoded));
            }
        }
    }
    if segments.is_empty() {
        Ok("/".to_string())
    } else {
        let mut out = format!("/{}", segments.join("/"));
        if trailing_slash {
            out.push('/');
        }
        Ok(out)
    }
}

fn percent_decode_strict_bytes(input: &str) -> Result<Vec<u8>> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return Err(MantaError::Auth(
                    "Invalid percent-encoding in AWS SigV4 URL".into(),
                ));
            }
            let hi = (bytes[i + 1] as char).to_digit(16);
            let lo = (bytes[i + 2] as char).to_digit(16);
            match (hi, lo) {
                (Some(h), Some(l)) => {
                    out.push(((h << 4) | l) as u8);
                    i += 3;
                }
                _ => {
                    return Err(MantaError::Auth(
                        "Invalid percent-encoding in AWS SigV4 URL".into(),
                    ));
                }
            }
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    Ok(out)
}

/// Computes the Snowflake / RFC 5280 `SHA256:<base64>` SubjectPublicKeyInfo fingerprint
/// from an unencrypted PKCS#8 RSA private key PEM (`-----BEGIN PRIVATE KEY-----`).
pub fn rsa_spki_sha256_fingerprint(pkcs8_pem: &str) -> Result<String> {
    let key_pair = parse_pkcs8_rsa_keypair(pkcs8_pem)?;
    let pkcs1_pub = key_pair.public().as_ref();
    let spki_der = wrap_rsa_pkcs1_pub_in_spki(pkcs1_pub);
    let hash = digest(&SHA256, &spki_der);
    Ok(format!("SHA256:{}", base64_standard_encode(hash.as_ref())))
}

/// Signs a JWT using `RS256` (`RSA_PKCS1_SHA256`) and an unencrypted PKCS#8 RSA private key PEM.
pub fn sign_rs256_jwt(pkcs8_pem: &str, claims: &serde_json::Value) -> Result<String> {
    if !claims.is_object() {
        return Err(MantaError::Auth("JWT claims must be a JSON object".into()));
    }
    let key_pair = parse_pkcs8_rsa_keypair(pkcs8_pem)?;
    let header_b64 = base64url_encode(br#"{"alg":"RS256","typ":"JWT"}"#);
    let payload_bytes = serde_json::to_vec(claims)
        .map_err(|e| MantaError::Auth(format!("Failed to serialize JWT claims: {e}")))?;
    let payload_b64 = base64url_encode(&payload_bytes);
    let signing_input = format!("{header_b64}.{payload_b64}");

    let rng = SystemRandom::new();
    let mut sig = vec![0u8; key_pair.public().modulus_len()];
    key_pair
        .sign(&RSA_PKCS1_SHA256, &rng, signing_input.as_bytes(), &mut sig)
        .map_err(|_| MantaError::Auth("RS256 JWT signing failed".into()))?;
    let sig_b64 = base64url_encode(&sig);
    Ok(format!("{signing_input}.{sig_b64}"))
}

fn parse_pkcs8_rsa_keypair(pkcs8_pem: &str) -> Result<RsaKeyPair> {
    if pkcs8_pem.contains("BEGIN RSA PRIVATE KEY") {
        return Err(MantaError::Auth(
            "RSA private key must be in unencrypted PKCS#8 PEM format (`-----BEGIN PRIVATE KEY-----`); convert PKCS#1 (`BEGIN RSA PRIVATE KEY`) with `openssl pkcs8 -topk8 -nocrypt`"
                .into(),
        ));
    }
    if pkcs8_pem.contains("BEGIN ENCRYPTED PRIVATE KEY") {
        return Err(MantaError::Auth(
            "Encrypted PKCS#8 private keys are not supported directly; provide an unencrypted PKCS#8 PEM (`-----BEGIN PRIVATE KEY-----`)"
                .into(),
        ));
    }
    let mut reader = pkcs8_pem.as_bytes();
    while let Some(item) = rustls_pemfile::read_one(&mut reader).map_err(|_| {
        MantaError::Auth("Failed to parse RSA private key PEM".into())
    })? {
        match item {
            rustls_pemfile::Item::Pkcs8Key(der) => {
                return RsaKeyPair::from_pkcs8(der.secret_pkcs8_der()).map_err(|_| {
                    MantaError::Auth(
                        "Invalid RSA PKCS#8 private key (expected 2048–4096 bit RSA key)".into(),
                    )
                });
            }
            rustls_pemfile::Item::Pkcs1Key(_) => {
                return Err(MantaError::Auth(
                    "RSA private key must be in unencrypted PKCS#8 PEM format (`-----BEGIN PRIVATE KEY-----`)"
                        .into(),
                ));
            }
            _ => {}
        }
    }
    Err(MantaError::Auth(
        "No unencrypted PKCS#8 private key (`-----BEGIN PRIVATE KEY-----`) found in PEM".into(),
    ))
}

fn wrap_rsa_pkcs1_pub_in_spki(pkcs1_pub_der: &[u8]) -> Vec<u8> {
    // AlgorithmIdentifier ::= SEQUENCE { OID 1.2.840.113549.1.1.1 (rsaEncryption), NULL }
    const RSA_ALGO_ID: &[u8] = &[
        0x30, 0x0d, 0x06, 0x09, 0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x01, 0x05, 0x00,
    ];
    let mut bit_string = Vec::with_capacity(4 + 1 + pkcs1_pub_der.len());
    bit_string.push(0x03);
    push_der_len(&mut bit_string, 1 + pkcs1_pub_der.len());
    bit_string.push(0x00);
    bit_string.extend_from_slice(pkcs1_pub_der);

    let seq_len = RSA_ALGO_ID.len() + bit_string.len();
    let mut spki = Vec::with_capacity(4 + seq_len);
    spki.push(0x30);
    push_der_len(&mut spki, seq_len);
    spki.extend_from_slice(RSA_ALGO_ID);
    spki.extend_from_slice(&bit_string);
    spki
}

fn push_der_len(out: &mut Vec<u8>, len: usize) {
    if len < 0x80 {
        out.push(len as u8);
    } else if len <= 0xff {
        out.push(0x81);
        out.push(len as u8);
    } else if len <= 0xffff {
        out.push(0x82);
        out.push((len >> 8) as u8);
        out.push(len as u8);
    } else {
        out.push(0x83);
        out.push((len >> 16) as u8);
        out.push((len >> 8) as u8);
        out.push(len as u8);
    }
}

/// Resolves AWS credentials for Athena / AWS services according to `mode`.
pub fn resolve_aws_credentials(
    mode: AwsAuthMode,
    profile: Option<&str>,
    secrets: &ResolvedSecrets,
) -> Result<AwsCredentials> {
    let cleaned_profile = match clean_opt(profile) {
        Some(p) => {
            validate_cli_arg("aws_profile", &p)?;
            Some(p)
        }
        None => None,
    };

    match mode {
        AwsAuthMode::StaticKeys => {
            let ak = clean_opt(secrets.aws_access_key_id.as_deref());
            let sk = clean_opt(secrets.aws_secret_access_key.as_deref());
            match (ak, sk) {
                (Some(access_key_id), Some(secret_access_key)) => Ok(AwsCredentials {
                    access_key_id,
                    secret_access_key,
                    session_token: clean_opt(secrets.aws_session_token.as_deref()),
                }),
                _ => Err(MantaError::Auth(
                    "AWS Access Key ID and Secret Access Key are required for static key authentication"
                        .into(),
                )),
            }
        }
        AwsAuthMode::Env => {
            let ak = std::env::var("AWS_ACCESS_KEY_ID")
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            let sk = std::env::var("AWS_SECRET_ACCESS_KEY")
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            match (ak, sk) {
                (Some(access_key_id), Some(secret_access_key)) => Ok(AwsCredentials {
                    access_key_id,
                    secret_access_key,
                    session_token: std::env::var("AWS_SESSION_TOKEN")
                        .ok()
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty()),
                }),
                _ => Err(MantaError::Auth(
                    "AWS_ACCESS_KEY_ID and AWS_SECRET_ACCESS_KEY environment variables are not set"
                        .into(),
                )),
            }
        }
        AwsAuthMode::Profile => {
            let section = cleaned_profile.as_deref().unwrap_or("default");
            if let Some(creds) = load_aws_credentials_ini_only(section) {
                return Ok(creds);
            }
            export_aws_cli_credentials(cleaned_profile.as_deref())
        }
        AwsAuthMode::CliSso => export_aws_cli_credentials(cleaned_profile.as_deref()),
    }
}

fn export_aws_cli_credentials(profile: Option<&str>) -> Result<AwsCredentials> {
    let mut args = vec![
        "configure".to_string(),
        "export-credentials".to_string(),
        "--format".to_string(),
        "process".to_string(),
    ];
    if let Some(p) = profile {
        let valid = validate_cli_arg("aws_profile", p)?;
        args.push(format!("--profile={valid}"));
    }
    let out = Command::new("aws").args(&args).output().map_err(|e| {
        MantaError::Auth(format!(
            "Failed to run `aws configure export-credentials`: {e}"
        ))
    })?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let msg = stderr.trim();
        let detail = if msg.is_empty() {
            "command exited with non-zero status"
        } else {
            msg
        };
        return Err(MantaError::Auth(format!(
            "`aws configure export-credentials` failed: {detail}"
        )));
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    parse_aws_export_credentials_json(&stdout)
}

#[derive(Deserialize)]
struct AwsExportCredentialsJson {
    #[serde(rename = "AccessKeyId")]
    access_key_id: Option<String>,
    #[serde(rename = "SecretAccessKey")]
    secret_access_key: Option<String>,
    #[serde(rename = "SessionToken")]
    session_token: Option<String>,
}

pub(crate) fn parse_aws_export_credentials_json(json: &str) -> Result<AwsCredentials> {
    let parsed: AwsExportCredentialsJson = serde_json::from_str(json).map_err(|_| {
        MantaError::Auth("Invalid JSON returned by `aws configure export-credentials`".into())
    })?;
    let ak = parsed
        .access_key_id
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let sk = parsed
        .secret_access_key
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    match (ak, sk) {
        (Some(access_key_id), Some(secret_access_key)) => Ok(AwsCredentials {
            access_key_id,
            secret_access_key,
            session_token: parsed
                .session_token
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty()),
        }),
        _ => Err(MantaError::Auth(
            "`aws configure export-credentials` output missing AccessKeyId or SecretAccessKey"
                .into(),
        )),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RedshiftIamTarget {
    Provisioned {
        cluster_id: String,
        db_user: Option<String>,
    },
    Serverless {
        workgroup: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RedshiftIamParams {
    pub target: RedshiftIamTarget,
    pub region: String,
    pub profile: Option<String>,
    pub db_name: Option<String>,
}

enum InferredRedshiftHost {
    Provisioned { cluster_id: String, region: String },
    Serverless { workgroup: String, region: String },
}

/// Validates an AWS region identifier against strict hostname-safe syntax.
pub(crate) fn validate_aws_region(region: &str) -> Result<&str> {
    let bytes = region.as_bytes();
    if bytes.is_empty() || bytes.len() > 64 {
        return Err(MantaError::Auth("invalid AWS region".into()));
    }
    let valid_alnum = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit();
    if !valid_alnum(bytes[0]) || !valid_alnum(bytes[bytes.len() - 1]) {
        return Err(MantaError::Auth("invalid AWS region".into()));
    }
    if !bytes.contains(&b'-') || !bytes.iter().all(|&b| valid_alnum(b) || b == b'-') {
        return Err(MantaError::Auth("invalid AWS region".into()));
    }
    Ok(region)
}

#[cfg(any(feature = "http-driver", test))]
fn aws_partition_domain(region: &str) -> &'static str {
    if region.starts_with("cn-") {
        "amazonaws.com.cn"
    } else {
        "amazonaws.com"
    }
}

#[cfg(any(feature = "http-driver", test))]
fn redshift_endpoint_host(target: &RedshiftIamTarget, region: &str) -> String {
    let domain = aws_partition_domain(region);
    match target {
        RedshiftIamTarget::Provisioned { .. } => format!("redshift.{region}.{domain}"),
        RedshiftIamTarget::Serverless { .. } => format!("redshift-serverless.{region}.{domain}"),
    }
}

fn infer_redshift_host(host: &str) -> Option<InferredRedshiftHost> {
    let clean = host.trim().trim_end_matches('.');
    let labels: Vec<&str> = clean.split('.').collect();
    let lower: Vec<String> = labels.iter().map(|s| s.to_ascii_lowercase()).collect();
    let suffix_len = if lower.ends_with(&["amazonaws".into(), "com".into()]) {
        2
    } else if lower.ends_with(&["amazonaws".into(), "com".into(), "cn".into()]) {
        3
    } else {
        return None;
    };
    if labels.len() < 4 + suffix_len {
        return None;
    }
    let service_idx = labels.len() - suffix_len - 1;
    let region_idx = service_idx.checked_sub(1)?;
    let region = lower[region_idx].clone();
    if validate_aws_region(&region).is_err() {
        return None;
    }
    let first = labels[0].trim();
    if first.is_empty() {
        return None;
    }
    match lower[service_idx].as_str() {
        "redshift" => Some(InferredRedshiftHost::Provisioned {
            cluster_id: first.to_string(),
            region,
        }),
        "redshift-serverless" => Some(InferredRedshiftHost::Serverless {
            workgroup: first.to_string(),
            region,
        }),
        _ => None,
    }
}

fn clean_opt(s: Option<&str>) -> Option<String> {
    s.map(str::trim)
        .filter(|v| !v.is_empty())
        .map(str::to_string)
}

pub(crate) fn resolve_redshift_iam_params(cfg: &ConnectionConfig) -> Result<RedshiftIamParams> {
    let (opt_region, opt_profile, opt_cluster, opt_workgroup) = match cfg.engine_options.as_ref() {
        Some(EngineOptions::Redshift {
            auth_mode: _,
            aws_region,
            aws_profile,
            cluster_id,
            workgroup,
        }) => (
            clean_opt(aws_region.as_deref()),
            clean_opt(aws_profile.as_deref()),
            clean_opt(cluster_id.as_deref()),
            clean_opt(workgroup.as_deref()),
        ),
        None
        | Some(
            EngineOptions::ClickHouse { .. }
            | EngineOptions::TrinoPresto { .. }
            | EngineOptions::Druid { .. }
            | EngineOptions::Pinot { .. }
            | EngineOptions::Snowflake { .. }
            | EngineOptions::BigQuery { .. }
            | EngineOptions::Databricks { .. }
            | EngineOptions::Athena { .. }
            | EngineOptions::MongoDb { .. }
            | EngineOptions::Redis { .. },
        ) => (None, None, None, None),
    };

    if opt_cluster.is_some() && opt_workgroup.is_some() {
        return Err(MantaError::Auth(
            "Specify either Redshift cluster_id (provisioned) or workgroup (serverless), not both"
                .into(),
        ));
    }

    let inferred = cfg.host.as_deref().and_then(infer_redshift_host);
    let inferred_region = match &inferred {
        Some(InferredRedshiftHost::Provisioned { region, .. })
        | Some(InferredRedshiftHost::Serverless { region, .. }) => Some(region.clone()),
        None => None,
    };

    let region = opt_region
        .or_else(|| cfg.aws_iam.as_ref().and_then(|i| clean_opt(Some(&i.region))))
        .or(inferred_region)
        .or_else(|| clean_opt(std::env::var("AWS_REGION").ok().as_deref()))
        .or_else(|| clean_opt(std::env::var("AWS_DEFAULT_REGION").ok().as_deref()))
        .ok_or_else(|| {
            MantaError::Auth(
                "Redshift IAM authentication requires an AWS region (set aws_region or AWS_REGION)"
                    .into(),
            )
        })?;
    validate_aws_region(&region)?;

    let profile = opt_profile.or_else(|| {
        cfg.aws_iam
            .as_ref()
            .and_then(|i| clean_opt(i.profile.as_deref()))
    });
    let db_name = clean_opt(cfg.default_database.as_deref());
    let db_user = clean_opt(cfg.username.as_deref());

    let target = if let Some(workgroup) = opt_workgroup {
        RedshiftIamTarget::Serverless { workgroup }
    } else if let Some(cluster_id) = opt_cluster {
        RedshiftIamTarget::Provisioned {
            cluster_id,
            db_user,
        }
    } else {
        match inferred {
            Some(InferredRedshiftHost::Serverless { workgroup, .. }) => {
                RedshiftIamTarget::Serverless { workgroup }
            }
            Some(InferredRedshiftHost::Provisioned { cluster_id, .. }) => {
                RedshiftIamTarget::Provisioned {
                    cluster_id,
                    db_user,
                }
            }
            None => {
                return Err(MantaError::Auth(
                    "Redshift IAM authentication requires cluster_id (provisioned) or workgroup (serverless)"
                        .into(),
                ));
            }
        }
    };

    Ok(RedshiftIamParams {
        target,
        region,
        profile,
        db_name,
    })
}

#[cfg(any(feature = "http-driver", test))]
pub(crate) fn build_redshift_iam_request(
    params: &RedshiftIamParams,
    creds: &AwsCredentials,
    unix_secs: u64,
) -> Result<SignedAwsRequest> {
    validate_aws_region(&params.region)?;
    let default_host = redshift_endpoint_host(&params.target, &params.region);
    let default_url = format!("https://{default_host}/");
    build_redshift_iam_request_for_endpoint(params, &default_url, &default_host, creds, unix_secs)
}

#[cfg(any(feature = "http-driver", test))]
fn build_redshift_iam_request_for_endpoint(
    params: &RedshiftIamParams,
    endpoint_url: &str,
    host_header: &str,
    creds: &AwsCredentials,
    unix_secs: u64,
) -> Result<SignedAwsRequest> {
    validate_aws_region(&params.region)?;
    match &params.target {
        RedshiftIamTarget::Provisioned {
            cluster_id,
            db_user,
        } => {
            let mut form: BTreeMap<&str, &str> = BTreeMap::new();
            match db_user.as_deref() {
                Some(user) => {
                    form.insert("Action", "GetClusterCredentials");
                    form.insert("DbUser", user);
                }
                None => {
                    form.insert("Action", "GetClusterCredentialsWithIAM");
                }
            }
            form.insert("ClusterIdentifier", cluster_id.as_str());
            if let Some(db) = params.db_name.as_deref() {
                form.insert("DbName", db);
            }
            form.insert("Version", "2012-12-01");
            let body = form
                .iter()
                .map(|(k, v)| format!("{}={}", aws_uri_encode(k), aws_uri_encode(v)))
                .collect::<Vec<_>>()
                .join("&");
            sign_aws_v4_request(
                "POST",
                endpoint_url,
                host_header,
                &params.region,
                "redshift",
                "application/x-www-form-urlencoded; charset=utf-8",
                &[],
                &body,
                creds,
                unix_secs,
            )
        }
        RedshiftIamTarget::Serverless { workgroup } => {
            let mut obj = serde_json::Map::new();
            obj.insert(
                "workgroupName".to_string(),
                serde_json::Value::String(workgroup.clone()),
            );
            if let Some(db) = params.db_name.as_deref() {
                obj.insert("dbName".to_string(), serde_json::Value::String(db.to_string()));
            }
            let body = serde_json::Value::Object(obj).to_string();
            sign_aws_v4_request(
                "POST",
                endpoint_url,
                host_header,
                &params.region,
                "redshift-serverless",
                "application/x-amz-json-1.1",
                &[("X-Amz-Target", "RedshiftServerless.GetCredentials")],
                &body,
                creds,
                unix_secs,
            )
        }
    }
}

/// Resolves temporary `(db_user, db_password)` credentials for Amazon Redshift IAM auth.
///
/// Prefers direct AWS SigV4 HTTPS requests via [`crate::http::MantaHttpClient`] using static/env/INI
/// credentials (`GetClusterCredentials` / `GetClusterCredentialsWithIAM` for provisioned clusters,
/// `RedshiftServerless.GetCredentials` for Serverless workgroups), falling back to the `aws` CLI
/// for SSO / IMDS / AssumeRole profiles.
pub async fn resolve_redshift_iam_credentials(
    cfg: &ConnectionConfig,
    secrets: &ResolvedSecrets,
) -> Result<(String, String)> {
    resolve_redshift_iam_credentials_with_endpoint(cfg, secrets, None).await
}

async fn resolve_redshift_iam_credentials_with_endpoint(
    cfg: &ConnectionConfig,
    secrets: &ResolvedSecrets,
    endpoint_override: Option<&str>,
) -> Result<(String, String)> {
    let params = resolve_redshift_iam_params(cfg)?;

    let static_creds = match (
        clean_opt(secrets.aws_access_key_id.as_deref()),
        clean_opt(secrets.aws_secret_access_key.as_deref()),
    ) {
        (Some(ak), Some(sk)) => Some(AwsCredentials {
            access_key_id: ak,
            secret_access_key: sk,
            session_token: clean_opt(secrets.aws_session_token.as_deref()),
        }),
        _ => load_aws_credentials(params.profile.as_deref()),
    };

    if let Some(creds) = static_creds {
        return send_redshift_iam_http(cfg, &params, &creds, endpoint_override).await;
    }

    if endpoint_override.is_some() {
        return Err(MantaError::Auth(
            "No AWS credentials found for Redshift IAM HTTP request".into(),
        ));
    }

    tokio::task::spawn_blocking(move || resolve_redshift_iam_via_cli(&params))
        .await
        .map_err(|e| MantaError::Auth(format!("Redshift IAM CLI task failed: {e}")))?
}

#[cfg(feature = "http-driver")]
async fn send_redshift_iam_http(
    cfg: &ConnectionConfig,
    params: &RedshiftIamParams,
    creds: &AwsCredentials,
    endpoint_override: Option<&str>,
) -> Result<(String, String)> {
    let default_host = redshift_endpoint_host(&params.target, &params.region);

    let (remote_host, remote_port, tls_enabled, endpoint_url, host_header) =
        if let Some(base) = endpoint_override {
            let trimmed = base.trim_end_matches('/');
            let (tls_enabled, authority) = if let Some(rest) = trimmed.strip_prefix("https://") {
                (true, rest)
            } else if let Some(rest) = trimmed.strip_prefix("http://") {
                (false, rest)
            } else {
                (true, trimmed)
            };
            let authority_host = authority.split('/').next().unwrap_or(authority);
            let (h, p) = parse_host_port_authority(authority_host, if tls_enabled { 443 } else { 80 })?;
            let url = format!("{trimmed}/");
            (h, p, tls_enabled, url, authority_host.to_string())
        } else {
            let url = format!("https://{default_host}/");
            (default_host.clone(), 443, true, url, default_host)
        };

    let mut http_cfg = ConnectionConfig::new("redshift-iam", cfg.engine, cfg.env_tag);
    http_cfg.tls = TlsConfig {
        enabled: tls_enabled,
        ca_cert_path: cfg.tls.ca_cert_path.clone(),
        client_cert_path: None,
        client_key_secret_ref: None,
        danger_accept_invalid_certs: cfg.tls.danger_accept_invalid_certs,
    };

    let client = crate::http::MantaHttpClient::from_config_with_tunnel_port(
        &http_cfg,
        &ResolvedSecrets::default(),
        &remote_host,
        remote_port,
        None,
    )?;

    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let signed = if endpoint_override.is_some() {
        build_redshift_iam_request_for_endpoint(params, &endpoint_url, &host_header, creds, now)?
    } else {
        build_redshift_iam_request(params, creds, now)?
    };

    let mut builder = client.client().post(&signed.url).body(signed.body);
    for (k, v) in &signed.headers {
        builder = builder.header(k.as_str(), v.as_str());
    }
    let resp = client.send_bounded(builder, false).await?;
    let status = resp.status.as_u16();
    let body_text = resp.text_lossy();
    if !resp.is_success() {
        return Err(parse_redshift_aws_error(status, &body_text));
    }

    match &params.target {
        RedshiftIamTarget::Provisioned { .. } => parse_redshift_credentials_xml(&body_text),
        RedshiftIamTarget::Serverless { .. } => parse_redshift_credentials_json(&body_text),
    }
}

#[cfg(not(feature = "http-driver"))]
async fn send_redshift_iam_http(
    _cfg: &ConnectionConfig,
    _params: &RedshiftIamParams,
    _creds: &AwsCredentials,
    _endpoint_override: Option<&str>,
) -> Result<(String, String)> {
    Err(MantaError::Unsupported(
        "Redshift SigV4 HTTP IAM authentication requires the `http-driver` feature".into(),
    ))
}

#[cfg(feature = "http-driver")]
fn parse_host_port_authority(authority: &str, default_port: u16) -> Result<(String, u16)> {
    if let Some(rest) = authority.strip_prefix('[')
        && let Some((ipv6, after)) = rest.split_once(']')
    {
        let port = after
            .strip_prefix(':')
            .and_then(|p| p.parse::<u16>().ok())
            .unwrap_or(default_port);
        return Ok((ipv6.to_string(), port));
    }
    if let Some((host, port_str)) = authority.rsplit_once(':')
        && let Ok(port) = port_str.parse::<u16>()
    {
        return Ok((host.to_string(), port));
    }
    Ok((authority.to_string(), default_port))
}

fn validate_cli_arg<'a>(name: &str, value: &'a str) -> Result<&'a str> {
    if value.is_empty()
        || value.trim_start().starts_with('-')
        || value.chars().any(char::is_control)
    {
        return Err(MantaError::Auth(format!(
            "invalid AWS CLI parameter '{name}'"
        )));
    }
    Ok(value)
}

pub(crate) fn build_redshift_cli_args(params: &RedshiftIamParams) -> Result<Vec<String>> {
    validate_aws_region(&params.region)?;
    let region = validate_cli_arg("region", &params.region)?;
    let mut args = Vec::new();
    if let Some(profile) = params.profile.as_deref() {
        let p = validate_cli_arg("aws_profile", profile)?;
        args.push(format!("--profile={p}"));
    }
    args.push(format!("--region={region}"));
    match &params.target {
        RedshiftIamTarget::Provisioned {
            cluster_id,
            db_user,
        } => {
            let cid = validate_cli_arg("cluster_id", cluster_id)?;
            args.push("redshift".into());
            if let Some(user) = db_user.as_deref() {
                let u = validate_cli_arg("username", user)?;
                args.push("get-cluster-credentials".into());
                args.push(format!("--cluster-identifier={cid}"));
                args.push(format!("--db-user={u}"));
            } else {
                args.push("get-cluster-credentials-with-iam".into());
                args.push(format!("--cluster-identifier={cid}"));
            }
            if let Some(db) = params.db_name.as_deref() {
                let d = validate_cli_arg("default_database", db)?;
                args.push(format!("--db-name={d}"));
            }
        }
        RedshiftIamTarget::Serverless { workgroup } => {
            let wg = validate_cli_arg("workgroup", workgroup)?;
            args.push("redshift-serverless".into());
            args.push("get-credentials".into());
            args.push(format!("--workgroup-name={wg}"));
            if let Some(db) = params.db_name.as_deref() {
                let d = validate_cli_arg("default_database", db)?;
                args.push(format!("--db-name={d}"));
            }
        }
    }
    args.push("--output=json".into());
    Ok(args)
}

fn resolve_redshift_iam_via_cli(params: &RedshiftIamParams) -> Result<(String, String)> {
    let args = build_redshift_cli_args(params)?;
    let out = Command::new("aws").args(&args).output().map_err(|e| {
        MantaError::Auth(format!(
            "No AWS credentials found in secrets/env/~/.aws/credentials and `aws` CLI failed: {e}"
        ))
    })?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(MantaError::Auth(format!(
            "`aws` Redshift IAM credential command failed: {}",
            stderr.trim()
        )));
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    parse_redshift_credentials_json(&stdout)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RedshiftCredentialsJson {
    #[serde(alias = "DbUser")]
    db_user: Option<String>,
    #[serde(alias = "DbPassword")]
    db_password: Option<String>,
}

#[derive(Deserialize)]
struct AwsJsonError {
    #[serde(rename = "__type")]
    err_type: Option<String>,
    #[serde(alias = "Message")]
    message: Option<String>,
}

/// Parses temporary `(db_user, db_password)` from Redshift Serverless HTTP JSON or AWS CLI JSON.
pub fn parse_redshift_credentials_json(json: &str) -> Result<(String, String)> {
    let parsed: RedshiftCredentialsJson = serde_json::from_str(json)
        .map_err(|_| MantaError::Auth("invalid Redshift IAM JSON credential response".into()))?;
    let user = parsed
        .db_user
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let pass = parsed.db_password.filter(|s| !s.is_empty());
    match (user, pass) {
        (Some(u), Some(p)) => Ok((u, p)),
        _ => Err(MantaError::Auth(
            "Redshift IAM JSON response missing dbUser or dbPassword".into(),
        )),
    }
}

/// Parses temporary `(db_user, db_password)` from Redshift Query API XML (`GetClusterCredentials`).
pub fn parse_redshift_credentials_xml(xml: &str) -> Result<(String, String)> {
    if extract_xml_tag_text(xml, "ErrorResponse").is_some() {
        return Err(parse_redshift_aws_error(400, xml));
    }
    let user = extract_xml_tag_text(xml, "DbUser")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let pass = extract_xml_tag_text(xml, "DbPassword").filter(|s| !s.is_empty());
    match (user, pass) {
        (Some(u), Some(p)) => Ok((u, p)),
        _ => Err(MantaError::Auth(
            "Redshift GetClusterCredentials XML response missing DbUser or DbPassword".into(),
        )),
    }
}

fn parse_redshift_aws_error(status: u16, body: &str) -> MantaError {
    if let Some(code) = extract_xml_tag_text(body, "Code") {
        let msg = extract_xml_tag_text(body, "Message").unwrap_or_default();
        return MantaError::Auth(format!(
            "Redshift IAM credential request failed ({status} {code}): {}",
            msg.trim()
        ));
    }
    if let Ok(err) = serde_json::from_str::<AwsJsonError>(body)
        && (err.err_type.is_some() || err.message.is_some())
    {
        let code = err.err_type.as_deref().unwrap_or("AwsError");
        let msg = err.message.as_deref().unwrap_or("");
        return MantaError::Auth(format!(
            "Redshift IAM credential request failed ({status} {code}): {}",
            msg.trim()
        ));
    }
    MantaError::Auth(format!(
        "Redshift IAM credential request failed with HTTP {status}"
    ))
}

fn extract_xml_tag_text(xml: &str, tag: &str) -> Option<String> {
    let mut search_from = 0usize;
    let open_prefix = format!("<{tag}");
    while let Some(rel_start) = xml[search_from..].find(&open_prefix) {
        let start = search_from + rel_start;
        let after_name = start + open_prefix.len();
        let Some(next_ch) = xml[after_name..].chars().next() else {
            break;
        };
        if next_ch != '>' && !next_ch.is_ascii_whitespace() && next_ch != '/' {
            search_from = after_name;
            continue;
        }
        let close_angle = xml[after_name..].find('>')? + after_name;
        if xml[..close_angle].ends_with('/') {
            search_from = close_angle + 1;
            continue;
        }
        let content_start = close_angle + 1;
        let close_tag = format!("</{tag}>");
        let content_end = xml[content_start..].find(&close_tag)? + content_start;
        let raw = &xml[content_start..content_end];
        let trimmed = raw.trim();
        if let Some(inner) = trimmed
            .strip_prefix("<![CDATA[")
            .and_then(|s| s.strip_suffix("]]>"))
        {
            return Some(inner.to_string());
        }
        return Some(decode_xml_entities(raw));
    }
    None
}

fn decode_xml_entities(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after_amp = &rest[amp + 1..];
        if let Some(semi) = after_amp.find(';') {
            let entity = &after_amp[..semi];
            let decoded = match entity {
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                _ if entity.starts_with("#x") || entity.starts_with("#X") => {
                    u32::from_str_radix(&entity[2..], 16)
                        .ok()
                        .and_then(char::from_u32)
                }
                _ if entity.starts_with('#') => entity[1..].parse::<u32>().ok().and_then(char::from_u32),
                _ => None,
            };
            if let Some(ch) = decoded {
                out.push(ch);
                rest = &after_amp[semi + 1..];
                continue;
            }
        }
        out.push('&');
        rest = after_amp;
    }
    out.push_str(rest);
    out
}

/// Discovers RDS & Aurora DB instances using the AWS CLI (`aws rds describe-db-instances`).
pub fn discover_aws_rds_instances(
    profile: Option<&str>,
    region: Option<&str>,
) -> Result<Vec<DiscoveredRdsInstance>> {
    let mut cmd = Command::new("aws");
    if let Some(p) = profile.map(str::trim).filter(|s| !s.is_empty()) {
        cmd.args(["--profile", p]);
    }
    if let Some(r) = region.map(str::trim).filter(|s| !s.is_empty()) {
        cmd.args(["--region", r]);
    }
    let out = cmd
        .args(["rds", "describe-db-instances", "--output", "json"])
        .output()
        .map_err(|e| MantaError::Connection(format!("Failed to run `aws` CLI: {e}")))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(MantaError::Connection(format!(
            "`aws rds describe-db-instances` failed: {}",
            stderr.trim()
        )));
    }
    let fallback_region = region
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| std::env::var("AWS_REGION").ok())
        .or_else(|| std::env::var("AWS_DEFAULT_REGION").ok())
        .unwrap_or_else(|| "us-east-1".into());
    parse_aws_rds_describe_json(&String::from_utf8_lossy(&out.stdout), &fallback_region)
}

#[derive(Debug, Deserialize)]
struct AwsRdsResponse {
    #[serde(rename = "DBInstances", default)]
    db_instances: Vec<AwsDbInstance>,
}

#[derive(Debug, Deserialize)]
struct AwsDbInstance {
    #[serde(rename = "DBInstanceIdentifier", default)]
    identifier: String,
    #[serde(rename = "Engine", default)]
    engine: String,
    #[serde(rename = "Endpoint")]
    endpoint: Option<AwsEndpoint>,
    #[serde(rename = "MasterUsername")]
    master_username: Option<String>,
    #[serde(rename = "DBName")]
    db_name: Option<String>,
    #[serde(rename = "AvailabilityZone")]
    availability_zone: Option<String>,
    #[serde(rename = "IAMDatabaseAuthenticationEnabled", default)]
    iam_enabled: bool,
    #[serde(rename = "DBInstanceStatus", default)]
    status: String,
}

#[derive(Debug, Deserialize)]
struct AwsEndpoint {
    #[serde(rename = "Address", default)]
    address: String,
    #[serde(rename = "Port", default)]
    port: u16,
}

/// Parses `aws rds describe-db-instances --output json` stdout into Manta discovery records.
pub fn parse_aws_rds_describe_json(
    json: &str,
    default_region: &str,
) -> Result<Vec<DiscoveredRdsInstance>> {
    let parsed: AwsRdsResponse = serde_json::from_str(json)
        .map_err(|e| MantaError::Driver(format!("invalid AWS RDS JSON output: {e}")))?;
    let mut out = Vec::new();
    for inst in parsed.db_instances {
        let Some(ep) = inst.endpoint.filter(|e| !e.address.is_empty() && e.port > 0) else {
            continue;
        };
        let Some(engine) = map_rds_engine(&inst.engine) else {
            continue;
        };
        let region = inst
            .availability_zone
            .as_deref()
            .and_then(|az| az.strip_suffix(|c: char| c.is_ascii_lowercase()))
            .filter(|r| !r.is_empty())
            .unwrap_or(default_region)
            .to_string();
        out.push(DiscoveredRdsInstance {
            identifier: inst.identifier,
            engine,
            raw_engine: inst.engine,
            host: ep.address,
            port: ep.port,
            username: inst.master_username.filter(|u| !u.is_empty()),
            database: inst.db_name.filter(|d| !d.is_empty()),
            region,
            iam_auth_enabled: inst.iam_enabled,
            status: inst.status,
        });
    }
    Ok(out)
}

fn map_rds_engine(raw: &str) -> Option<EngineKind> {
    let lower = raw.to_ascii_lowercase();
    if lower.contains("postgres") {
        Some(EngineKind::Postgres)
    } else if lower.contains("mariadb") {
        Some(EngineKind::MariaDb)
    } else if lower.contains("mysql") {
        Some(EngineKind::MySql)
    } else if lower.contains("sqlserver") {
        Some(EngineKind::MsSql)
    } else {
        None
    }
}

fn load_aws_credentials(profile: Option<&str>) -> Option<AwsCredentials> {
    let wanted_profile = profile.map(str::trim).filter(|p| !p.is_empty());
    if wanted_profile.is_none()
        && let (Ok(ak), Ok(sk)) = (
            std::env::var("AWS_ACCESS_KEY_ID"),
            std::env::var("AWS_SECRET_ACCESS_KEY"),
        )
        && !ak.is_empty()
        && !sk.is_empty()
    {
        return Some(AwsCredentials {
            access_key_id: ak,
            secret_access_key: sk,
            session_token: std::env::var("AWS_SESSION_TOKEN")
                .ok()
                .filter(|t| !t.is_empty()),
        });
    }

    load_aws_credentials_ini_only(wanted_profile.unwrap_or("default"))
}

fn load_aws_credentials_ini_only(section: &str) -> Option<AwsCredentials> {
    let path = std::env::var("AWS_SHARED_CREDENTIALS_FILE")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .map(std::path::PathBuf::from)
        .or_else(|| dirs::home_dir().map(|h| h.join(".aws").join("credentials")))?;
    let content = std::fs::read_to_string(path).ok()?;
    parse_aws_credentials_ini(&content, section)
}

fn parse_aws_credentials_ini(content: &str, section: &str) -> Option<AwsCredentials> {
    let mut in_section = false;
    let mut ak = None;
    let mut sk = None;
    let mut tok = None;

    for raw in content.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            let name = line[1..line.len() - 1].trim();
            in_section = name == section;
            continue;
        }
        if !in_section {
            continue;
        }
        if let Some((k, v)) = line.split_once('=') {
            let key = k.trim().to_ascii_lowercase();
            let val = v.trim();
            let non_empty = (!val.is_empty()).then(|| val.to_string());
            match key.as_str() {
                "aws_access_key_id" => ak = non_empty,
                "aws_secret_access_key" => sk = non_empty,
                "aws_session_token" => tok = non_empty,
                _ => {}
            }
        }
    }
    Some(AwsCredentials {
        access_key_id: ak?,
        secret_access_key: sk?,
        session_token: tok,
    })
}

fn derive_sigv4_signing_key(
    secret_access_key: &str,
    date_stamp: &str,
    region: &str,
    service: &str,
) -> Vec<u8> {
    let k_date = hmac_sha256(
        format!("AWS4{secret_access_key}").as_bytes(),
        date_stamp.as_bytes(),
    );
    let k_region = hmac_sha256(&k_date, region.as_bytes());
    let k_service = hmac_sha256(&k_region, service.as_bytes());
    hmac_sha256(&k_service, b"aws4_request")
}

fn extract_url_path(url: &str) -> String {
    let after_scheme = url.split_once("://").map_or(url, |(_, rest)| rest);
    match after_scheme.find('/') {
        Some(idx) => {
            let path = after_scheme[idx..].split('?').next().unwrap_or("/");
            if path.is_empty() {
                "/".to_string()
            } else {
                path.to_string()
            }
        }
        None => "/".to_string(),
    }
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> Vec<u8> {
    let k = hmac::Key::new(hmac::HMAC_SHA256, key);
    hmac::sign(&k, data).as_ref().to_vec()
}

fn base64_encode_with_table(input: &[u8], table: &[u8; 64], pad: bool) -> String {
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0];
        let b1 = *chunk.get(1).unwrap_or(&0);
        let b2 = *chunk.get(2).unwrap_or(&0);

        out.push(table[(b0 >> 2) as usize] as char);
        out.push(table[(((b0 & 0x03) << 4) | (b1 >> 4)) as usize] as char);
        if chunk.len() > 1 {
            out.push(table[(((b1 & 0x0f) << 2) | (b2 >> 6)) as usize] as char);
        } else if pad {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(table[(b2 & 0x3f) as usize] as char);
        } else if pad {
            out.push('=');
        }
    }
    out
}

fn base64_standard_encode(input: &[u8]) -> String {
    const STD: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    base64_encode_with_table(input, STD, true)
}

fn base64url_encode(input: &[u8]) -> String {
    const URL: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    base64_encode_with_table(input, URL, false)
}

fn hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn aws_uri_encode(s: &str) -> String {
    aws_uri_encode_bytes(s.as_bytes())
}

fn aws_uri_encode_bytes(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len());
    for &b in bytes {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Converts Unix epoch seconds to `(YYYYMMDD, YYYYMMDDTHHMMSSZ)` in UTC without external crates.
fn format_amz_timestamps(unix_secs: u64) -> (String, String) {
    let days = (unix_secs / 86_400) as i64;
    let rem = unix_secs % 86_400;
    let hour = rem / 3600;
    let min = (rem % 3600) / 60;
    let sec = rem % 60;

    // Howard Hinnant's civil-from-days algorithm.
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(m <= 2);

    let date_stamp = format!("{year:04}{m:02}{d:02}");
    let amz_date = format!("{date_stamp}T{hour:02}{min:02}{sec:02}Z");
    (date_stamp, amz_date)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sigv4_rds_iam_token_is_deterministic_and_well_formed() {
        let creds = AwsCredentials {
            access_key_id: "AKIAIOSFODNN7EXAMPLE".into(),
            secret_access_key: "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY".into(),
            session_token: None,
        };
        // 2025-01-15T12:30:00Z = 1736944200
        let token = sign_rds_iam_token(
            "mydb.abc123.us-east-1.rds.amazonaws.com",
            5432,
            "iam_user",
            "us-east-1",
            &creds,
            1_736_944_200,
        );
        assert!(token.starts_with(
            "mydb.abc123.us-east-1.rds.amazonaws.com:5432/?Action=connect&DBUser=iam_user"
        ));
        assert!(token.contains("X-Amz-Algorithm=AWS4-HMAC-SHA256"));
        assert!(token.contains("X-Amz-Date=20250115T123000Z"));
        assert!(token.contains("X-Amz-Expires=900"));
        assert!(token.contains("X-Amz-Credential=AKIAIOSFODNN7EXAMPLE%2F20250115%2Fus-east-1%2Frds-db%2Faws4_request"));
        let sig = token.rsplit_once("X-Amz-Signature=").unwrap().1;
        assert_eq!(sig.len(), 64);
        assert!(sig.bytes().all(|b| b.is_ascii_hexdigit()));
    }

    #[test]
    fn parses_aws_rds_describe_json_and_builds_cloud_tunnels() {
        let sample = r#"{
            "DBInstances": [
                {
                    "DBInstanceIdentifier": "prod-core-pg",
                    "Engine": "aurora-postgresql",
                    "Endpoint": {"Address": "prod.cluster-xyz.us-west-2.rds.amazonaws.com", "Port": 5432},
                    "MasterUsername": "postgres",
                    "DBName": "core",
                    "AvailabilityZone": "us-west-2a",
                    "IAMDatabaseAuthenticationEnabled": true,
                    "DBInstanceStatus": "available"
                },
                {
                    "DBInstanceIdentifier": "analytics-mysql",
                    "Engine": "mysql",
                    "Endpoint": {"Address": "analytics.xyz.eu-west-1.rds.amazonaws.com", "Port": 3306},
                    "MasterUsername": "admin",
                    "AvailabilityZone": "eu-west-1c",
                    "IAMDatabaseAuthenticationEnabled": false,
                    "DBInstanceStatus": "available"
                }
            ]
        }"#;
        let found = parse_aws_rds_describe_json(sample, "us-east-1").unwrap();
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].engine, EngineKind::Postgres);
        assert_eq!(found[0].region, "us-west-2");
        assert!(found[0].iam_auth_enabled);
        let cfg = found[0].to_connection_config(true, Some("prod".into()));
        assert_eq!(cfg.env_tag, EnvTag::Prod);
        assert!(cfg.tls.enabled);
        assert_eq!(
            cfg.aws_iam.as_ref().map(|i| i.region.as_str()),
            Some("us-west-2")
        );

        let gcp = cloud_sql_proxy_tunnel("my-proj:us-central1:pg-main", 15432, None).unwrap();
        assert_eq!(gcp.command, "cloud-sql-proxy my-proj:us-central1:pg-main --port 15432");
        assert_eq!(gcp.local_port, Some(15432));

        let cf = cloudflare_access_tunnel("db.internal.example.com", 15433).unwrap();
        assert_eq!(
            cf.command,
            "cloudflared access tcp --hostname db.internal.example.com --url 127.0.0.1:15433"
        );
    }

    #[test]
    fn redshift_iam_builds_and_signs_provisioned_and_serverless_requests() {
        use manta_core::connection::{EngineOptions, RedshiftAuthMode};

        let creds = AwsCredentials {
            access_key_id: "AKIAIOSFODNN7EXAMPLE".into(),
            secret_access_key: "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY".into(),
            session_token: Some("session-tok-123".into()),
        };

        let mut cfg = ConnectionConfig::new("rs-prov", EngineKind::Redshift, EnvTag::Prod);
        cfg.host = Some("prod-cluster.abc123.us-east-1.redshift.amazonaws.com".into());
        cfg.username = Some("alice".into());
        cfg.default_database = Some("analytics".into());
        cfg.engine_options = Some(EngineOptions::Redshift {
            auth_mode: RedshiftAuthMode::AwsIam,
            aws_region: Some("us-east-1".into()),
            aws_profile: None,
            cluster_id: Some("prod-cluster".into()),
            workgroup: None,
        });

        let params = resolve_redshift_iam_params(&cfg).unwrap();
        let req = build_redshift_iam_request(&params, &creds, 1_736_944_200).unwrap();
        assert_eq!(req.method, "POST");
        assert_eq!(req.url, "https://redshift.us-east-1.amazonaws.com/");
        assert_eq!(req.host, "redshift.us-east-1.amazonaws.com");
        assert!(req.body.contains("Action=GetClusterCredentials"));
        assert!(req.body.contains("ClusterIdentifier=prod-cluster"));
        assert!(req.body.contains("DbUser=alice"));
        assert!(req.body.contains("DbName=analytics"));
        assert!(req.body.contains("Version=2012-12-01"));
        let auth = req
            .headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("authorization"))
            .unwrap()
            .1
            .as_str();
        assert!(auth.contains("Credential=AKIAIOSFODNN7EXAMPLE/20250115/us-east-1/redshift/aws4_request"));
        assert!(auth.contains("SignedHeaders=content-type;host;x-amz-date;x-amz-security-token"));

        // Serverless request
        let mut sl_cfg = ConnectionConfig::new("rs-sl", EngineKind::Redshift, EnvTag::Prod);
        sl_cfg.host = Some("bi-wg.123456.us-west-2.redshift-serverless.amazonaws.com".into());
        sl_cfg.default_database = Some("dev".into());
        sl_cfg.engine_options = Some(EngineOptions::Redshift {
            auth_mode: RedshiftAuthMode::AwsIam,
            aws_region: None,
            aws_profile: None,
            cluster_id: None,
            workgroup: None,
        });
        let sl_params = resolve_redshift_iam_params(&sl_cfg).unwrap();
        let sl_req = build_redshift_iam_request(&sl_params, &creds, 1_736_944_200).unwrap();
        assert_eq!(
            sl_req.url,
            "https://redshift-serverless.us-west-2.amazonaws.com/"
        );
        let target = sl_req
            .headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("x-amz-target"))
            .unwrap()
            .1
            .as_str();
        assert_eq!(target, "RedshiftServerless.GetCredentials");
        let body_json: serde_json::Value = serde_json::from_str(&sl_req.body).unwrap();
        assert_eq!(body_json["workgroupName"], "bi-wg");
        assert_eq!(body_json["dbName"], "dev");
        let sl_auth = sl_req
            .headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("authorization"))
            .unwrap()
            .1
            .as_str();
        assert!(
            sl_auth.contains(
                "Credential=AKIAIOSFODNN7EXAMPLE/20250115/us-west-2/redshift-serverless/aws4_request"
            )
        );
        assert!(sl_auth.contains(
            "SignedHeaders=content-type;host;x-amz-date;x-amz-security-token;x-amz-target"
        ));
    }

    #[test]
    fn parse_redshift_get_cluster_credentials_response_extracts_user_and_password() {
        let xml = r#"<GetClusterCredentialsResponse xmlns="http://redshift.amazonaws.com/doc/2012-12-01/">
            <GetClusterCredentialsResult>
                <DbUser>IAM:alice</DbUser>
                <DbPassword>Tmp&amp;Pass&lt;1&gt;&quot;&apos;99</DbPassword>
                <Expiration>2026-12-17T03:00:00Z</Expiration>
            </GetClusterCredentialsResult>
        </GetClusterCredentialsResponse>"#;
        let (u, p) = parse_redshift_credentials_xml(xml).unwrap();
        assert_eq!(u, "IAM:alice");
        assert_eq!(p, "Tmp&Pass<1>\"'99");

        let iam_xml = r#"<GetClusterCredentialsWithIAMResponse xmlns="http://redshift.amazonaws.com/doc/2012-12-01/">
            <GetClusterCredentialsWithIAMResult>
                <ClusterExtendedCredentials>
                    <DbUser>IAMR:analyst</DbUser>
                    <DbPassword>Secret123!</DbPassword>
                </ClusterExtendedCredentials>
            </GetClusterCredentialsWithIAMResult>
        </GetClusterCredentialsWithIAMResponse>"#;
        let (u2, p2) = parse_redshift_credentials_xml(iam_xml).unwrap();
        assert_eq!(u2, "IAMR:analyst");
        assert_eq!(p2, "Secret123!");

        let serverless_json = r#"{"dbUser":"IAMR:bi-role","dbPassword":"sl-temp-pw","expiration":1700000000.0}"#;
        let (su, sp) = parse_redshift_credentials_json(serverless_json).unwrap();
        assert_eq!(su, "IAMR:bi-role");
        assert_eq!(sp, "sl-temp-pw");

        let cli_provisioned_json = r#"{"DbUser":"IAM:bob","DbPassword":"cli-temp-pw","Expiration":"2026-12-17T03:00:00Z"}"#;
        let (cu, cp) = parse_redshift_credentials_json(cli_provisioned_json).unwrap();
        assert_eq!(cu, "IAM:bob");
        assert_eq!(cp, "cli-temp-pw");

        // Error redaction: missing DbUser must never leak DbPassword in the returned error.
        let leaky_xml = "<GetClusterCredentialsResponse><DbPassword>DO_NOT_LEAK_PW</DbPassword></GetClusterCredentialsResponse>";
        let err = parse_redshift_credentials_xml(leaky_xml).unwrap_err();
        assert!(!err.to_string().contains("DO_NOT_LEAK_PW"));

        let leaky_json = r#"{"dbPassword":"DO_NOT_LEAK_JSON_PW"}"#;
        let err2 = parse_redshift_credentials_json(leaky_json).unwrap_err();
        assert!(!err2.to_string().contains("DO_NOT_LEAK_JSON_PW"));

        // XML ErrorResponse and JSON error parsing.
        let xml_err = r#"<ErrorResponse><Error><Type>Sender</Type><Code>AccessDenied</Code><Message>Not authorized</Message></Error></ErrorResponse>"#;
        let parsed_xml_err = parse_redshift_credentials_xml(xml_err).unwrap_err();
        assert!(parsed_xml_err.to_string().contains("AccessDenied"));
        assert!(parsed_xml_err.to_string().contains("Not authorized"));

        let json_err = parse_redshift_aws_error(
            403,
            r#"{"__type":"AccessDeniedException","message":"Denied by IAM"}"#,
        );
        assert!(json_err.to_string().contains("AccessDeniedException"));
        assert!(json_err.to_string().contains("Denied by IAM"));
    }

    #[test]
    fn redshift_iam_handles_iam_identity_action_host_fallback_validation_and_redaction() {
        use manta_core::connection::{AwsIamAuthConfig, EngineOptions, RedshiftAuthMode};

        let creds = AwsCredentials {
            access_key_id: "AKIAIOSFODNN7EXAMPLE".into(),
            secret_access_key: "SUPER_SECRET_AWS_KEY".into(),
            session_token: Some("SUPER_SECRET_SESSION_TOKEN".into()),
        };
        let creds_dbg = format!("{creds:?}");
        assert!(!creds_dbg.contains("SUPER_SECRET_AWS_KEY"));
        assert!(!creds_dbg.contains("SUPER_SECRET_SESSION_TOKEN"));

        // Provisioned without username uses GetClusterCredentialsWithIAM and cfg.aws_iam fallback.
        let mut legacy_cfg = ConnectionConfig::new("rs-iam", EngineKind::Redshift, EnvTag::Prod);
        legacy_cfg.host = Some("dw-prod.xyz123.eu-west-1.redshift.amazonaws.com".into());
        legacy_cfg.aws_iam = Some(AwsIamAuthConfig {
            region: "eu-west-1".into(),
            profile: Some("analytics".into()),
        });
        let params = resolve_redshift_iam_params(&legacy_cfg).unwrap();
        assert_eq!(params.region, "eu-west-1");
        assert_eq!(params.profile.as_deref(), Some("analytics"));
        let req = build_redshift_iam_request(&params, &creds, 1_736_944_200).unwrap();
        assert!(req.body.contains("Action=GetClusterCredentialsWithIAM"));
        assert!(req.body.contains("ClusterIdentifier=dw-prod"));
        assert!(!req.body.contains("DbUser="));
        let req_dbg = format!("{req:?}");
        assert!(!req_dbg.contains("SUPER_SECRET_AWS_KEY"));
        assert!(!req_dbg.contains("SUPER_SECRET_SESSION_TOKEN"));
        assert!(!req_dbg.contains("ClusterIdentifier=dw-prod"));

        // Specifying both cluster_id and workgroup is rejected clearly.
        let mut both_cfg = ConnectionConfig::new("rs-both", EngineKind::Redshift, EnvTag::Prod);
        both_cfg.engine_options = Some(EngineOptions::Redshift {
            auth_mode: RedshiftAuthMode::AwsIam,
            aws_region: Some("us-east-1".into()),
            aws_profile: None,
            cluster_id: Some("c1".into()),
            workgroup: Some("w1".into()),
        });
        let err = resolve_redshift_iam_params(&both_cfg).unwrap_err();
        assert!(matches!(err, MantaError::Auth(_)));
        assert!(err.to_string().contains("not both"));

        // Non-AWS host without cluster_id or workgroup fails clearly.
        let mut local_cfg = ConnectionConfig::new("rs-local", EngineKind::Redshift, EnvTag::Local);
        local_cfg.host = Some("127.0.0.1".into());
        local_cfg.engine_options = Some(EngineOptions::Redshift {
            auth_mode: RedshiftAuthMode::AwsIam,
            aws_region: Some("us-east-1".into()),
            aws_profile: None,
            cluster_id: None,
            workgroup: None,
        });
        let err2 = resolve_redshift_iam_params(&local_cfg).unwrap_err();
        assert!(matches!(err2, MantaError::Auth(_)));
    }

    #[test]
    fn redshift_iam_rejects_malicious_regions_cli_flag_injection_and_polishes_sigv4_xml() {
        use manta_core::connection::{EngineOptions, RedshiftAuthMode};

        for bad_region in [
            "",
            "useast1",
            "US-EAST-1",
            "-us-east-1",
            "us-east-1-",
            "us east-1",
            "us-east-1\n",
            "us-east-1@evil.com:8443#",
            "us-east-1/../../meta-data",
        ] {
            let err = validate_aws_region(bad_region).unwrap_err();
            assert!(
                matches!(err, MantaError::Auth(_)),
                "region {bad_region:?} must fail with Auth, got {err:?}"
            );
        }
        assert_eq!(validate_aws_region("us-east-1").unwrap(), "us-east-1");
        assert_eq!(validate_aws_region("cn-north-1").unwrap(), "cn-north-1");

        // Malicious region in EngineOptions is rejected.
        let mut evil_cfg = ConnectionConfig::new("rs-evil", EngineKind::Redshift, EnvTag::Prod);
        evil_cfg.engine_options = Some(EngineOptions::Redshift {
            auth_mode: RedshiftAuthMode::AwsIam,
            aws_region: Some("us-east-1@evil.com:8443#".into()),
            aws_profile: None,
            cluster_id: Some("my-cluster".into()),
            workgroup: None,
        });
        assert!(matches!(
            resolve_redshift_iam_params(&evil_cfg),
            Err(MantaError::Auth(_))
        ));

        // Malicious region smuggled in Redshift hostname is never inferred.
        let mut ssrf_host_cfg =
            ConnectionConfig::new("rs-ssrf-host", EngineKind::Redshift, EnvTag::Prod);
        ssrf_host_cfg.host = Some("c.x.us-1@169.254.169.254#.redshift.amazonaws.com".into());
        ssrf_host_cfg.engine_options = Some(EngineOptions::Redshift {
            auth_mode: RedshiftAuthMode::AwsIam,
            aws_region: None,
            aws_profile: None,
            cluster_id: None,
            workgroup: None,
        });
        assert!(matches!(
            resolve_redshift_iam_params(&ssrf_host_cfg),
            Err(MantaError::Auth(_))
        ));

        // CLI argument validation rejects leading '-' and NUL/control chars.
        let base_params = RedshiftIamParams {
            target: RedshiftIamTarget::Provisioned {
                cluster_id: "prod-rs".into(),
                db_user: Some("alice".into()),
            },
            region: "us-east-1".into(),
            profile: Some("analytics".into()),
            db_name: Some("dev".into()),
        };
        let valid_args = build_redshift_cli_args(&base_params).unwrap();
        assert!(valid_args.contains(&"--profile=analytics".to_string()));
        assert!(valid_args.contains(&"--region=us-east-1".to_string()));
        assert!(valid_args.contains(&"--cluster-identifier=prod-rs".to_string()));
        assert!(valid_args.contains(&"--db-user=alice".to_string()));
        assert!(valid_args.contains(&"--db-name=dev".to_string()));

        for bad_params in [
            RedshiftIamParams {
                profile: Some("--output=text".into()),
                ..base_params.clone()
            },
            RedshiftIamParams {
                profile: Some("  --output=text".into()),
                ..base_params.clone()
            },
            RedshiftIamParams {
                db_name: Some("-bad".into()),
                ..base_params.clone()
            },
            RedshiftIamParams {
                target: RedshiftIamTarget::Provisioned {
                    cluster_id: "-evil-cluster".into(),
                    db_user: None,
                },
                ..base_params.clone()
            },
            RedshiftIamParams {
                target: RedshiftIamTarget::Provisioned {
                    cluster_id: "prod\0rs".into(),
                    db_user: None,
                },
                ..base_params.clone()
            },
            RedshiftIamParams {
                target: RedshiftIamTarget::Serverless {
                    workgroup: "--endpoint-url=https://evil".into(),
                },
                ..base_params
            },
        ] {
            assert!(
                matches!(build_redshift_cli_args(&bad_params), Err(MantaError::Auth(_))),
                "bad CLI params must be rejected: {bad_params:?}"
            );
        }

        // Empty/whitespace session_token is omitted from signed headers, cn-* uses .amazonaws.com.cn,
        // and URLs with query strings are explicitly rejected.
        let creds_blank_tok = AwsCredentials {
            access_key_id: "AKIAIOSFODNN7EXAMPLE".into(),
            secret_access_key: "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY".into(),
            session_token: Some("   ".into()),
        };
        let cn_params = RedshiftIamParams {
            target: RedshiftIamTarget::Provisioned {
                cluster_id: "cn-rs".into(),
                db_user: Some("alice".into()),
            },
            region: "cn-north-1".into(),
            profile: None,
            db_name: None,
        };
        let cn_req = build_redshift_iam_request(&cn_params, &creds_blank_tok, 1_736_944_200).unwrap();
        assert_eq!(cn_req.url, "https://redshift.cn-north-1.amazonaws.com.cn/");
        assert!(!cn_req
            .headers
            .iter()
            .any(|(k, _)| k.eq_ignore_ascii_case("x-amz-security-token")));

        let qs_err = sign_aws_v4_request(
            "POST",
            "https://redshift.us-east-1.amazonaws.com/?Action=GetClusterCredentials",
            "redshift.us-east-1.amazonaws.com",
            "us-east-1",
            "redshift",
            "application/x-www-form-urlencoded",
            &[],
            "",
            &creds_blank_tok,
            1_736_944_200,
        )
        .unwrap_err();
        assert!(matches!(qs_err, MantaError::Auth(_)));

        // Self-closing tag before populated tag should not abort XML extraction.
        let self_close_xml = "<GetClusterCredentialsResponse><DbUser/><DbUser>IAM:alice</DbUser><DbPassword>pw123</DbPassword></GetClusterCredentialsResponse>";
        let (u, p) = parse_redshift_credentials_xml(self_close_xml).unwrap();
        assert_eq!(u, "IAM:alice");
        assert_eq!(p, "pw123");
    }

    #[cfg(feature = "http-driver")]
    #[tokio::test]
    async fn redshift_iam_http_round_trip_against_mock_servers() {
        use manta_core::connection::{EngineOptions, RedshiftAuthMode};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let srv = tokio::spawn(async move {
            for _ in 0..2 {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let mut buf = vec![0u8; 8192];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let raw = String::from_utf8_lossy(&buf[..n]).to_string();
                let resp_body = if raw.contains("RedshiftServerless.GetCredentials") {
                    assert!(raw.contains("AWS4-HMAC-SHA256"));
                    assert!(raw.contains("bi-wg"));
                    r#"{"dbUser":"IAMR:wg-user","dbPassword":"wg-mock-password"}"#.to_string()
                } else {
                    assert!(raw.contains("Action=GetClusterCredentials"));
                    assert!(raw.contains("ClusterIdentifier=my-rs"));
                    "<GetClusterCredentialsResponse><GetClusterCredentialsResult><DbUser>IAM:alice</DbUser><DbPassword>rs-mock-password</DbPassword></GetClusterCredentialsResult></GetClusterCredentialsResponse>".to_string()
                };
                let ctype = if raw.contains("RedshiftServerless.GetCredentials") {
                    "application/x-amz-json-1.1"
                } else {
                    "text/xml"
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp_body}",
                    resp_body.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            }
        });

        let secrets = ResolvedSecrets {
            aws_access_key_id: Some("AKIAIOSFODNN7EXAMPLE".into()),
            aws_secret_access_key: Some("wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY".into()),
            ..Default::default()
        };
        let endpoint = format!("http://127.0.0.1:{port}");

        let mut prov_cfg = ConnectionConfig::new("rs", EngineKind::Redshift, EnvTag::Prod);
        prov_cfg.username = Some("alice".into());
        prov_cfg.engine_options = Some(EngineOptions::Redshift {
            auth_mode: RedshiftAuthMode::AwsIam,
            aws_region: Some("us-east-1".into()),
            aws_profile: None,
            cluster_id: Some("my-rs".into()),
            workgroup: None,
        });
        let (pu, pp) = resolve_redshift_iam_credentials_with_endpoint(
            &prov_cfg,
            &secrets,
            Some(&endpoint),
        )
        .await
        .unwrap();
        assert_eq!(pu, "IAM:alice");
        assert_eq!(pp, "rs-mock-password");

        let mut sl_cfg = ConnectionConfig::new("rs-sl", EngineKind::Redshift, EnvTag::Prod);
        sl_cfg.engine_options = Some(EngineOptions::Redshift {
            auth_mode: RedshiftAuthMode::AwsIam,
            aws_region: Some("us-west-2".into()),
            aws_profile: None,
            cluster_id: None,
            workgroup: Some("bi-wg".into()),
        });
        let (su, sp) = resolve_redshift_iam_credentials_with_endpoint(
            &sl_cfg,
            &secrets,
            Some(&endpoint),
        )
        .await
        .unwrap();
        assert_eq!(su, "IAMR:wg-user");
        assert_eq!(sp, "wg-mock-password");

        srv.abort();
    }

    const TEST_RSA_PKCS8_PEM: &str = "-----BEGIN PRIVATE KEY-----\n\
MIIEvQIBADANBgkqhkiG9w0BAQEFAASCBKcwggSjAgEAAoIBAQDNmDQ60JWgAupK\n\
AKPNXEz0kVjeVV3E9I2l6utjR+bRE80ybWiLtSSRRWdKAjlIaRSSFE4xpDIkO4Ur\n\
ohzImJ3SkdVa6sTw+vT4XzumlAu9hSQrBw+krRrJMAf5T0sLp4lKjWMN8m2Rt02t\n\
aobdYrQvDsKECZPJvHoS95puupSK9p+NLnqYIi4URpm9W5r30+0oTqxV/TBsyTPs\n\
7xgjR+jQjWsC4yM0S9BvmYrIrtP0qArmWbtiQpcVPNJf/YhpUwgl2uLizf1KIezN\n\
gVRAHW4DZ1u6Lf/bU719GGLZZ6dbUnI86G+uTxzTxe65ZOZRiGYey0q8wKsj+Rme\n\
PrDR+8rnAgMBAAECggEAHMkqxvFdgcHmu+XLCX3a6INRRg/9yQ3Up151BrmSf8Od\n\
/2mCMc1zCUQGaj5VduX/k1R0fk7XFmufAbT5Ar0bm9f/X3Nvj64TjpMG7xPbcPWr\n\
UrryXcQ+89xdwXJwt3kFqAKT0+gVn0li/tzjdSvUvqH6ajJNFvnkvbMdVFObaLlO\n\
z/c1Y+p5EJk2p8ReR4fAE867rnctYzons8VcC0FFWbXX60XYzgrTG6HeIW02sfui\n\
t7x768Zed4H8vY8iyLPpuM6IUtHjpmVfGGkJtqHc9OEKiHy2XZY0E/OL7se99oOp\n\
H0YDGJmuVjL0sEOosgDQQAUEHB8Gjgcxz9jwbIxjAQKBgQD0BHAONODg98JcXJml\n\
IT34YpOnlFlGhmmGvI5PZR2954Rl18R9cLFPazVMxQfxStkoImSvUWANuLXg4RbH\n\
00yQy6VDN4JGsqMM+nnLTwZZVgDqHQOCBaTPOZXohahe8l2MT9bgRQqvJqrmKUlY\n\
quBxWfhLlOYTLLV4UF9vSOhnFwKBgQDXsMAPOtyAzlYPX46uTvDOSMbcqQJwar0c\n\
nn5AIgGHrK9AgY6TWpo/qk6LJXvOYBcRip6R+SmsA+hb+G6qfqBmezwQkOXB93Bv\n\
2Ci7Kz5DItq+IDM6XezubUHBdcr6yca1MEXxp2d/wgyrLeTYQxIh1IYak5FP9RhV\n\
5HMANeocsQKBgCGdSuJqHmBfQQMALpo0zhidW8HGCdZRRdAtwVzmjQZQEkkFRCgT\n\
khlip2D/82wl52xD8KLGDvlU7Jkh6MV2MiHwK7/qsaOTkCqFhqmfJTzBQDb/8C/F\n\
H0L8p830O5F4ybI+fVc/q40dQoWaQmRYhbqXrkCbLmaNziHY0Iy/+mPZAoGAHEiv\n\
Rs//LlzgaC+ttCnh5gshGLqI+Vjl56TZBWvwK2x3psvWeHg/Fe4tUo3dyFhNbh1x\n\
Yc78qfPxOm4/hNgKDKZIYBvAJUlfUytTXAf1qDQf3yK11QeQFEv7fXUG4xAmoIfu\n\
BBxhtB0sMB5ajgltjUYjN8T2HzgSsuC8O+DWDGECgYEA13FQ0lFJ5vLgiEYjUfvy\n\
UhnnaHwk0w3EijNKgBrV2U5gXUI41dcmjTUqOhV4IYkxfVDfhHbBeUC0ylJ3pFM7\n\
+i7mweADXn7F/e5yOFKnrqqu9GlLXqwV1XDYu0cjorGhPj5VVJqzR2CJH6ZlS8xm\n\
6WUA+VmxEghiQr2gOVpjo70=\n\
-----END PRIVATE KEY-----\n";

    #[test]
    fn rs256_jwt_signer_and_sigv4_http_request_signer_match_known_test_vectors() {
        let fp = rsa_spki_sha256_fingerprint(TEST_RSA_PKCS8_PEM).unwrap();
        assert_eq!(fp, "SHA256:WLnjpO8zTeIZwChD0sJpXosDZvlKfBFSpFReqUl/Bzo=");

        let claims = serde_json::json!({
            "iss": format!("MYORG-MYACCT.ALICE.{fp}"),
            "sub": "MYORG-MYACCT.ALICE",
            "iat": 1_736_944_200,
            "exp": 1_736_947_740,
        });
        let jwt = sign_rs256_jwt(TEST_RSA_PKCS8_PEM, &claims).unwrap();
        let parts: Vec<&str> = jwt.split('.').collect();
        assert_eq!(parts.len(), 3);
        assert!(!jwt.contains('='));

        // Verify header, claims, and RS256 cryptographic signature using ring's public key verifier.
        let header_json: serde_json::Value =
            serde_json::from_slice(&base64url_decode_test(parts[0])).unwrap();
        assert_eq!(header_json, serde_json::json!({"alg": "RS256", "typ": "JWT"}));
        let payload_json: serde_json::Value =
            serde_json::from_slice(&base64url_decode_test(parts[1])).unwrap();
        assert_eq!(payload_json, claims);
        let kp = parse_pkcs8_rsa_keypair(TEST_RSA_PKCS8_PEM).unwrap();
        let pub_key = ring::signature::UnparsedPublicKey::new(
            &ring::signature::RSA_PKCS1_2048_8192_SHA256,
            kp.public().as_ref(),
        );
        let signing_input = format!("{}.{}", parts[0], parts[1]);
        let sig = base64url_decode_test(parts[2]);
        pub_key
            .verify(signing_input.as_bytes(), &sig)
            .expect("RS256 JWT signature must verify cryptographically");

        // Reject PKCS#1 with explicit PKCS#8 guidance and zero key-material echoing.
        let pkcs1_err = sign_rs256_jwt(
            "-----BEGIN RSA PRIVATE KEY-----\nSECRET_KEY_MATERIAL\n-----END RSA PRIVATE KEY-----",
            &claims,
        )
        .unwrap_err();
        assert!(pkcs1_err.to_string().contains("PKCS#8"));
        assert!(!pkcs1_err.to_string().contains("SECRET_KEY_MATERIAL"));

        let creds = AwsCredentials {
            access_key_id: "AKIAIOSFODNN7EXAMPLE".into(),
            secret_access_key: "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY".into(),
            session_token: Some("session-tok-123".into()),
        };
        let body = br#"{"QueryString":"SELECT 1","WorkGroup":"primary"}"#;
        let headers = vec![
            ("Content-Type".into(), "application/x-amz-json-1.1".into()),
            ("X-Amz-Target".into(), "AmazonAthena.StartQueryExecution".into()),
        ];
        let signed = sign_aws_http_request_at(
            &creds,
            "us-east-1",
            "athena",
            "POST",
            "https://athena.us-east-1.amazonaws.com/",
            &headers,
            body,
            1_736_944_200,
        )
        .unwrap();
        let find_h = |name: &str| {
            signed
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(name))
                .map(|(_, v)| v.as_str())
        };
        assert_eq!(find_h("x-amz-date"), Some("20250115T123000Z"));
        assert!(find_h("x-amz-content-sha256").is_some_and(|h| h.len() == 64));
        assert_eq!(find_h("x-amz-security-token"), Some("session-tok-123"));
        let auth = find_h("authorization").unwrap();
        assert!(auth.contains(
            "Credential=AKIAIOSFODNN7EXAMPLE/20250115/us-east-1/athena/aws4_request"
        ));
        assert!(auth.contains("SignedHeaders=content-type;host;x-amz-content-sha256;x-amz-date;x-amz-security-token;x-amz-target"));
    }

    #[test]
    fn resolve_aws_credentials_supports_static_env_and_export_json() {
        use manta_core::connection::AwsAuthMode;

        let secrets = ResolvedSecrets {
            aws_access_key_id: Some("AKIASTATIC".into()),
            aws_secret_access_key: Some("STATICSECRET".into()),
            aws_session_token: Some("STATICTOK".into()),
            ..Default::default()
        };
        let resolved = resolve_aws_credentials(AwsAuthMode::StaticKeys, None, &secrets).unwrap();
        assert_eq!(resolved.access_key_id, "AKIASTATIC");
        assert_eq!(resolved.secret_access_key, "STATICSECRET");
        assert_eq!(resolved.session_token.as_deref(), Some("STATICTOK"));

        let missing_err =
            resolve_aws_credentials(AwsAuthMode::StaticKeys, None, &ResolvedSecrets::default())
                .unwrap_err();
        assert!(matches!(missing_err, MantaError::Auth(_)));

        let exported = parse_aws_export_credentials_json(
            r#"{"Version":1,"AccessKeyId":"AKIASSO","SecretAccessKey":"SSOSECRET","SessionToken":"SSOTOK"}"#,
        )
        .unwrap();
        assert_eq!(exported.access_key_id, "AKIASSO");
        assert_eq!(exported.secret_access_key, "SSOSECRET");
        assert_eq!(exported.session_token.as_deref(), Some("SSOTOK"));

        let bad_export =
            parse_aws_export_credentials_json(r#"{"SecretAccessKey":"DO_NOT_LEAK"}"#).unwrap_err();
        assert!(!bad_export.to_string().contains("DO_NOT_LEAK"));
    }

    #[test]
    fn sigv4_http_signer_hardens_headers_urls_and_jwt_claims() {
        let creds = AwsCredentials {
            access_key_id: "AKIAIOSFODNN7EXAMPLE".into(),
            secret_access_key: "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY".into(),
            session_token: Some("real-tok".into()),
        };

        // 1. Protected headers passed by caller never override signed values or duplicate in output,
        //    and duplicate case-insensitive custom headers are comma-joined consistently.
        let dirty_headers = vec![
            ("Host".into(), "evil.example.com".into()),
            ("X-Amz-Date".into(), "19990101T000000Z".into()),
            ("x-amz-content-sha256".into(), "deadbeef".into()),
            ("X-Amz-Security-Token".into(), "stale-tok".into()),
            ("Authorization".into(), "Bearer bogus".into()),
            ("X-Foo".into(), "  alpha  ".into()),
            ("x-foo".into(), "beta   gamma".into()),
        ];
        let signed = sign_aws_http_request_at(
            &creds,
            "us-east-1",
            "athena",
            "POST",
            "https://athena.us-east-1.amazonaws.com/",
            &dirty_headers,
            b"{}",
            1_736_944_200,
        )
        .unwrap();
        let x_foo: Vec<&str> = signed
            .iter()
            .filter(|(k, _)| k.eq_ignore_ascii_case("x-foo"))
            .map(|(_, v)| v.as_str())
            .collect();
        assert_eq!(x_foo, vec!["alpha,beta gamma"]);
        assert!(
            !signed.iter().any(|(k, _)| k.eq_ignore_ascii_case("host")),
            "host must not be emitted from caller headers"
        );
        assert_eq!(
            signed
                .iter()
                .filter(|(k, _)| k.eq_ignore_ascii_case("authorization"))
                .count(),
            1
        );
        let auth = signed
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("authorization"))
            .unwrap()
            .1
            .as_str();
        assert!(auth.starts_with("AWS4-HMAC-SHA256 "));
        assert!(auth.contains("SignedHeaders=host;x-amz-content-sha256;x-amz-date;x-amz-security-token;x-foo"));
        let sha_vals: Vec<&str> = signed
            .iter()
            .filter(|(k, _)| k.eq_ignore_ascii_case("x-amz-content-sha256"))
            .map(|(_, v)| v.as_str())
            .collect();
        assert_eq!(
            sha_vals,
            vec!["44136fa355b3678a1146ad16f7e8649e94fb4fc21fe77e8310c060f61caaff8a"]
        );

        // Compare signature against a clean call that passes pre-joined X-Foo: signature must match!
        let clean = sign_aws_http_request_at(
            &creds,
            "us-east-1",
            "athena",
            "POST",
            "https://athena.us-east-1.amazonaws.com/",
            &[("X-Foo".into(), "alpha,beta gamma".into())],
            b"{}",
            1_736_944_200,
        )
        .unwrap();
        assert_eq!(
            clean
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("authorization"))
                .unwrap()
                .1,
            auth
        );

        // Invalid header names/values rejected.
        for bad_hdr in [
            ("", "v"),
            ("   ", "v"),
            ("X:Bad", "v"),
            ("X Bad", "v"),
            ("X\r\nBad", "v"),
            ("X-Ok", "bad\r\nInjected: 1"),
            ("X-Ok", "bad\0val"),
        ] {
            let err = sign_aws_http_request_at(
                &creds,
                "us-east-1",
                "athena",
                "POST",
                "https://athena.us-east-1.amazonaws.com/",
                &[(bad_hdr.0.into(), bad_hdr.1.into())],
                b"{}",
                1_736_944_200,
            )
            .unwrap_err();
            assert!(matches!(err, MantaError::Auth(_)), "{bad_hdr:?}");
        }

        // 2. URL parsing & canonicalization
        assert_eq!(
            parse_sigv4_url_parts("https://sts.amazonaws.com?Action=GetCallerIdentity").unwrap(),
            (
                "sts.amazonaws.com".into(),
                "/".into(),
                "Action=GetCallerIdentity".into()
            )
        );
        assert_eq!(
            parse_sigv4_url_parts(
                "https://athena.us-east-1.amazonaws.com/?NextToken=abc%3D%3D&b=hello%20world&a=1+2"
            )
            .unwrap(),
            (
                "athena.us-east-1.amazonaws.com".into(),
                "/".into(),
                "NextToken=abc%3D%3D&a=1%2B2&b=hello%20world".into()
            )
        );
        assert_eq!(
            parse_sigv4_url_parts("https://example.amazonaws.com/a/b%20c/../d").unwrap(),
            ("example.amazonaws.com".into(), "/a/d".into(), String::new())
        );
        assert_eq!(
            parse_sigv4_url_parts("https://example.amazonaws.com/a/b%20c/d/").unwrap(),
            (
                "example.amazonaws.com".into(),
                "/a/b%20c/d/".into(),
                String::new()
            )
        );
        for bad_url in [
            "ftp://athena.us-east-1.amazonaws.com/",
            "https://user:pass@athena.us-east-1.amazonaws.com/",
            "https://athena.us-east-1.amazonaws.com/#frag",
            "https://athena.us-east-1.amazonaws.com/path with space",
            "https://athena.us-east-1.amazonaws.com/?bad=%ZZ",
        ] {
            let err = parse_sigv4_url_parts(bad_url).unwrap_err();
            assert!(matches!(err, MantaError::Auth(_)), "{bad_url}");
        }

        // 3. INI empty values ignored & generalized CLI validation message
        let ini = "[prod]\naws_access_key_id = \naws_secret_access_key = secret\n";
        assert!(parse_aws_credentials_ini(ini, "prod").is_none());
        let cli_err = validate_cli_arg("aws_profile", "--bad").unwrap_err();
        assert!(cli_err.to_string().contains("invalid AWS CLI parameter"));

        // 4. RS256 JWT rejects non-object claims
        for bad_claims in [
            serde_json::json!(["not", "object"]),
            serde_json::json!("string"),
            serde_json::Value::Null,
        ] {
            let err = sign_rs256_jwt(TEST_RSA_PKCS8_PEM, &bad_claims).unwrap_err();
            assert!(matches!(err, MantaError::Auth(_)));
        }
    }

    fn base64url_decode_test(input: &str) -> Vec<u8> {
        let mut val = 0u32;
        let mut valb = -8i32;
        let mut out = Vec::new();
        for &b in input.as_bytes() {
            let d = match b {
                b'A'..=b'Z' => b - b'A',
                b'a'..=b'z' => b - b'a' + 26,
                b'0'..=b'9' => b - b'0' + 52,
                b'-' => 62,
                b'_' => 63,
                _ => panic!("unexpected base64url byte {b}"),
            };
            val = (val << 6) | u32::from(d);
            valb += 6;
            if valb >= 0 {
                out.push(((val >> valb) & 0xff) as u8);
                valb -= 8;
            }
        }
        out
    }
}
