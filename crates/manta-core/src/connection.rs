//! Connection configuration, environment/access policies, and secret contracts.

use std::fmt;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::driver::DataModel;
use crate::engine_spec::{
    ATHENA_SPEC, BIGQUERY_SPEC, CLICKHOUSE_SPEC, DATABRICKS_SPEC, DORIS_SPEC, DRAGONFLY_SPEC,
    DRUID_SPEC, DUCKDB_SPEC, EngineSpec, KEYDB_SPEC, MARIADB_SPEC, MONGODB_SPEC, MSSQL_SPEC,
    MYSQL_SPEC, PINOT_SPEC, POSTGRES_SPEC, PRESTO_SPEC, QUESTDB_SPEC, REDIS_SPEC, REDSHIFT_SPEC,
    SNOWFLAKE_SPEC, SQLITE_SPEC, STARROCKS_SPEC, TRINO_SPEC, VALKEY_SPEC,
};
use crate::keyvalue::{KvTopology, parse_db_index, parse_node};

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
    Redshift,
    Doris,
    StarRocks,
    QuestDb,
    Trino,
    Presto,
    Druid,
    Pinot,
    Snowflake,
    BigQuery,
    Databricks,
    Athena,
    MongoDb,
    Redis,
    Valkey,
    KeyDb,
    Dragonfly,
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
        Self::Redshift,
        Self::Doris,
        Self::StarRocks,
        Self::QuestDb,
        Self::Trino,
        Self::Presto,
        Self::Druid,
        Self::Pinot,
        Self::Snowflake,
        Self::BigQuery,
        Self::Databricks,
        Self::Athena,
        Self::MongoDb,
        Self::Redis,
        Self::Valkey,
        Self::KeyDb,
        Self::Dragonfly,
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
            Self::Redshift => &REDSHIFT_SPEC,
            Self::Doris => &DORIS_SPEC,
            Self::StarRocks => &STARROCKS_SPEC,
            Self::QuestDb => &QUESTDB_SPEC,
            Self::Trino => &TRINO_SPEC,
            Self::Presto => &PRESTO_SPEC,
            Self::Druid => &DRUID_SPEC,
            Self::Pinot => &PINOT_SPEC,
            Self::Snowflake => &SNOWFLAKE_SPEC,
            Self::BigQuery => &BIGQUERY_SPEC,
            Self::Databricks => &DATABRICKS_SPEC,
            Self::Athena => &ATHENA_SPEC,
            Self::MongoDb => &MONGODB_SPEC,
            Self::Redis => &REDIS_SPEC,
            Self::Valkey => &VALKEY_SPEC,
            Self::KeyDb => &KEYDB_SPEC,
            Self::Dragonfly => &DRAGONFLY_SPEC,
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

/// Authentication mode for Amazon Redshift connections.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RedshiftAuthMode {
    #[default]
    Password,
    AwsIam,
}

/// Authentication mode for HTTP/REST analytics engines (Trino, Presto, Druid, Pinot).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HttpAuthMode {
    #[default]
    None,
    Basic,
    BearerToken,
}

/// Authentication mode for Snowflake connections.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SnowflakeAuthMode {
    #[default]
    KeyPair,
    Pat,
    BrowserSso,
    OAuthPkce,
    Password,
}

/// Authentication mode for Google BigQuery connections.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BigQueryAuthMode {
    #[default]
    ServiceAccountJson,
    GoogleAdc,
    OAuthPkce,
}

/// Authentication mode for Databricks SQL connections.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DatabricksAuthMode {
    #[default]
    Pat,
    OAuthM2m,
    OAuthU2mPkce,
}

/// AWS credential resolution mode (Athena and AWS IAM flows).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AwsAuthMode {
    #[default]
    Profile,
    Env,
    StaticKeys,
    CliSso,
}

