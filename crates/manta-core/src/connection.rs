//! Connection configuration, environment/access policies, and secret contracts.

use std::fmt;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::driver::DataModel;
use crate::engine_spec::{
    CLICKHOUSE_SPEC, DUCKDB_SPEC, EngineSpec, MARIADB_SPEC, MONGODB_SPEC, MSSQL_SPEC, MYSQL_SPEC,
    POSTGRES_SPEC, REDIS_SPEC, SQLITE_SPEC,
};

/// Supported database engines across tabular, document, and key-value models.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum EngineKind {
    Postgres,
    MySql,
    MariaDb,
    Sqlite,
    MsSql,
    ClickHouse,
    DuckDb,
    MongoDb,
    Redis,
}

impl EngineKind {
    /// All supported database engines in connection-picker order.
    pub const ALL: &'static [Self] = &[
        Self::Sqlite,
        Self::Postgres,
        Self::MySql,
        Self::MariaDb,
        Self::MsSql,
        Self::DuckDb,
        Self::ClickHouse,
        Self::MongoDb,
        Self::Redis,
    ];

    /// Returns the static declarative specification for this engine.
    pub const fn spec(self) -> &'static EngineSpec {
        match self {
            Self::Postgres => &POSTGRES_SPEC,
            Self::MySql => &MYSQL_SPEC,
            Self::MariaDb => &MARIADB_SPEC,
            Self::Sqlite => &SQLITE_SPEC,
            Self::MsSql => &MSSQL_SPEC,
            Self::ClickHouse => &CLICKHOUSE_SPEC,
            Self::DuckDb => &DUCKDB_SPEC,
            Self::MongoDb => &MONGODB_SPEC,
            Self::Redis => &REDIS_SPEC,
        }
    }

    /// Returns the primary data model exposed by this engine.
    pub const fn data_model(&self) -> DataModel {
        self.spec().data_model
    }

    /// Returns a compact UI badge label identifying the engine.
    pub const fn short_badge(&self) -> &'static str {
        self.spec().short_badge
    }

    /// Returns the implicit default database name when a connection has no `default_database` configured.
    pub const fn implicit_default_database(&self) -> Option<&'static str> {
        self.spec().implicit_default_database
    }
}

/// Environment classification used for visual indicators and safety warnings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum EnvTag {
    #[default]
    Local,
    Staging,
    Prod,
}

/// Write-gating policy applied to a connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum AccessMode {
    ReadOnly,
    #[default]
    ApprovalRequired,
    AutoApprove,
}

/// TLS configuration for encrypted database connections.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct TlsConfig {
    pub enabled: bool,
    pub ca_cert_path: Option<PathBuf>,
    pub client_cert_path: Option<PathBuf>,
    pub client_key_secret_ref: Option<String>,
    pub danger_accept_invalid_certs: bool,
}

/// SSH authentication method derived from a hop's configuration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum SshAuthMethod {
    #[default]
    Password,
    PrivateKey,
    Agent,
}

/// First-hop SSH jump host (ProxyJump / bastion) reached before the target SSH server.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SshJumpConfig {
    pub host: String,
    pub port: u16,
    pub username: String,
    pub private_key_path: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub use_agent: bool,
}

impl SshJumpConfig {
    /// Returns the authentication method configured for this jump host.
    pub fn auth_method(&self) -> SshAuthMethod {
        if self.use_agent {
            SshAuthMethod::Agent
        } else if self.private_key_path.is_some() {
            SshAuthMethod::PrivateKey
        } else {
            SshAuthMethod::Password
        }
    }
}

/// SSH bastion/tunnel configuration for remote database connections.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SshConfig {
    pub host: String,
    pub port: u16,
    pub username: String,
    pub private_key_path: Option<PathBuf>,
    pub secret_ref: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub use_agent: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jump_host: Option<SshJumpConfig>,
}

impl SshConfig {
    /// Returns the authentication method configured for the target SSH host.
    pub fn auth_method(&self) -> SshAuthMethod {
        if self.use_agent {
            SshAuthMethod::Agent
        } else if self.private_key_path.is_some() {
            SshAuthMethod::PrivateKey
        } else {
            SshAuthMethod::Password
        }
    }
}

/// Default seconds to wait for a custom tunnel command to open its loopback port.
pub const DEFAULT_TUNNEL_READY_TIMEOUT_SECS: u32 = 15;

/// Serde default for `TunnelCommandConfig::ready_timeout_secs`.
pub fn default_tunnel_ready_timeout_secs() -> u32 {
    DEFAULT_TUNNEL_READY_TIMEOUT_SECS
}

