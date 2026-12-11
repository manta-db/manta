//! GPUI-free model of the connection form: field values, validation, and conversion into a
//! [`ConnectionConfig`] plus the [`ResolvedSecrets`] that go to the secret store.
//!
//! Secrets (password, SSH password/passphrase, SQLCipher key, mTLS client key) only ever land in
//! `ResolvedSecrets`; the config never carries them.

use std::path::PathBuf;

use manta_core::connection::{
    AccessMode, AwsIamAuthConfig, ConnectionConfig, DEFAULT_AGENT_QUERY_TIMEOUT_SECS,
    DEFAULT_TUNNEL_READY_TIMEOUT_SECS, EngineKind, EnvTag, ResolvedSecrets, Socks5ProxyConfig,
    SshAuthMethod, SshConfig, SshJumpConfig, TlsConfig, TunnelCommandConfig, normalize_group,
    parse_tags_csv,
};
use manta_drivers::store::{SecretEdit, SecretEdits};

/// Group of engines in the picker.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Category {
    Relational,
    Analytics,
    DocumentKeyValue,
}

impl Category {
    pub fn label(self) -> &'static str {
        match self {
            Self::Relational => "Relational",
            Self::Analytics => "Analytics",
            Self::DocumentKeyValue => "Document & key-value",
        }
    }
}

/// Which form an engine uses: a local file, or a server reached over the network.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FormKind {
    File,
    Server,
}

/// What the engine picker knows about an engine. Its name is [`engine_label`].
pub struct EngineProfile {
    pub engine: EngineKind,
    pub category: Category,
    /// Extra words the picker search matches (besides the label).
    pub aliases: &'static [&'static str],
}

/// Engines the app can connect to (those with a built-in driver), in picker order.
pub const PROFILES: [EngineProfile; 9] = [
    EngineProfile {
        engine: EngineKind::Sqlite,
        category: Category::Relational,
        aliases: &["sqlite", "sqlite3"],
    },
    EngineProfile {
        engine: EngineKind::Postgres,
        category: Category::Relational,
        aliases: &["pg", "postgres", "psql"],
    },
    EngineProfile {
        engine: EngineKind::MySql,
        category: Category::Relational,
        aliases: &["mysql"],
    },
    EngineProfile {
        engine: EngineKind::MariaDb,
        category: Category::Relational,
        aliases: &["maria", "mariadb"],
    },
    EngineProfile {
        engine: EngineKind::MsSql,
        category: Category::Relational,
        aliases: &["mssql", "sqlserver", "tsql"],
    },
    EngineProfile {
        engine: EngineKind::DuckDb,
        category: Category::Analytics,
        aliases: &["duckdb", "duck"],
    },
    EngineProfile {
        engine: EngineKind::ClickHouse,
        category: Category::Analytics,
        aliases: &["clickhouse", "ch"],
    },
    EngineProfile {
        engine: EngineKind::MongoDb,
        category: Category::DocumentKeyValue,
        aliases: &["mongo", "mongodb", "document"],
    },
    EngineProfile {
        engine: EngineKind::Redis,
        category: Category::DocumentKeyValue,
        aliases: &["redis", "valkey", "kv"],
    },
];

const DEFAULT_SSH_PORT: &str = "22";

/// The form an engine uses.
pub fn form_kind(engine: EngineKind) -> FormKind {
    match engine {
        EngineKind::Sqlite | EngineKind::DuckDb => FormKind::File,
        EngineKind::Postgres
        | EngineKind::MySql
        | EngineKind::MariaDb
        | EngineKind::MsSql
        | EngineKind::ClickHouse
        | EngineKind::MongoDb
        | EngineKind::Redis => FormKind::Server,
    }
}

/// True for engines whose database is a local file rather than a server.
pub fn is_file_engine(engine: EngineKind) -> bool {
    form_kind(engine) == FormKind::File
}

/// The picker profile of `engine`, when it has a driver.
pub fn profile(engine: EngineKind) -> Option<&'static EngineProfile> {
    PROFILES.iter().find(|p| p.engine == engine)
}