/// Typed, non-secret per-engine configuration options stored alongside [`ConnectionConfig`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum EngineOptions {
    ClickHouse {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        native_port: Option<u16>,
    },
    Redshift {
        #[serde(default)]
        auth_mode: RedshiftAuthMode,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        aws_region: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        aws_profile: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cluster_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        workgroup: Option<String>,
    },
    TrinoPresto {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        catalog: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        schema: Option<String>,
        #[serde(default)]
        auth_mode: HttpAuthMode,
    },
    Druid {
        #[serde(default)]
        auth_mode: HttpAuthMode,
    },
    Pinot {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        controller_url: Option<String>,
        #[serde(default)]
        auth_mode: HttpAuthMode,
    },
    Snowflake {
        account: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        warehouse: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        role: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        schema: Option<String>,
        #[serde(default)]
        auth_mode: SnowflakeAuthMode,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        oauth_client_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        oauth_redirect_port: Option<u16>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        oauth_scope: Option<String>,
    },
    BigQuery {
        project_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        location: Option<String>,
        #[serde(default)]
        auth_mode: BigQueryAuthMode,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        service_account_path: Option<PathBuf>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        oauth_client_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max_bytes_billed: Option<u64>,
    },
    Databricks {
        workspace_host: String,
        http_path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        catalog: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        schema: Option<String>,
        #[serde(default)]
        auth_mode: DatabricksAuthMode,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        oauth_client_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        oauth_redirect_port: Option<u16>,
    },
    Athena {
        region: String,
        workgroup: String,
        s3_output_location: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        catalog: Option<String>,
        #[serde(default)]
        auth_mode: AwsAuthMode,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        aws_profile: Option<String>,
    },
    MongoDb {
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        use_srv: bool,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        additional_hosts: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        auth_source: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        replica_set: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        read_preference: Option<String>,
    },
    Redis {
        #[serde(default)]
        topology: KvTopology,
        /// `host:port` of the other nodes or Sentinels. The port may be left out.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        extra_nodes: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sentinel_master: Option<String>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        sentinel_uses_auth: bool,
        /// See [`ConnectionConfig::key_separator`].
        #[serde(default, skip_serializing_if = "Option::is_none")]
        key_separator: Option<String>,
    },
}

impl EngineOptions {
    /// `None` for options that are all the default, which is what a missing setting means. Options
    /// of an engine that needs some, such as a project, always stay.
    pub fn unless_default(self) -> Option<Self> {
        let default = serde_json::to_value(&self)
            .and_then(|json| serde_json::from_value(serde_json::json!({ "kind": json["kind"] })));
        (default.ok().as_ref() != Some(&self)).then_some(self)
    }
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
    /// Optional engine-specific non-secret configuration options.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub engine_options: Option<EngineOptions>,
}

