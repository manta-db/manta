//! Cloud authentication & discovery:
//! - AWS RDS / Aurora IAM authentication token signing (SigV4 presigned token via `ring`
//!   HMAC-SHA256, with AWS CLI fallback for SSO/IMDS/AssumeRole profiles).
//! - AWS RDS / Aurora instance discovery from AWS CLI profiles (`aws rds describe-db-instances`).
//! - Ready-to-run `TunnelCommandConfig` presets for Google Cloud SQL Auth Proxy and
//!   Cloudflare Access (`cloudflared access tcp`).

use std::collections::BTreeMap;
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use manta_core::connection::{
    AwsIamAuthConfig, ConnectionConfig, EngineKind, EnvTag, TlsConfig, TunnelCommandConfig,
    default_tunnel_ready_timeout_secs,
};
use manta_core::{MantaError, Result};
use ring::digest::{SHA256, digest};
use ring::hmac;
use serde::Deserialize;

const RDS_TOKEN_EXPIRES_SECS: u32 = 900;

/// Static or session AWS credentials for SigV4 signing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AwsCredentials {
    pub access_key_id: String,
    pub secret_access_key: String,
    pub session_token: Option<String>,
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

    let k_date = hmac_sha256(
        format!("AWS4{}", creds.secret_access_key).as_bytes(),
        date_stamp.as_bytes(),
    );
    let k_region = hmac_sha256(&k_date, region.as_bytes());
    let k_service = hmac_sha256(&k_region, b"rds-db");
    let k_signing = hmac_sha256(&k_service, b"aws4_request");
    let signature = hex_lower(&hmac_sha256(&k_signing, string_to_sign.as_bytes()));

    format!("{authority}/?{canonical_query}&X-Amz-Signature={signature}")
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

    let path = std::env::var("AWS_SHARED_CREDENTIALS_FILE")
        .ok()
        .map(std::path::PathBuf::from)
        .or_else(|| dirs::home_dir().map(|h| h.join(".aws").join("credentials")))?;
    let content = std::fs::read_to_string(path).ok()?;
    parse_aws_credentials_ini(&content, wanted_profile.unwrap_or("default"))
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
            let val = v.trim().to_string();
            match key.as_str() {
                "aws_access_key_id" => ak = Some(val),
                "aws_secret_access_key" => sk = Some(val),
                "aws_session_token" => tok = Some(val),
                _ => {}
            }
        }
    }
    Some(AwsCredentials {
        access_key_id: ak?,
        secret_access_key: sk?,
        session_token: tok.filter(|t| !t.is_empty()),
    })
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> Vec<u8> {
    let k = hmac::Key::new(hmac::HMAC_SHA256, key);
    hmac::sign(&k, data).as_ref().to_vec()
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
}