/// Profiles whose label or an alias contains `query` (ignoring case and surrounding
/// spaces), by category then picker order. A blank query lists them all.
pub fn filter_profiles(query: &str) -> Vec<&'static EngineProfile> {
    let q = query.trim().to_lowercase();
    let mut found: Vec<&'static EngineProfile> = PROFILES
        .iter()
        .filter(|p| {
            q.is_empty()
                || engine_label(p.engine).to_lowercase().contains(&q)
                || p.aliases.iter().any(|a| a.contains(&q))
        })
        .collect();
    // Stable: keeps picker order inside a category.
    found.sort_by_key(|p| p.category);
    found
}

/// The engine's usual server port, prefilled in the form.
pub fn default_port(engine: EngineKind) -> Option<u16> {
    match engine {
        EngineKind::Postgres => Some(5432),
        EngineKind::MySql | EngineKind::MariaDb => Some(3306),
        EngineKind::MsSql => Some(1433),
        EngineKind::ClickHouse => Some(8123),
        EngineKind::MongoDb => Some(27017),
        EngineKind::Redis => Some(6379),
        EngineKind::Sqlite | EngineKind::DuckDb => None,
    }
}

/// Human-readable engine name for the engine picker.
pub fn engine_label(engine: EngineKind) -> &'static str {
    match engine {
        EngineKind::Postgres => "PostgreSQL",
        EngineKind::MySql => "MySQL",
        EngineKind::MariaDb => "MariaDB",
        EngineKind::Sqlite => "SQLite",
        EngineKind::MsSql => "SQL Server",
        EngineKind::ClickHouse => "ClickHouse",
        EngineKind::DuckDb => "DuckDB",
        EngineKind::MongoDb => "MongoDB",
        EngineKind::Redis => "Redis",
    }
}

/// Tunnel transport selected on a server connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TunnelMode {
    #[default]
    Off,
    Ssh,
    Command,
}

/// SSH tunnel authentication method.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SshAuth {
    #[default]
    Password,
    PrivateKey,
    Agent,
}

impl From<SshAuthMethod> for SshAuth {
    fn from(m: SshAuthMethod) -> Self {
        match m {
            SshAuthMethod::Password => Self::Password,
            SshAuthMethod::PrivateKey => Self::PrivateKey,
            SshAuthMethod::Agent => Self::Agent,
        }
    }
}

/// A form field that can carry a validation error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Field {
    Name,
    Host,
    Port,
    FilePath,
    SshHost,
    SshPort,
    SshUsername,
    SshKeyPath,
    JumpHost,
    JumpPort,
    JumpUsername,
    JumpKeyPath,
    TunnelCommand,
    TunnelLocalPort,
    TunnelReadyTimeout,
    TlsClientCert,
    TlsClientKey,
    AgentQueryTimeout,
}

/// A validation problem on one field.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldError {
    pub field: Field,
    pub message: String,
}

impl FieldError {
    fn new(field: Field, message: impl Into<String>) -> Self {
        Self {
            field,
            message: message.into(),
        }
    }
}

/// One flag per secret of a connection (edit mode): which secrets are stored, or which the
/// user marked to be removed on save, depending on the field it is used for.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StoredSecrets {
    pub password: bool,
    pub sqlcipher_key: bool,
    pub ssh_password: bool,
    pub ssh_passphrase: bool,
    pub jump_ssh_password: bool,
    pub jump_ssh_passphrase: bool,
    pub tls_client_key: bool,
}

