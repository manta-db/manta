//! GPUI-free model of the connection form: field values, validation, and conversion into a
//! [`ConnectionConfig`] plus the [`ResolvedSecrets`] that go to the secret store.
//!
//! Secrets (password, SSH password/passphrase, SQLCipher key, mTLS client key) only ever land in
//! `ResolvedSecrets`; the config never carries them.

use std::path::PathBuf;

use manta_core::connection::{
    AccessMode, ConnectionConfig, EngineKind, EnvTag, ResolvedSecrets, SshConfig, TlsConfig,
};

/// Engines the app can connect to (those with a built-in driver).
pub const ENGINES: [EngineKind; 4] = [
    EngineKind::Sqlite,
    EngineKind::Postgres,
    EngineKind::MySql,
    EngineKind::MariaDb,
];

const DEFAULT_SSH_PORT: &str = "22";

/// True for engines whose database is a local file rather than a server.
pub fn is_file_engine(engine: EngineKind) -> bool {
    matches!(engine, EngineKind::Sqlite | EngineKind::DuckDb)
}

/// The engine's usual server port, prefilled in the form.
pub fn default_port(engine: EngineKind) -> Option<u16> {
    match engine {
        EngineKind::Postgres => Some(5432),
        EngineKind::MySql | EngineKind::MariaDb => Some(3306),
        EngineKind::MsSql => Some(1433),
        EngineKind::ClickHouse => Some(9000),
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

/// SSH tunnel authentication method.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SshAuth {
    #[default]
    Password,
    PrivateKey,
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
    TlsClientCert,
    TlsClientKey,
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
    pub ssh_enabled: bool,
    pub ssh_host: String,
    pub ssh_port: String,
    pub ssh_username: String,
    pub ssh_auth: SshAuth,
    pub ssh_password: String,
    pub ssh_key_path: String,
    pub ssh_passphrase: String,
    pub tls_enabled: bool,
    pub tls_ca_cert_path: String,
    pub tls_client_cert_path: String,
    /// Path of the PEM client key; its contents are read into `ResolvedSecrets` on save.
    pub tls_client_key_path: String,
    pub tls_accept_invalid_certs: bool,
    pub project_repo_path: Option<PathBuf>,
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
            ssh_enabled: false,
            ssh_host: String::new(),
            ssh_port: DEFAULT_SSH_PORT.into(),
            ssh_username: String::new(),
            ssh_auth: SshAuth::Password,
            ssh_password: String::new(),
            ssh_key_path: String::new(),
            ssh_passphrase: String::new(),
            tls_enabled: false,
            tls_ca_cert_path: String::new(),
            tls_client_cert_path: String::new(),
            tls_client_key_path: String::new(),
            tls_accept_invalid_certs: false,
            project_repo_path: None,
        }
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
        let mut errors = Vec::new();
        if trimmed(&self.name).is_none() {
            errors.push(FieldError::new(Field::Name, "Name is required"));
        }
        if self.is_file_engine() {
            if trimmed(&self.file_path).is_none() {
                errors.push(FieldError::new(
                    Field::FilePath,
                    "Database file path is required",
                ));
            }
            return errors;
        }
        if trimmed(&self.host).is_none() {
            errors.push(FieldError::new(Field::Host, "Host is required"));
        }
        if port(&self.port).is_none() {
            errors.push(FieldError::new(Field::Port, "Port must be 1-65535"));
        }
        if self.ssh_enabled {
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
        }
        if self.tls_enabled {
            let cert = trimmed(&self.tls_client_cert_path).is_some();
            let key = trimmed(&self.tls_client_key_path).is_some();
            if key && !cert {
                errors.push(FieldError::new(
                    Field::TlsClientCert,
                    "Client certificate is required with a client key",
                ));
            }
            if cert && !key {
                errors.push(FieldError::new(
                    Field::TlsClientKey,
                    "Client key is required with a client certificate",
                ));
            }
        }
        errors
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
        let name = trimmed(&self.name).unwrap_or_default();
        let mut cfg = ConnectionConfig::new(name, self.engine, self.env_tag);
        cfg.access_mode = self.access_mode;
        cfg.project_repo_path = self.project_repo_path.clone();
        let mut secrets = ResolvedSecrets::default();

        if self.is_file_engine() {
            cfg.file_path = trimmed(&self.file_path).map(PathBuf::from);
            secrets.sqlcipher_key = secret(&self.sqlcipher_key);
            return Ok((cfg, secrets));
        }

        cfg.host = trimmed(&self.host);
        cfg.port = port(&self.port);
        cfg.username = trimmed(&self.username);
        cfg.default_database = trimmed(&self.database);
        secrets.password = secret(&self.password);

        if self.ssh_enabled {
            let key_auth = self.ssh_auth == SshAuth::PrivateKey;
            cfg.ssh = Some(SshConfig {
                host: trimmed(&self.ssh_host).unwrap_or_default(),
                port: port(&self.ssh_port).unwrap_or(22),
                username: trimmed(&self.ssh_username).unwrap_or_default(),
                private_key_path: key_auth.then(|| user_path(&self.ssh_key_path)).flatten(),
                secret_ref: None,
            });
            if key_auth {
                secrets.ssh_passphrase = secret(&self.ssh_passphrase);
            } else {
                secrets.ssh_password = secret(&self.ssh_password);
            }
        }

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
}
