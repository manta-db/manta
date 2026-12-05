//! Connection configuration, environment/access policies, and secret contracts.

use std::fmt;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::driver::DataModel;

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
    /// Returns the primary data model exposed by this engine.
    pub fn data_model(&self) -> DataModel {
        match self {
            Self::Postgres
            | Self::MySql
            | Self::MariaDb
            | Self::Sqlite
            | Self::MsSql
            | Self::ClickHouse
            | Self::DuckDb => DataModel::Tabular,
            Self::MongoDb => DataModel::Document,
            Self::Redis => DataModel::KeyValue,
        }
    }

    /// Returns a compact UI badge label identifying the engine.
    pub fn short_badge(&self) -> &'static str {
        match self {
            Self::Postgres => "PG",
            Self::MySql => "MY",
            Self::MariaDb => "MA",
            Self::Sqlite => "SQ",
            Self::MsSql => "MS",
            Self::ClickHouse => "CH",
            Self::DuckDb => "DK",
            Self::MongoDb => "MG",
            Self::Redis => "RD",
        }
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

/// SSH bastion/tunnel configuration for remote database connections.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SshConfig {
    pub host: String,
    pub port: u16,
    pub username: String,
    pub private_key_path: Option<PathBuf>,
    pub secret_ref: Option<String>,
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
            project_repo_path: None,
            access_mode: AccessMode::ApprovalRequired,
            group: None,
            tags: Vec::new(),
            favorite: false,
            agent_query_timeout_secs: DEFAULT_AGENT_QUERY_TIMEOUT_SECS,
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
            tls_client_key_pem: None,
            sqlcipher_key: Some("cipher-key".into()),
        };
        let debug = format!("{secrets:?}");
        assert!(!debug.contains("super-secret-pw"));
        assert!(!debug.contains("passphrase-123"));
        assert!(!debug.contains("cipher-key"));
        assert!(debug.contains("<redacted>"));
        assert!(debug.contains("<none>"));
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