/// Raw values of the connection form. Text fields hold exactly what the user typed.
///
/// Deliberately not `Debug`: it holds secrets in plain text.
#[derive(Clone)]
pub struct ConnectionForm {
    pub name: String,
    pub engine: EngineKind,
    pub env_tag: EnvTag,
    pub access_mode: AccessMode,
    pub host: String,
    pub port: String,
    pub username: String,
    pub password: String,
    pub database: String,
    pub file_path: String,
    pub sqlcipher_key: String,
    pub tunnel_mode: TunnelMode,
    pub ssh_host: String,
    pub ssh_port: String,
    pub ssh_username: String,
    pub ssh_auth: SshAuth,
    pub ssh_password: String,
    pub ssh_key_path: String,
    pub ssh_passphrase: String,
    pub jump_enabled: bool,
    pub jump_host: String,
    pub jump_port: String,
    pub jump_username: String,
    pub jump_auth: SshAuth,
    pub jump_password: String,
    pub jump_key_path: String,
    pub jump_passphrase: String,
    pub tunnel_command: String,
    pub tunnel_local_port: String,
    pub tunnel_ready_timeout: String,
    pub tls_enabled: bool,
    pub tls_ca_cert_path: String,
    pub tls_client_cert_path: String,
    /// Path of the PEM client key; its contents are read into `ResolvedSecrets` on save.
    pub tls_client_key_path: String,
    pub tls_accept_invalid_certs: bool,
    pub project_repo_path: Option<PathBuf>,
    pub group: String,
    pub tags: String,
    pub favorite: bool,
    /// Seconds an agent read may run (`0` = no limit), as typed.
    pub agent_query_timeout: String,
    /// Optional reusable CredentialProfile id.
    pub credential_profile_id: Option<String>,
    /// Optional reusable SshTunnelProfile id (when `tunnel_mode == TunnelMode::Off`).
    pub ssh_profile_id: Option<String>,
    /// Optional AWS RDS IAM auth region (non-empty enables AWS IAM SigV4 auth).
    pub aws_iam_region: String,
    /// Optional AWS CLI profile name for AWS IAM auth.
    pub aws_iam_profile: String,
    /// Optional SOCKS5 proxy host (used when `tunnel_mode == TunnelMode::Off` and no SSH profile).
    pub socks5_host: String,
    /// Optional SOCKS5 proxy port (defaults to 1080 when host is set).
    pub socks5_port: String,
}

fn trimmed(s: &str) -> Option<String> {
    let s = s.trim();
    (!s.is_empty()).then(|| s.to_string())
}

/// Secrets are kept verbatim (leading/trailing spaces may be meaningful); empty means none.
fn secret(s: &str) -> Option<String> {
    (!s.is_empty()).then(|| s.to_string())
}

/// A trimmed path with a leading `~` / `~/` expanded to the home directory (as the
/// `~/.ssh/id_ed25519` placeholder suggests); other paths are kept as typed.
fn user_path(s: &str) -> Option<PathBuf> {
    let s = trimmed(s)?;
    let home = || dirs::home_dir().filter(|h| !h.as_os_str().is_empty());
    let expanded = match s.strip_prefix('~') {
        Some("") => home(),
        Some(rest) if rest.starts_with('/') => home().map(|h| h.join(&rest[1..])),
        _ => None,
    };
    Some(expanded.unwrap_or_else(|| PathBuf::from(s)))
}

fn path_text(p: Option<&std::path::Path>) -> String {
    p.map(|p| p.display().to_string()).unwrap_or_default()
}

fn agent_query_timeout(s: &str) -> Option<u32> {
    s.trim().parse::<u32>().ok()
}

fn tunnel_ready_timeout(s: &str) -> Option<u32> {
    s.trim().parse::<u32>().ok().filter(|v| *v >= 1)
}

fn port(s: &str) -> Option<u16> {
    s.trim().parse::<u16>().ok().filter(|p| *p != 0)
}

impl ConnectionForm {
    /// An empty form for `engine`, with its default port prefilled.
    pub fn new(engine: EngineKind) -> Self {
        Self {
            name: String::new(),
            engine,
            env_tag: EnvTag::Local,
            access_mode: AccessMode::ApprovalRequired,
            host: String::new(),
            port: default_port(engine)
                .map(|p| p.to_string())
                .unwrap_or_default(),
            username: String::new(),
            password: String::new(),
            database: String::new(),
            file_path: String::new(),
            sqlcipher_key: String::new(),
            tunnel_mode: TunnelMode::Off,
            ssh_host: String::new(),
            ssh_port: DEFAULT_SSH_PORT.into(),
            ssh_username: String::new(),
            ssh_auth: SshAuth::Password,
            ssh_password: String::new(),
            ssh_key_path: String::new(),
            ssh_passphrase: String::new(),
            jump_enabled: false,
            jump_host: String::new(),
            jump_port: DEFAULT_SSH_PORT.into(),
            jump_username: String::new(),
            jump_auth: SshAuth::Password,
            jump_password: String::new(),
            jump_key_path: String::new(),
            jump_passphrase: String::new(),
            tunnel_command: String::new(),
            tunnel_local_port: String::new(),
            tunnel_ready_timeout: DEFAULT_TUNNEL_READY_TIMEOUT_SECS.to_string(),
            tls_enabled: false,
            tls_ca_cert_path: String::new(),
            tls_client_cert_path: String::new(),
            tls_client_key_path: String::new(),
            tls_accept_invalid_certs: false,
            project_repo_path: None,
            group: String::new(),
            tags: String::new(),
            favorite: false,
            agent_query_timeout: DEFAULT_AGENT_QUERY_TIMEOUT_SECS.to_string(),
            credential_profile_id: None,
            ssh_profile_id: None,
            aws_iam_region: String::new(),
            aws_iam_profile: String::new(),
            socks5_host: String::new(),
            socks5_port: "1080".into(),
        }
    }