/// Dynamic secret source resolved at connect time instead of storing a static password.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CredentialSource {
    /// Reads password from an environment variable (e.g. `DB_PASSWORD`).
    Env { var: String },
    /// Reads trimmed secret text from a local file (e.g. `/run/secrets/db_pass`).
    File { path: PathBuf },
    /// Executes a local command and reads trimmed stdout.
    Command { command: String },
    /// Fetches a secret via the 1Password CLI (`op read <reference>`).
    OnePassword { reference: String },
    /// Fetches a secret via HashiCorp Vault CLI (`vault kv get -field=<field> <path>`).
    Vault { path: String, field: String },
}

/// Reusable named credential profile shared across connections.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CredentialProfile {
    pub id: String,
    pub name: String,
    pub source: CredentialSource,
}

/// Reusable named SSH tunnel profile shared across connections.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SshTunnelProfile {
    pub id: String,
    pub name: String,
    pub ssh: SshConfig,
}

/// AWS RDS / Aurora IAM authentication configuration (generates a 15-minute SigV4 token).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AwsIamAuthConfig {
    pub region: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
}

/// SOCKS5 proxy tunnel configuration (RFC 1928 / RFC 1929 username-password auth).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Socks5ProxyConfig {
    pub host: String,
    pub port: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
}

/// Local command spawned to forward a loopback port to a remote database
/// (e.g. `kubectl port-forward`, `cloud-sql-proxy`, `cloudflared`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TunnelCommandConfig {
    pub command: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_port: Option<u16>,
    #[serde(default = "default_tunnel_ready_timeout_secs")]
    pub ready_timeout_secs: u32,
}

/// Persistent connection metadata (excluding raw secret material).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnectionConfig {
    pub id: String,
    pub name: String,
    pub engine: EngineKind,
    pub env_tag: EnvTag,
    pub host: Option<String>,
    pub port: Option<u16>,
    pub username: Option<String>,
    pub default_database: Option<String>,
    pub file_path: Option<PathBuf>,
    pub secret_ref: Option<String>,
    pub tls: TlsConfig,
    pub ssh: Option<SshConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tunnel_command: Option<TunnelCommandConfig>,
    pub project_repo_path: Option<PathBuf>,
    pub access_mode: AccessMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub favorite: bool,
    /// Seconds an agent read may run before the bridge cancels it; 0 means no limit.
    #[serde(default = "default_agent_query_timeout_secs")]
    pub agent_query_timeout_secs: u32,
    /// Optional inline dynamic secret source (env, file, command, 1Password, Vault).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential_source: Option<CredentialSource>,
    /// Optional reference to a reusable [`CredentialProfile`] id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential_profile_id: Option<String>,
    /// Optional reference to a reusable [`SshTunnelProfile`] id (used when `ssh` is `None`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ssh_profile_id: Option<String>,
    /// Optional AWS RDS / Aurora IAM token authentication.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub aws_iam: Option<AwsIamAuthConfig>,
    /// Optional SOCKS5 proxy tunnel (used when `ssh` and `tunnel_command` are `None`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub socks5_proxy: Option<Socks5ProxyConfig>,
}

/// Agent read time limit given to new and pre-existing connections.
pub const DEFAULT_AGENT_QUERY_TIMEOUT_SECS: u32 = 30;

/// Serde default for `agent_query_timeout_secs`.
pub fn default_agent_query_timeout_secs() -> u32 {
    DEFAULT_AGENT_QUERY_TIMEOUT_SECS
}

/// Maximum number of tags stored on a single connection.
pub const MAX_CONNECTION_TAGS: usize = 16;
/// Maximum length (in Unicode scalar values) of a single tag.
pub const MAX_TAG_CHARS: usize = 48;

/// Trims a connection group name; empty or whitespace-only strings become `None`.
pub fn normalize_group(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

/// Normalizes a sequence of raw tag strings: splits embedded commas, trims whitespace,
/// truncates to [`MAX_TAG_CHARS`] Unicode scalar values, re-trims, drops empties,
/// deduplicates case-insensitively (preserving first-seen casing and order), and caps at
/// [`MAX_CONNECTION_TAGS`].
pub fn normalize_tags<I, S>(raw: I) -> Vec<String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut out: Vec<String> = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    for item in raw {
        for piece in item.as_ref().split(',') {
            let trimmed = piece.trim();
            if trimmed.is_empty() {
                continue;
            }
            let truncated: String = trimmed.chars().take(MAX_TAG_CHARS).collect();
            let clean = truncated.trim();
            if clean.is_empty() {
                continue;
            }
            let lower = clean.to_lowercase();
            if seen.iter().any(|s| s == &lower) {
                continue;
            }
            seen.push(lower);
            out.push(clean.to_string());
            if out.len() >= MAX_CONNECTION_TAGS {
                return out;
            }
        }
    }
    out
}

