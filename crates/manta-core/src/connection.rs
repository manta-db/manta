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
}