    /// Switches to `engine`. The port follows it when blank or still the old engine's
    /// default; a port the user typed is kept.
    pub fn switch_engine(&mut self, engine: EngineKind) {
        let old_default = default_port(self.engine).map(|p| p.to_string());
        let current = self.port.trim();
        if current.is_empty() || Some(current) == old_default.as_deref() {
            self.port = default_port(engine)
                .map(|p| p.to_string())
                .unwrap_or_default();
        }
        self.engine = engine;
    }

    /// Whether the engine is file based (path) rather than network based (host/port).
    pub fn is_file_engine(&self) -> bool {
        is_file_engine(self.engine)
    }

    /// True when the saved connection would need the prod auto-approve warning.
    pub fn shows_prod_warning(&self) -> bool {
        let mut probe = ConnectionConfig::new("", self.engine, self.env_tag);
        probe.access_mode = self.access_mode;
        probe.requires_prod_auto_approve_warning()
    }

    /// All validation problems, in field order. Empty when the form can be saved.
    pub fn validate(&self) -> Vec<FieldError> {
        self.validate_with(false)
    }

    /// `stored_tls_key`: a client key is already stored (edit mode) and stays, so an empty key
    /// path next to a client certificate is fine.
    fn validate_with(&self, stored_tls_key: bool) -> Vec<FieldError> {
        let mut errors = Vec::new();
        if trimmed(&self.name).is_none() {
            errors.push(FieldError::new(Field::Name, "Name is required"));
        }
        if agent_query_timeout(&self.agent_query_timeout).is_none() {
            errors.push(FieldError::new(
                Field::AgentQueryTimeout,
                "Agent query timeout must be a whole number of seconds (0 = no limit)",
            ));
        }
        if self.is_file_engine() {
            if trimmed(&self.file_path).is_none() {
                errors.push(FieldError::new(
                    Field::FilePath,
                    "Database file path is required",
                ));
            }
            // Remote SQLite reads the file over SSH (Tunnel tab).
            if self.engine == EngineKind::Sqlite {
                self.validate_tunnel(&mut errors);
            }
            return errors;
        }
        if trimmed(&self.host).is_none() {
            errors.push(FieldError::new(Field::Host, "Host is required"));
        }
        if port(&self.port).is_none() {
            errors.push(FieldError::new(Field::Port, "Port must be 1-65535"));
        }
        self.validate_tunnel(&mut errors);
        if self.tls_enabled {
            let cert = trimmed(&self.tls_client_cert_path).is_some();
            let key = trimmed(&self.tls_client_key_path).is_some();
            if key && !cert {
                errors.push(FieldError::new(
                    Field::TlsClientCert,
                    "Client certificate is required with a client key",
                ));
            }
            if cert && !key && !stored_tls_key {
                errors.push(FieldError::new(
                    Field::TlsClientKey,
                    "Client key is required with a client certificate",
                ));
            }
        }
        errors
    }