/// Parses a comma-separated list of tags using [`normalize_tags`].
pub fn parse_tags_csv(input: &str) -> Vec<String> {
    normalize_tags(input.split(','))
}

impl ConnectionConfig {
    /// Creates a new connection configuration defaulting to `AccessMode::ApprovalRequired`.
    pub fn new(name: impl Into<String>, engine: EngineKind, env_tag: EnvTag) -> Self {
        Self {
            id: Uuid::new_v4().to_string(),
            name: name.into(),
            engine,
            env_tag,
            host: None,
            port: None,
            username: None,
            default_database: None,
            file_path: None,
            secret_ref: None,
            tls: TlsConfig::default(),
            ssh: None,
            tunnel_command: None,
            project_repo_path: None,
            access_mode: AccessMode::ApprovalRequired,
            group: None,
            tags: Vec::new(),
            favorite: false,
            agent_query_timeout_secs: DEFAULT_AGENT_QUERY_TIMEOUT_SECS,
            credential_source: None,
            credential_profile_id: None,
            ssh_profile_id: None,
            aws_iam: None,
            socks5_proxy: None,
        }
    }

    /// Returns true when a production connection is configured to auto-approve writes.
    pub fn requires_prod_auto_approve_warning(&self) -> bool {
        self.env_tag == EnvTag::Prod && self.access_mode == AccessMode::AutoApprove
    }
}

/// Stable composite key scoping per-connection, per-database workspace state.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct WorktreeKey {
    pub connection_id: String,
    pub database: String,
}

impl WorktreeKey {
    /// Creates a new worktree key for a connection and database pair.
    pub fn new(connection_id: impl Into<String>, database: impl Into<String>) -> Self {
        Self {
            connection_id: connection_id.into(),
            database: database.into(),
        }
    }

    /// Formats the key as `<connection_id>:<database>`.
    pub fn as_slug(&self) -> String {
        format!("{}:{}", self.connection_id, self.database)
    }
}

/// Ephemeral secrets resolved at connect time and redacted in debug output.
#[derive(Default, Clone, PartialEq, Eq)]
pub struct ResolvedSecrets {
    pub password: Option<String>,
    pub ssh_password: Option<String>,
    pub ssh_passphrase: Option<String>,
    pub jump_ssh_password: Option<String>,
    pub jump_ssh_passphrase: Option<String>,
    pub tls_client_key_pem: Option<String>,
    pub sqlcipher_key: Option<String>,
}