/// What splits the names of keys into folders when a connection does not say it.
pub const DEFAULT_KEY_SEPARATOR: &str = ":";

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
            engine_options: None,
        }
    }

    pub fn kv_topology(&self) -> KvTopology {
        if let Some(EngineOptions::Redis { topology, .. }) = &self.engine_options {
            *topology
        } else {
            KvTopology::Standalone
        }
    }

    /// What splits the names of keys into folders.
    pub fn key_separator(&self) -> &str {
        if let Some(EngineOptions::Redis { key_separator: Some(text), .. }) = &self.engine_options
            && !text.trim().is_empty()
        {
            text
        } else {
            DEFAULT_KEY_SEPARATOR
        }
    }

    /// Why Cluster or Sentinel cannot work with these settings. Each problem comes with the id of
    /// its form field: `database`, or one of `EngineSpec::server_extra_fields`.
    pub fn topology_problems(&self) -> Vec<(&'static str, String)> {
        let Some(EngineOptions::Redis { topology, extra_nodes, sentinel_master, .. }) =
            &self.engine_options
        else {
            return Vec::new();
        };
        let mut problems = Vec::new();
        let label = format!("{} {}", self.engine.spec().label, topology.label());
        match topology {
            KvTopology::Standalone => return problems,
            KvTopology::Cluster => {
                if parse_db_index(self.default_database.as_deref().unwrap_or_default()) != Ok(0) {
                    problems.push(("database", format!("Manta supports only database 0 of a {label}")));
                }
            }
            KvTopology::Sentinel => {
                if sentinel_master.as_deref().is_none_or(|name| name.trim().is_empty()) {
                    problems.push(("sentinel_master", format!("{label} needs a master name")));
                }
            }
        }
        let tunnel = if self.ssh.is_some() || self.ssh_profile_id.is_some() {
            Some("an SSH tunnel")
        } else if self.tunnel_command.is_some() {
            Some("a tunnel command")
        } else if self.socks5_proxy.is_some() {
            Some("a SOCKS5 proxy")
        } else {
            None
        };
        if let Some(tunnel) = tunnel {
            problems.push(("topology", format!("{label} cannot be used with {tunnel}")));
        }
        // A variable has its value only when connecting. A password never belongs here.
        let known = extra_nodes.iter().filter(|node| node.contains('@') || !node.contains('$'));
        if let Some(problem) =
            known.filter_map(|node| parse_node(node, topology.default_port()).err()).next()
        {
            problems.push(("extra_nodes", problem));
        }
        problems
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
    pub access_token: Option<String>,
    pub private_key_pem: Option<String>,
    pub private_key_passphrase: Option<String>,
    pub service_account_json: Option<String>,
    pub client_secret: Option<String>,
    pub aws_access_key_id: Option<String>,
    pub aws_secret_access_key: Option<String>,
    pub aws_session_token: Option<String>,
    pub oauth_refresh_token: Option<String>,
    pub oauth_access_token: Option<String>,
    pub oauth_expires_at: Option<i64>,
}