    /// The form for editing `cfg`: every field prefilled except secrets and the mTLS key path,
    /// which stay empty (the store keeps the key contents, not the path).
    pub fn from_config(cfg: &ConnectionConfig) -> Self {
        let mut f = Self::new(cfg.engine);
        f.name = cfg.name.clone();
        f.env_tag = cfg.env_tag;
        f.access_mode = cfg.access_mode;
        f.host = cfg.host.clone().unwrap_or_default();
        f.port = cfg.port.map(|p| p.to_string()).unwrap_or_default();
        f.username = cfg.username.clone().unwrap_or_default();
        f.database = cfg.default_database.clone().unwrap_or_default();
        f.file_path = path_text(cfg.file_path.as_deref());
        if let Some(ssh) = &cfg.ssh {
            f.tunnel_mode = TunnelMode::Ssh;
            f.ssh_host = ssh.host.clone();
            f.ssh_port = ssh.port.to_string();
            f.ssh_username = ssh.username.clone();
            f.ssh_auth = ssh.auth_method().into();
            f.ssh_key_path = path_text(ssh.private_key_path.as_deref());
            if let Some(jump) = &ssh.jump_host {
                f.jump_enabled = true;
                f.jump_host = jump.host.clone();
                f.jump_port = jump.port.to_string();
                f.jump_username = jump.username.clone();
                f.jump_auth = jump.auth_method().into();
                f.jump_key_path = path_text(jump.private_key_path.as_deref());
            }
        } else if let Some(cmd) = &cfg.tunnel_command {
            f.tunnel_mode = TunnelMode::Command;
            f.tunnel_command = cmd.command.clone();
            f.tunnel_local_port = cmd.local_port.map(|p| p.to_string()).unwrap_or_default();
            f.tunnel_ready_timeout = cmd.ready_timeout_secs.to_string();
        }
        f.tls_enabled = cfg.tls.enabled;
        f.tls_ca_cert_path = path_text(cfg.tls.ca_cert_path.as_deref());
        f.tls_client_cert_path = path_text(cfg.tls.client_cert_path.as_deref());
        f.tls_accept_invalid_certs = cfg.tls.danger_accept_invalid_certs;
        f.project_repo_path = cfg.project_repo_path.clone();
        f.group = cfg.group.clone().unwrap_or_default();
        f.tags = cfg.tags.join(", ");
        f.favorite = cfg.favorite;
        f.agent_query_timeout = cfg.agent_query_timeout_secs.to_string();
        f.credential_profile_id = cfg.credential_profile_id.clone();
        f.ssh_profile_id = cfg.ssh_profile_id.clone();
        if let Some(iam) = &cfg.aws_iam {
            f.aws_iam_region = iam.region.clone();
            f.aws_iam_profile = iam.profile.clone().unwrap_or_default();
        }
        if let Some(proxy) = &cfg.socks5_proxy {
            f.socks5_host = proxy.host.clone();
            f.socks5_port = proxy.port.to_string();
        }
        f
    }

    /// Edit-mode counterpart of [`Self::to_config_and_secrets`]: the config keeps `original`'s
    /// id, `secret_ref` and engine, and each secret becomes an edit. A typed value is `Set`,
    /// a flag in `cleared` is `Clear`, anything else is `Keep`. An empty mTLS key path counts
    /// as a present key only when the original had TLS on with a client cert and it is not being cleared.
    pub fn to_config_and_edits(
        &self,
        original: &ConnectionConfig,
        cleared: &StoredSecrets,
    ) -> Result<(ConnectionConfig, SecretEdits), Vec<FieldError>> {
        let mut form = self.clone();
        form.engine = original.engine;
        // Saved configs already satisfy cert <=> key, so a TLS-on config with a client cert
        // has a stored key (unless it is being cleared).
        let stored_tls_key = original.tls.enabled
            && original.tls.client_cert_path.is_some()
            && !cleared.tls_client_key;
        let errors = form.validate_with(stored_tls_key);
        if !errors.is_empty() {
            return Err(errors);
        }
        let (mut cfg, typed) = form.build()?;
        cfg.id = original.id.clone();
        cfg.secret_ref = original.secret_ref.clone();
        cfg.credential_source = original.credential_source.clone();
        let edit = |typed: Option<String>, clear: bool| match typed {
            Some(v) => SecretEdit::Set(v),
            None if clear => SecretEdit::Clear,
            None => SecretEdit::Keep,
        };
        let edits = SecretEdits {
            password: edit(typed.password, cleared.password),
            sqlcipher_key: edit(typed.sqlcipher_key, cleared.sqlcipher_key),
            ssh_password: edit(typed.ssh_password, cleared.ssh_password),
            ssh_passphrase: edit(typed.ssh_passphrase, cleared.ssh_passphrase),
            jump_ssh_password: edit(typed.jump_ssh_password, cleared.jump_ssh_password),
            jump_ssh_passphrase: edit(typed.jump_ssh_passphrase, cleared.jump_ssh_passphrase),
            tls_client_key_pem: edit(typed.tls_client_key_pem, cleared.tls_client_key),
        };
        Ok((cfg, edits))
    }