impl fmt::Debug for ResolvedSecrets {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fn redacted(opt: &Option<String>) -> &'static str {
            if opt.is_some() {
                "<redacted>"
            } else {
                "<none>"
            }
        }
        f.debug_struct("ResolvedSecrets")
            .field("password", &redacted(&self.password))
            .field("ssh_password", &redacted(&self.ssh_password))
            .field("ssh_passphrase", &redacted(&self.ssh_passphrase))
            .field("jump_ssh_password", &redacted(&self.jump_ssh_password))
            .field("jump_ssh_passphrase", &redacted(&self.jump_ssh_passphrase))
            .field("tls_client_key_pem", &redacted(&self.tls_client_key_pem))
            .field("sqlcipher_key", &redacted(&self.sqlcipher_key))
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_without_timeout_field_loads_default() {
        let cfg = ConnectionConfig::new("x", EngineKind::Sqlite, EnvTag::Local);
        assert_eq!(cfg.agent_query_timeout_secs, 30);
        let mut v = serde_json::to_value(&cfg).unwrap();
        v.as_object_mut()
            .unwrap()
            .remove("agent_query_timeout_secs");
        let back: ConnectionConfig = serde_json::from_value(v).unwrap();
        assert_eq!(back.agent_query_timeout_secs, 30);
    }

    #[test]
    fn resolved_secrets_debug_output_redacts_secret_values() {
        let secrets = ResolvedSecrets {
            password: Some("super-secret-pw".into()),
            ssh_password: None,
            ssh_passphrase: Some("passphrase-123".into()),
            jump_ssh_password: Some("jump-secret-pw".into()),
            jump_ssh_passphrase: Some("jump-passphrase-456".into()),
            tls_client_key_pem: None,
            sqlcipher_key: Some("cipher-key".into()),
        };
        let debug = format!("{secrets:?}");
        assert!(!debug.contains("super-secret-pw"));
        assert!(!debug.contains("passphrase-123"));
        assert!(!debug.contains("jump-secret-pw"));
        assert!(!debug.contains("jump-passphrase-456"));
        assert!(!debug.contains("cipher-key"));
        assert!(debug.contains("<redacted>"));
        assert!(debug.contains("<none>"));
    }

    #[test]
    fn legacy_ssh_and_tunnel_command_json_deserialize_with_defaults() {
        let legacy_ssh = r#"{
            "host": "bastion",
            "port": 22,
            "username": "ops",
            "private_key_path": "/home/ops/.ssh/id_ed25519",
            "secret_ref": null
        }"#;
        let ssh: SshConfig = serde_json::from_str(legacy_ssh).unwrap();
        assert!(!ssh.use_agent);
        assert_eq!(ssh.jump_host, None);
        assert_eq!(ssh.auth_method(), SshAuthMethod::PrivateKey);
        let reserialized = serde_json::to_string(&ssh).unwrap();
        assert!(!reserialized.contains("use_agent"));
        assert!(!reserialized.contains("jump_host"));

        let agent_ssh = SshConfig {
            host: "bastion".into(),
            port: 22,
            username: "ops".into(),
            use_agent: true,
            ..Default::default()
        };
        assert_eq!(agent_ssh.auth_method(), SshAuthMethod::Agent);

        let cmd_json = r#"{"command": "kubectl port-forward svc/pg {local_port}:5432"}"#;
        let cmd: TunnelCommandConfig = serde_json::from_str(cmd_json).unwrap();
        assert_eq!(cmd.local_port, None);
        assert_eq!(cmd.ready_timeout_secs, DEFAULT_TUNNEL_READY_TIMEOUT_SECS);
    }

    #[test]
    fn engine_kind_short_badges_are_non_empty() {
        let engines = [
            EngineKind::Postgres,
            EngineKind::MySql,
            EngineKind::MariaDb,
            EngineKind::Sqlite,
            EngineKind::MsSql,
            EngineKind::ClickHouse,
            EngineKind::DuckDb,
            EngineKind::MongoDb,
            EngineKind::Redis,
        ];
        for engine in engines {
            assert!(!engine.short_badge().is_empty());
        }
    }

    #[test]
    fn connection_config_deserializes_legacy_json_without_org_fields() {
        let legacy = r#"{
            "id": "c1",
            "name": "Local PG",
            "engine": "Postgres",
            "env_tag": "Local",
            "host": "127.0.0.1",
            "port": 5432,
            "username": "postgres",
            "default_database": "app",
            "file_path": null,
            "secret_ref": null,
            "tls": {
                "enabled": false,
                "ca_cert_path": null,
                "client_cert_path": null,
                "client_key_secret_ref": null,
                "danger_accept_invalid_certs": false
            },
            "ssh": null,
            "project_repo_path": null,
            "access_mode": "ApprovalRequired"
        }"#;
        let cfg: ConnectionConfig = serde_json::from_str(legacy).unwrap();
        assert_eq!(cfg.group, None);
        assert!(cfg.tags.is_empty());
        assert!(!cfg.favorite);
        let serialized = serde_json::to_string(&cfg).unwrap();
        assert!(!serialized.contains("\"group\""));
        assert!(!serialized.contains("\"tags\""));
        assert!(!serialized.contains("\"favorite\""));
    }

    #[test]
    fn normalize_group_trims_and_drops_empty() {
        assert_eq!(normalize_group("  "), None);
        assert_eq!(normalize_group("  Payments  "), Some("Payments".into()));
    }

    #[test]
    fn normalize_tags_splits_commas_truncates_utf8_and_dedups_case_insensitively() {
        let long_utf8 = format!("{}   extra", "é".repeat(50));
        let tags = parse_tags_csv(&format!(
            " Billing , prod, billing, , PROD, {long_utf8}, {}",
            "é".repeat(48)
        ));
        assert_eq!(tags.len(), 3);
        assert_eq!(tags[0], "Billing");
        assert_eq!(tags[1], "prod");
        assert_eq!(tags[2], "é".repeat(48));

        let many = normalize_tags((0..25).map(|i| format!("t{i}")));
        assert_eq!(many.len(), MAX_CONNECTION_TAGS);
    }
}