impl fmt::Debug for ResolvedSecrets {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fn redacted<T>(opt: &Option<T>) -> &'static str {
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
            .field("access_token", &redacted(&self.access_token))
            .field("private_key_pem", &redacted(&self.private_key_pem))
            .field(
                "private_key_passphrase",
                &redacted(&self.private_key_passphrase),
            )
            .field("service_account_json", &redacted(&self.service_account_json))
            .field("client_secret", &redacted(&self.client_secret))
            .field("aws_access_key_id", &redacted(&self.aws_access_key_id))
            .field(
                "aws_secret_access_key",
                &redacted(&self.aws_secret_access_key),
            )
            .field("aws_session_token", &redacted(&self.aws_session_token))
            .field("oauth_refresh_token", &redacted(&self.oauth_refresh_token))
            .field("oauth_access_token", &redacted(&self.oauth_access_token))
            .field("oauth_expires_at", &redacted(&self.oauth_expires_at))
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
            ..Default::default()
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
        for &engine in EngineKind::ALL {
            assert!(!engine.short_badge().is_empty(), "{engine:?}");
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

    #[test]
    fn connection_config_engine_options_round_trips_and_defaults_none_on_legacy_json() {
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
        let legacy_cfg: ConnectionConfig = serde_json::from_str(legacy).unwrap();
        assert_eq!(legacy_cfg.engine_options, None);
        let legacy_json = serde_json::to_string(&legacy_cfg).unwrap();
        assert!(!legacy_json.contains("engine_options"));

        let mut cfg = ConnectionConfig::new("Snowflake Prod", EngineKind::Postgres, EnvTag::Prod);
        cfg.engine_options = Some(EngineOptions::Snowflake {
            account: "xy123".into(),
            warehouse: Some("COMPUTE_WH".into()),
            role: Some("ANALYST".into()),
            schema: Some("PUBLIC".into()),
            auth_mode: SnowflakeAuthMode::KeyPair,
            oauth_client_id: Some("client-1".into()),
            oauth_redirect_port: Some(8020),
            oauth_scope: Some("session:role:ANALYST".into()),
        });
        let val = serde_json::to_value(&cfg).unwrap();
        assert_eq!(val["engine_options"]["kind"], "snowflake");
        let round_trip: ConnectionConfig = serde_json::from_value(val).unwrap();
        assert_eq!(round_trip.engine_options, cfg.engine_options);
    }

    #[test]
    fn engine_options_mongodb_round_trip() {
        let minimal: EngineOptions = serde_json::from_str(r#"{"kind":"mongo_db"}"#).unwrap();
        assert_eq!(
            minimal,
            EngineOptions::MongoDb {
                use_srv: false,
                additional_hosts: Vec::new(),
                auth_source: None,
                replica_set: None,
                read_preference: None,
            }
        );
        let minimal_json = serde_json::to_string(&minimal).unwrap();
        assert_eq!(minimal_json, r#"{"kind":"mongo_db"}"#);

        let full = EngineOptions::MongoDb {
            use_srv: true,
            additional_hosts: vec!["h2.internal:27018".into()],
            auth_source: Some("admin".into()),
            replica_set: Some("rs0".into()),
            read_preference: Some("secondaryPreferred".into()),
        };
        let val = serde_json::to_value(&full).unwrap();
        assert_eq!(val["kind"], "mongo_db");
        let back: EngineOptions = serde_json::from_value(val).unwrap();
        assert_eq!(back, full);
    }

    fn redis(options: &str) -> ConnectionConfig {
        let mut cfg = ConnectionConfig::new("cache", EngineKind::Redis, EnvTag::Local);
        cfg.host = Some("h1".into());
        cfg.port = Some(6379);
        cfg.engine_options = Some(serde_json::from_str(options).unwrap());
        cfg
    }

    #[test]
    fn old_redis_connection_loads_as_standalone() {
        let old = r#"{"id":"r1","name":"cache","engine":"Redis","env_tag":"Local","host":"h1",
            "port":6379,"username":null,"default_database":null,"file_path":null,
            "secret_ref":null,"tls":{"enabled":false,"danger_accept_invalid_certs":false},
            "ssh":null,"project_repo_path":null,"access_mode":"ApprovalRequired"}"#;
        let cfg: ConnectionConfig = serde_json::from_str(old).unwrap();
        assert_eq!(cfg.engine_options, None);
        assert_eq!(cfg.kv_topology(), KvTopology::Standalone);
        assert_eq!(cfg.key_separator(), ":");
        assert_eq!(cfg.topology_problems(), []);
        assert!(!serde_json::to_string(&cfg).unwrap().contains("engine_options"));
    }

    #[test]
    fn redis_options_with_defaults_load_and_are_not_stored_again() {
        for json in [
            r#"{"kind":"redis"}"#,
            r#"{"kind":"redis","topology":"standalone","extra_nodes":[],"sentinel_master":null,
                "sentinel_uses_auth":false,"key_separator":null}"#,
        ] {
            let options: EngineOptions = serde_json::from_str(json).unwrap();
            assert_eq!(options.unless_default(), None, "{json}");
        }
        let full = EngineOptions::Redis {
            topology: KvTopology::Sentinel,
            extra_nodes: vec!["h2:26379".into()],
            sentinel_master: Some("mymaster".into()),
            sentinel_uses_auth: true,
            key_separator: Some("::".into()),
        };
        let json = serde_json::to_string(&full).unwrap();
        assert_eq!(serde_json::from_str::<EngineOptions>(&json).unwrap(), full);
        assert_eq!(full.clone().unless_default(), Some(full));
        for json in [
            r#"{"kind":"click_house"}"#,
            r#"{"kind":"redshift","auth_mode":"password"}"#,
            r#"{"kind":"trino_presto","auth_mode":"none"}"#,
            r#"{"kind":"druid","auth_mode":"none"}"#,
            r#"{"kind":"pinot","auth_mode":"none"}"#,
            r#"{"kind":"mongo_db"}"#,
        ] {
            let options: EngineOptions = serde_json::from_str(json).unwrap();
            assert_eq!(options.unless_default(), None, "{json}");
        }
        for json in [
            r#"{"kind":"druid","auth_mode":"basic"}"#,
            r#"{"kind":"big_query","project_id":""}"#,
        ] {
            let options: EngineOptions = serde_json::from_str(json).unwrap();
            assert_eq!(options.clone().unless_default(), Some(options), "{json}");
        }
    }

    #[test]
    fn a_blank_key_separator_is_the_default_and_others_are_exact() {
        for (stored, used) in [("", ":"), ("  ", ":"), ("/", "/"), (" / ", " / "), ("::", "::")] {
            let options = serde_json::json!({ "kind": "redis", "key_separator": stored });
            assert_eq!(redis(&options.to_string()).key_separator(), used);
        }
    }

    #[test]
    fn topologies_have_an_id_that_reads_back() {
        for topology in [KvTopology::Standalone, KvTopology::Cluster, KvTopology::Sentinel] {
            assert_eq!(KvTopology::from_id(topology.id()), Some(topology));
            assert_eq!(serde_json::to_value(topology).unwrap(), topology.id());
            assert_eq!(topology.unsupported(EngineKind::Redis.spec().kv_topologies), None);
            for engine in [EngineKind::Dragonfly, EngineKind::Postgres] {
                let refused = topology.unsupported(engine.spec().kv_topologies);
                assert_eq!(refused.is_some(), topology != KvTopology::Standalone, "{engine:?}");
            }
        }
        let keydb = EngineKind::KeyDb.spec().kv_topologies;
        assert_eq!(keydb, [KvTopology::Standalone, KvTopology::Sentinel]);
        assert_eq!(KvTopology::from_id("foo"), None);
    }

    #[test]
    fn cluster_and_sentinel_problems_name_their_field() {
        let cluster = r#"{"kind":"redis","topology":"cluster","extra_nodes":["h2","[::1]:7000"]}"#;
        let sentinel = r#"{"kind":"redis","topology":"sentinel","sentinel_master":"m"}"#;
        let found = |options: &str, change: &dyn Fn(&mut ConnectionConfig)| {
            let mut cfg = redis(options);
            change(&mut cfg);
            cfg.topology_problems()
        };
        for database in ["", "0", "db0", "DB0"] {
            let problems = found(cluster, &|c| c.default_database = Some(database.into()));
            assert_eq!(problems, [], "{database}");
        }
        for database in ["1", "db1", " db15 ", "orders"] {
            let set = |c: &mut ConnectionConfig| c.default_database = Some(database.into());
            let problems = found(cluster, &set);
            assert_eq!((problems.len(), problems[0].0), (1, "database"), "{database}");
            assert_eq!(found(sentinel, &set), []);
        }
        for json in [
            r#"{"kind":"redis","topology":"sentinel"}"#,
            r#"{"kind":"redis","topology":"sentinel","sentinel_master":" "}"#,
        ] {
            let problems = found(json, &|_| {});
            assert_eq!((problems.len(), problems[0].0), (1, "sentinel_master"));
        }

        type Change = fn(&mut ConnectionConfig);
        let tunnels: [(&str, Change); 4] = [
            ("SSH tunnel", |c| c.ssh = Some(SshConfig::default())),
            ("SSH tunnel", |c| c.ssh_profile_id = Some("p".into())),
            ("SOCKS5 proxy", |c| {
                c.socks5_proxy =
                    Some(Socks5ProxyConfig { host: "p".into(), port: 1080, username: None })
            }),
            ("tunnel command", |c| {
                c.tunnel_command = Some(TunnelCommandConfig {
                    command: "x".into(),
                    local_port: None,
                    ready_timeout_secs: 1,
                })
            }),
        ];
        for (name, set) in tunnels {
            for (options, label) in [(cluster, "Redis Cluster"), (sentinel, "Redis Sentinel")] {
                let problems = found(options, &set);
                assert_eq!((problems.len(), problems[0].0), (1, "topology"));
                assert!(problems[0].1.contains(name) && problems[0].1.contains(label));
            }
            assert_eq!(found(r#"{"kind":"redis","key_separator":"/"}"#, &set), []);
        }
    }

    #[test]
    fn a_bad_node_is_named_and_a_password_in_it_is_not() {
        let problems = |node: &str| {
            let options =
                serde_json::json!({"kind":"redis","topology":"cluster","extra_nodes":["h2", node]});
            redis(&options.to_string()).topology_problems()
        };
        // A variable is only known when connecting.
        for node in ["h3", "h3:1", "10.0.0.1:65535", "[::1]", "[fe80::1%eth0]:1", "${N:-h:x}"] {
            assert_eq!(problems(node), [], "{node}");
        }
        for node in ["h3:", "h3:0", "h3:65536", "h3:x", ":1", "::1", "[::1", "[h3]:1", "[::1]1",
            "h 3", "h3/1", "redis://h3"]
        {
            let found = problems(node);
            assert_eq!((found.len(), found[0].0), (1, "extra_nodes"), "{node}");
            assert!(found[0].1.contains(&format!("“{node}”")), "{}", found[0].1);
        }
        for node in ["user:secret@h3:1", "user:$secret@h3", "$USER:secret@h3"] {
            let found = problems(node);
            assert_eq!((found.len(), found[0].0), (1, "extra_nodes"), "{node}");
            assert!(!found[0].1.contains("secret"), "{found:?}");
        }
        assert_eq!(parse_node("h3", 26379), Ok(("h3".into(), 26379)));
        assert_eq!(parse_node("[::1]:7", 26379), Ok(("::1".into(), 7)));
    }

    #[test]
    fn resolved_secrets_debug_redacts_all_cloud_and_oauth_fields() {
        let secrets = ResolvedSecrets {
            password: Some("sentinel-password".into()),
            ssh_password: Some("sentinel-ssh-pw".into()),
            ssh_passphrase: Some("sentinel-ssh-pp".into()),
            jump_ssh_password: Some("sentinel-jump-pw".into()),
            jump_ssh_passphrase: Some("sentinel-jump-pp".into()),
            tls_client_key_pem: Some("sentinel-tls-key".into()),
            sqlcipher_key: Some("sentinel-sqlcipher".into()),
            access_token: Some("sentinel-access-token".into()),
            private_key_pem: Some("sentinel-private-key-pem".into()),
            private_key_passphrase: Some("sentinel-private-key-passphrase".into()),
            service_account_json: Some("sentinel-service-account-json".into()),
            client_secret: Some("sentinel-client-secret".into()),
            aws_access_key_id: Some("sentinel-aws-access-key-id".into()),
            aws_secret_access_key: Some("sentinel-aws-secret-access-key".into()),
            aws_session_token: Some("sentinel-aws-session-token".into()),
            oauth_refresh_token: Some("sentinel-oauth-refresh-token".into()),
            oauth_access_token: Some("sentinel-oauth-access-token".into()),
            oauth_expires_at: Some(1_799_887_766),
        };
        let debug = format!("{secrets:?}");
        for sentinel in [
            "sentinel-password",
            "sentinel-ssh-pw",
            "sentinel-ssh-pp",
            "sentinel-jump-pw",
            "sentinel-jump-pp",
            "sentinel-tls-key",
            "sentinel-sqlcipher",
            "sentinel-access-token",
            "sentinel-private-key-pem",
            "sentinel-private-key-passphrase",
            "sentinel-service-account-json",
            "sentinel-client-secret",
            "sentinel-aws-access-key-id",
            "sentinel-aws-secret-access-key",
            "sentinel-aws-session-token",
            "sentinel-oauth-refresh-token",
            "sentinel-oauth-access-token",
            "1799887766",
        ] {
            assert!(
                !debug.contains(sentinel),
                "debug output leaked sentinel {sentinel}: {debug}"
            );
        }
        assert!(debug.contains("<redacted>"));
    }
}