    /// Builds the config to persist and the secrets for the secret store.
    ///
    /// Only fields that apply to the engine are kept. Reads the mTLS client key file when one
    /// is set (so call this off the UI thread).
    pub fn to_config_and_secrets(
        &self,
    ) -> Result<(ConnectionConfig, ResolvedSecrets), Vec<FieldError>> {
        let errors = self.validate();
        if !errors.is_empty() {
            return Err(errors);
        }
        self.build()
    }

    /// Conversion without validation (callers validate first).
    fn build(&self) -> Result<(ConnectionConfig, ResolvedSecrets), Vec<FieldError>> {
        let name = trimmed(&self.name).unwrap_or_default();
        let mut cfg = ConnectionConfig::new(name, self.engine, self.env_tag);
        cfg.access_mode = self.access_mode;
        cfg.project_repo_path = self.project_repo_path.clone();
        cfg.group = normalize_group(&self.group);
        cfg.tags = parse_tags_csv(&self.tags);
        cfg.favorite = self.favorite;
        cfg.agent_query_timeout_secs = agent_query_timeout(&self.agent_query_timeout)
            .unwrap_or(DEFAULT_AGENT_QUERY_TIMEOUT_SECS);
        let mut secrets = ResolvedSecrets::default();

        if self.is_file_engine() {
            cfg.file_path = trimmed(&self.file_path).map(PathBuf::from);
            secrets.sqlcipher_key = secret(&self.sqlcipher_key);
            // Remote SQLite reads the file over SSH (Tunnel tab).
            if self.engine == EngineKind::Sqlite {
                self.build_tunnel(&mut cfg, &mut secrets);
            }
            return Ok((cfg, secrets));
        }

        cfg.host = trimmed(&self.host);
        cfg.port = port(&self.port);
        cfg.username = trimmed(&self.username);
        cfg.default_database = trimmed(&self.database);
        secrets.password = secret(&self.password);
        cfg.credential_profile_id = self.credential_profile_id.clone();
        if let Some(region) = trimmed(&self.aws_iam_region) {
            cfg.aws_iam = Some(AwsIamAuthConfig {
                region,
                profile: trimmed(&self.aws_iam_profile),
            });
        }

        self.build_tunnel(&mut cfg, &mut secrets);

        if self.tls_enabled {
            cfg.tls = TlsConfig {
                enabled: true,
                ca_cert_path: user_path(&self.tls_ca_cert_path),
                client_cert_path: user_path(&self.tls_client_cert_path),
                client_key_secret_ref: None,
                danger_accept_invalid_certs: self.tls_accept_invalid_certs,
            };
            if let Some(path) = user_path(&self.tls_client_key_path) {
                let pem = std::fs::read_to_string(&path).map_err(|e| {
                    vec![FieldError::new(
                        Field::TlsClientKey,
                        format!("Cannot read client key {}: {e}", path.display()),
                    )]
                })?;
                secrets.tls_client_key_pem = Some(pem);
            }
        }
        Ok((cfg, secrets))
    }

    fn validate_tunnel(&self, errors: &mut Vec<FieldError>) {
        match self.tunnel_mode {
            TunnelMode::Off => {}
            TunnelMode::Ssh => {
                if trimmed(&self.ssh_host).is_none() {
                    errors.push(FieldError::new(Field::SshHost, "SSH host is required"));
                }
                if port(&self.ssh_port).is_none() {
                    errors.push(FieldError::new(Field::SshPort, "SSH port must be 1-65535"));
                }
                if trimmed(&self.ssh_username).is_none() {
                    errors.push(FieldError::new(
                        Field::SshUsername,
                        "SSH username is required",
                    ));
                }
                if self.ssh_auth == SshAuth::PrivateKey && trimmed(&self.ssh_key_path).is_none() {
                    errors.push(FieldError::new(
                        Field::SshKeyPath,
                        "Private key path is required",
                    ));
                }
                if self.jump_enabled {
                    if trimmed(&self.jump_host).is_none() {
                        errors.push(FieldError::new(
                            Field::JumpHost,
                            "Jump host is required",
                        ));
                    }
                    if port(&self.jump_port).is_none() {
                        errors.push(FieldError::new(
                            Field::JumpPort,
                            "Jump port must be 1-65535",
                        ));
                    }
                    if trimmed(&self.jump_username).is_none() {
                        errors.push(FieldError::new(
                            Field::JumpUsername,
                            "Jump username is required",
                        ));
                    }
                    if self.jump_auth == SshAuth::PrivateKey
                        && trimmed(&self.jump_key_path).is_none()
                    {
                        errors.push(FieldError::new(
                            Field::JumpKeyPath,
                            "Jump private key path is required",
                        ));
                    }
                }
            }
            TunnelMode::Command => {
                let cmd = trimmed(&self.tunnel_command);
                if cmd.is_none() {
                    errors.push(FieldError::new(
                        Field::TunnelCommand,
                        "Tunnel command is required",
                    ));
                }
                let local_port_str = self.tunnel_local_port.trim();
                let has_fixed_port = if local_port_str.is_empty() {
                    false
                } else if port(local_port_str).is_none() {
                    errors.push(FieldError::new(
                        Field::TunnelLocalPort,
                        "Local port must be 1-65535",
                    ));
                    true
                } else {
                    true
                };
                if let Some(cmd) = cmd
                    && !has_fixed_port
                    && !cmd.contains("{local_port}")
                    && !cmd.contains("MANTA_LOCAL_PORT")
                {
                    errors.push(FieldError::new(
                        Field::TunnelCommand,
                        "Include {local_port} in the command or set a fixed local port",
                    ));
                }
                if tunnel_ready_timeout(&self.tunnel_ready_timeout).is_none() {
                    errors.push(FieldError::new(
                        Field::TunnelReadyTimeout,
                        "Ready timeout must be at least 1 second",
                    ));
                }
            }
        }
    }

    fn build_tunnel(&self, cfg: &mut ConnectionConfig, secrets: &mut ResolvedSecrets) {
        match self.tunnel_mode {
            TunnelMode::Off => {
                if self.ssh_profile_id.is_some() {
                    cfg.ssh_profile_id = self.ssh_profile_id.clone();
                } else if let Some(host) = trimmed(&self.socks5_host) {
                    cfg.socks5_proxy = Some(Socks5ProxyConfig {
                        host,
                        port: port(&self.socks5_port).unwrap_or(1080),
                        username: None,
                    });
                }
            }
            TunnelMode::Ssh => {
                let jump_host = if self.jump_enabled {
                    let jump_key_auth = self.jump_auth == SshAuth::PrivateKey;
                    match self.jump_auth {
                        SshAuth::PrivateKey => {
                            secrets.jump_ssh_passphrase = secret(&self.jump_passphrase);
                        }
                        SshAuth::Password => {
                            secrets.jump_ssh_password = secret(&self.jump_password);
                        }
                        SshAuth::Agent => {}
                    }
                    Some(SshJumpConfig {
                        host: trimmed(&self.jump_host).unwrap_or_default(),
                        port: port(&self.jump_port).unwrap_or(22),
                        username: trimmed(&self.jump_username).unwrap_or_default(),
                        private_key_path: jump_key_auth
                            .then(|| user_path(&self.jump_key_path))
                            .flatten(),
                        use_agent: self.jump_auth == SshAuth::Agent,
                    })
                } else {
                    None
                };

                let key_auth = self.ssh_auth == SshAuth::PrivateKey;
                cfg.ssh = Some(SshConfig {
                    host: trimmed(&self.ssh_host).unwrap_or_default(),
                    port: port(&self.ssh_port).unwrap_or(22),
                    username: trimmed(&self.ssh_username).unwrap_or_default(),
                    private_key_path: key_auth.then(|| user_path(&self.ssh_key_path)).flatten(),
                    secret_ref: None,
                    use_agent: self.ssh_auth == SshAuth::Agent,
                    jump_host,
                });
                match self.ssh_auth {
                    SshAuth::PrivateKey => secrets.ssh_passphrase = secret(&self.ssh_passphrase),
                    SshAuth::Password => secrets.ssh_password = secret(&self.ssh_password),
                    SshAuth::Agent => {}
                }
            }
            TunnelMode::Command => {
                cfg.tunnel_command = Some(TunnelCommandConfig {
                    command: trimmed(&self.tunnel_command).unwrap_or_default(),
                    local_port: port(&self.tunnel_local_port),
                    ready_timeout_secs: tunnel_ready_timeout(&self.tunnel_ready_timeout)
                        .unwrap_or(DEFAULT_TUNNEL_READY_TIMEOUT_SECS),
                });
            }
        }
    }
}
