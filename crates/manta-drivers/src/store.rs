//! Connection configuration persistence. Secrets only ever go through a [`SecretStore`].

use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use manta_core::connection::{
    AwsAuthMode, BigQueryAuthMode, ConnectionConfig, DatabricksAuthMode, EngineOptions,
    HttpAuthMode, RedshiftAuthMode, ResolvedSecrets, SnowflakeAuthMode, SshAuthMethod,
    normalize_group,
};
use manta_core::driver::OAuthTokenSet;
use manta_core::engine_spec::ConnectionFormKind;
use manta_core::{MantaError, Result};
use serde::{Deserialize, Serialize};

const KEYRING_SERVICE: &str = "manta";

/// Default location of the connection list: `<config dir>/manta/connections.json`.
pub fn default_config_path() -> Option<PathBuf> {
    dirs::config_dir().map(|d| d.join("manta").join("connections.json"))
}

/// Opaque secret storage keyed by a connection's `secret_ref`.
pub trait SecretStore: Send + Sync {
    fn get(&self, key: &str) -> Result<Option<String>>;
    fn set(&self, key: &str, value: &str) -> Result<()>;
    fn delete(&self, key: &str) -> Result<()>;
}

/// OS keyring backed secret store (service name `manta`).
#[derive(Debug, Default)]
pub struct KeyringSecretStore;

fn keyring_err(e: keyring::Error) -> MantaError {
    MantaError::Auth(format!("keyring: {e}"))
}

impl KeyringSecretStore {
    fn entry(key: &str) -> Result<keyring::Entry> {
        keyring::Entry::new(KEYRING_SERVICE, key).map_err(keyring_err)
    }
}

impl SecretStore for KeyringSecretStore {
    fn get(&self, key: &str) -> Result<Option<String>> {
        match Self::entry(key)?.get_password() {
            Ok(v) => Ok(Some(v)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(keyring_err(e)),
        }
    }

    fn set(&self, key: &str, value: &str) -> Result<()> {
        Self::entry(key)?.set_password(value).map_err(keyring_err)
    }

    fn delete(&self, key: &str) -> Result<()> {
        match Self::entry(key)?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(keyring_err(e)),
        }
    }
}

/// In-process secret store for tests and headless use.
#[derive(Default)]
pub struct InMemorySecretStore {
    map: Mutex<HashMap<String, String>>,
}

impl InMemorySecretStore {
    fn map(&self) -> MutexGuard<'_, HashMap<String, String>> {
        self.map.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl SecretStore for InMemorySecretStore {
    fn get(&self, key: &str) -> Result<Option<String>> {
        Ok(self.map().get(key).cloned())
    }

    fn set(&self, key: &str, value: &str) -> Result<()> {
        self.map().insert(key.to_string(), value.to_string());
        Ok(())
    }

    fn delete(&self, key: &str) -> Result<()> {
        self.map().remove(key);
        Ok(())
    }
}

/// Serialized form of [`ResolvedSecrets`] kept in the secret store (one blob per `secret_ref`).
#[derive(Default, Serialize, Deserialize)]
struct SecretBlob {
    password: Option<String>,
    ssh_password: Option<String>,
    ssh_passphrase: Option<String>,
    #[serde(default)]
    jump_ssh_password: Option<String>,
    #[serde(default)]
    jump_ssh_passphrase: Option<String>,
    tls_client_key_pem: Option<String>,
    sqlcipher_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    access_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    private_key_pem: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    private_key_passphrase: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    service_account_json: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    client_secret: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    aws_access_key_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    aws_secret_access_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    aws_session_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    oauth_refresh_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    oauth_access_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    oauth_expires_at: Option<i64>,
}

impl From<ResolvedSecrets> for SecretBlob {
    fn from(s: ResolvedSecrets) -> Self {
        Self {
            password: s.password,
            ssh_password: s.ssh_password,
            ssh_passphrase: s.ssh_passphrase,
            jump_ssh_password: s.jump_ssh_password,
            jump_ssh_passphrase: s.jump_ssh_passphrase,
            tls_client_key_pem: s.tls_client_key_pem,
            sqlcipher_key: s.sqlcipher_key,
            access_token: s.access_token,
            private_key_pem: s.private_key_pem,
            private_key_passphrase: s.private_key_passphrase,
            service_account_json: s.service_account_json,
            client_secret: s.client_secret,
            aws_access_key_id: s.aws_access_key_id,
            aws_secret_access_key: s.aws_secret_access_key,
            aws_session_token: s.aws_session_token,
            oauth_refresh_token: s.oauth_refresh_token,
            oauth_access_token: s.oauth_access_token,
            oauth_expires_at: s.oauth_expires_at,
        }
    }
}

impl From<SecretBlob> for ResolvedSecrets {
    fn from(b: SecretBlob) -> Self {
        Self {
            password: b.password,
            ssh_password: b.ssh_password,
            ssh_passphrase: b.ssh_passphrase,
            jump_ssh_password: b.jump_ssh_password,
            jump_ssh_passphrase: b.jump_ssh_passphrase,
            tls_client_key_pem: b.tls_client_key_pem,
            sqlcipher_key: b.sqlcipher_key,
            access_token: b.access_token,
            private_key_pem: b.private_key_pem,
            private_key_passphrase: b.private_key_passphrase,
            service_account_json: b.service_account_json,
            client_secret: b.client_secret,
            aws_access_key_id: b.aws_access_key_id,
            aws_secret_access_key: b.aws_secret_access_key,
            aws_session_token: b.aws_session_token,
            oauth_refresh_token: b.oauth_refresh_token,
            oauth_access_token: b.oauth_access_token,
            oauth_expires_at: b.oauth_expires_at,
        }
    }
}

fn is_empty(s: &ResolvedSecrets) -> bool {
    s.password.is_none()
        && s.ssh_password.is_none()
        && s.ssh_passphrase.is_none()
        && s.jump_ssh_password.is_none()
        && s.jump_ssh_passphrase.is_none()
        && s.tls_client_key_pem.is_none()
        && s.sqlcipher_key.is_none()
        && s.access_token.is_none()
        && s.private_key_pem.is_none()
        && s.private_key_passphrase.is_none()
        && s.service_account_json.is_none()
        && s.client_secret.is_none()
        && s.aws_access_key_id.is_none()
        && s.aws_secret_access_key.is_none()
        && s.aws_session_token.is_none()
        && s.oauth_refresh_token.is_none()
        && s.oauth_access_token.is_none()
        && s.oauth_expires_at.is_none()
}

/// What an edit does to one stored secret.
#[derive(Clone, Default, PartialEq, Eq)]
pub enum SecretEdit {
    /// Leave the stored value as is.
    #[default]
    Keep,
    /// Remove the stored value.
    Clear,
    /// Replace the stored value.
    Set(String),
}

impl std::fmt::Debug for SecretEdit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Keep => f.write_str("Keep"),
            Self::Clear => f.write_str("Clear"),
            Self::Set(_) => f.write_str("Set(<redacted>)"),
        }
    }
}

impl SecretEdit {
    fn apply(&self, stored: Option<String>) -> Option<String> {
        match self {
            Self::Keep => stored,
            Self::Clear => None,
            Self::Set(v) => Some(v.clone()),
        }
    }
}

/// Per-secret edits applied over the stored secrets of a connection.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct SecretEdits {
    pub password: SecretEdit,
    pub sqlcipher_key: SecretEdit,
    pub ssh_password: SecretEdit,
    pub ssh_passphrase: SecretEdit,
    pub jump_ssh_password: SecretEdit,
    pub jump_ssh_passphrase: SecretEdit,
    pub tls_client_key_pem: SecretEdit,
    pub access_token: SecretEdit,
    pub private_key_pem: SecretEdit,
    pub private_key_passphrase: SecretEdit,
    pub service_account_json: SecretEdit,
    pub client_secret: SecretEdit,
    pub aws_access_key_id: SecretEdit,
    pub aws_secret_access_key: SecretEdit,
    pub aws_session_token: SecretEdit,
    pub oauth_refresh_token: SecretEdit,
    pub oauth_access_token: SecretEdit,
    /// `None` keeps the stored expiry, `Some(None)` clears it, `Some(Some(ts))` replaces it.
    pub oauth_expires_at: Option<Option<i64>>,
}

impl std::fmt::Debug for SecretEdits {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let expires_debug = match self.oauth_expires_at {
            None => "Keep",
            Some(None) => "Clear",
            Some(Some(_)) => "Set(<redacted>)",
        };
        f.debug_struct("SecretEdits")
            .field("password", &self.password)
            .field("sqlcipher_key", &self.sqlcipher_key)
            .field("ssh_password", &self.ssh_password)
            .field("ssh_passphrase", &self.ssh_passphrase)
            .field("jump_ssh_password", &self.jump_ssh_password)
            .field("jump_ssh_passphrase", &self.jump_ssh_passphrase)
            .field("tls_client_key_pem", &self.tls_client_key_pem)
            .field("access_token", &self.access_token)
            .field("private_key_pem", &self.private_key_pem)
            .field("private_key_passphrase", &self.private_key_passphrase)
            .field("service_account_json", &self.service_account_json)
            .field("client_secret", &self.client_secret)
            .field("aws_access_key_id", &self.aws_access_key_id)
            .field("aws_secret_access_key", &self.aws_secret_access_key)
            .field("aws_session_token", &self.aws_session_token)
            .field("oauth_refresh_token", &self.oauth_refresh_token)
            .field("oauth_access_token", &self.oauth_access_token)
            .field("oauth_expires_at", &expires_debug)
            .finish()
    }
}

impl SecretEdits {
    /// True when any secret is set or cleared.
    pub fn any_change(&self) -> bool {
        [
            &self.password,
            &self.sqlcipher_key,
            &self.ssh_password,
            &self.ssh_passphrase,
            &self.jump_ssh_password,
            &self.jump_ssh_passphrase,
            &self.tls_client_key_pem,
            &self.access_token,
            &self.private_key_pem,
            &self.private_key_passphrase,
            &self.service_account_json,
            &self.client_secret,
            &self.aws_access_key_id,
            &self.aws_secret_access_key,
            &self.aws_session_token,
            &self.oauth_refresh_token,
            &self.oauth_access_token,
        ]
        .into_iter()
        .any(|e| *e != SecretEdit::Keep)
            || self.oauth_expires_at.is_some()
    }
}

/// Drops the secrets that do not apply to `cfg` (inactive SSH/TLS sections, a TLS client key
/// without a client cert, engine-irrelevant or inactive auth-mode ones).
pub fn applicable_secrets(cfg: &ConnectionConfig, s: ResolvedSecrets) -> ResolvedSecrets {
    let mut out = ResolvedSecrets::default();
    if cfg.engine.spec().form_kind == ConnectionFormKind::File {
        out.sqlcipher_key = s.sqlcipher_key;
        return out;
    }

    let retain_oauth = |out: &mut ResolvedSecrets, s: &ResolvedSecrets| {
        out.oauth_refresh_token = s.oauth_refresh_token.clone();
        out.oauth_access_token = s.oauth_access_token.clone();
        out.oauth_expires_at = s.oauth_expires_at;
    };
    let retain_aws_keys = |out: &mut ResolvedSecrets, s: &ResolvedSecrets| {
        out.aws_access_key_id = s.aws_access_key_id.clone();
        out.aws_secret_access_key = s.aws_secret_access_key.clone();
        out.aws_session_token = s.aws_session_token.clone();
    };

    match cfg.engine_options.as_ref() {
        None
        | Some(
            EngineOptions::ClickHouse { .. }
            | EngineOptions::MongoDb { .. }
            | EngineOptions::Redis { .. },
        ) => {
            out.password = s.password;
        }
        Some(EngineOptions::Redshift { auth_mode, .. }) => match auth_mode {
            RedshiftAuthMode::Password => out.password = s.password,
            RedshiftAuthMode::AwsIam => retain_aws_keys(&mut out, &s),
        },
        Some(
            EngineOptions::TrinoPresto { auth_mode, .. }
            | EngineOptions::Druid { auth_mode }
            | EngineOptions::Pinot { auth_mode, .. },
        ) => match auth_mode {
            HttpAuthMode::None => {}
            HttpAuthMode::Basic => out.password = s.password,
            HttpAuthMode::BearerToken => out.access_token = s.access_token,
        },
        Some(EngineOptions::Snowflake { auth_mode, .. }) => match auth_mode {
            SnowflakeAuthMode::KeyPair => {
                out.private_key_pem = s.private_key_pem;
                out.private_key_passphrase = s.private_key_passphrase;
            }
            SnowflakeAuthMode::Pat => {
                out.access_token = s.access_token;
            }
            SnowflakeAuthMode::BrowserSso => {
                retain_oauth(&mut out, &s);
            }
            SnowflakeAuthMode::OAuthPkce => {
                out.client_secret = s.client_secret.clone();
                retain_oauth(&mut out, &s);
            }
            SnowflakeAuthMode::Password => {
                out.password = s.password;
            }
        },
        Some(EngineOptions::BigQuery { auth_mode, .. }) => match auth_mode {
            BigQueryAuthMode::ServiceAccountJson => {
                out.service_account_json = s.service_account_json;
            }
            BigQueryAuthMode::GoogleAdc => {}
            BigQueryAuthMode::OAuthPkce => {
                out.client_secret = s.client_secret.clone();
                retain_oauth(&mut out, &s);
            }
        },
        Some(EngineOptions::Databricks { auth_mode, .. }) => match auth_mode {
            DatabricksAuthMode::Pat => {
                out.access_token = s.access_token;
            }
            DatabricksAuthMode::OAuthM2m | DatabricksAuthMode::OAuthU2mPkce => {
                out.client_secret = s.client_secret.clone();
                retain_oauth(&mut out, &s);
            }
        },
        Some(EngineOptions::Athena { auth_mode, .. }) => match auth_mode {
            AwsAuthMode::StaticKeys => retain_aws_keys(&mut out, &s),
            AwsAuthMode::Profile | AwsAuthMode::Env | AwsAuthMode::CliSso => {}
        },
    }

    if let Some(ssh) = &cfg.ssh {
        match ssh.auth_method() {
            SshAuthMethod::Password => out.ssh_password = s.ssh_password,
            SshAuthMethod::PrivateKey => out.ssh_passphrase = s.ssh_passphrase,
            SshAuthMethod::Agent => {}
        }
        if let Some(jump) = &ssh.jump_host {
            match jump.auth_method() {
                SshAuthMethod::Password => out.jump_ssh_password = s.jump_ssh_password,
                SshAuthMethod::PrivateKey => out.jump_ssh_passphrase = s.jump_ssh_passphrase,
                SshAuthMethod::Agent => {}
            }
        }
    }
    if cfg.tls.enabled && cfg.tls.client_cert_path.is_some() {
        out.tls_client_key_pem = s.tls_client_key_pem;
    }
    out
}

#[derive(Serialize, Deserialize)]
struct GroupsFile {
    version: u32,
    groups: Vec<String>,
}

fn has_group(groups: &[String], name: &str) -> bool {
    let name = name.to_lowercase();
    groups.iter().any(|g| g.to_lowercase() == name)
}

/// Drops blank and case-insensitive duplicate names from `stored` (first casing wins), then
/// appends each group used by `connections` that is not yet present, in array order.
pub fn reconcile_groups(stored: Vec<String>, connections: &[ConnectionConfig]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let used = connections
        .iter()
        .filter_map(|c| c.group.as_deref().and_then(normalize_group));
    for name in stored.iter().filter_map(|g| normalize_group(g)).chain(used) {
        if !has_group(&out, &name) {
            out.push(name);
        }
    }
    out
}

/// Persists connection configs as JSON and their secrets in a [`SecretStore`].
pub struct ConnectionStore {
    config_path: PathBuf,
    secrets: Arc<dyn SecretStore>,
    write_lock: Mutex<()>,
}

impl ConnectionStore {
    pub fn new(config_path: PathBuf, secrets: Arc<dyn SecretStore>) -> Self {
        Self {
            config_path,
            secrets,
            write_lock: Mutex::new(()),
        }
    }

    pub fn list(&self) -> Result<Vec<ConnectionConfig>> {
        match std::fs::read(&self.config_path) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| {
                MantaError::Io(std::io::Error::new(std::io::ErrorKind::InvalidData, e))
            }),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(e) => Err(e.into()),
        }
    }

    fn groups_path(&self) -> PathBuf {
        self.config_path.with_file_name("connection_groups.json")
    }

    fn read_groups(&self) -> Result<Vec<String>> {
        match std::fs::read(self.groups_path()) {
            Ok(bytes) => serde_json::from_slice::<GroupsFile>(&bytes)
                .map(|f| f.groups)
                .map_err(|e| {
                    MantaError::Io(std::io::Error::new(std::io::ErrorKind::InvalidData, e))
                }),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(e) => Err(e.into()),
        }
    }

    /// Stored group names (ordered) plus any group used by a connection but not yet stored.
    pub fn list_groups(&self) -> Result<Vec<String>> {
        Ok(reconcile_groups(self.read_groups()?, &self.list()?))
    }

    /// Applies `edit` to the connection list and group list and persists both. `edit` may
    /// reorder or regroup connections but not add or remove them; that, or case-insensitive
    /// duplicate group names, is rejected before anything is written. Secrets are untouched.
    pub fn rewrite<F>(&self, edit: F) -> Result<(Vec<ConnectionConfig>, Vec<String>)>
    where
        F: FnOnce(&mut Vec<ConnectionConfig>, &mut Vec<String>),
    {
        let _guard = self.write_lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut all = self.list()?;
        let mut groups = reconcile_groups(self.read_groups()?, &all);
        let sorted_ids = |v: &[ConnectionConfig]| {
            let mut ids: Vec<String> = v.iter().map(|c| c.id.clone()).collect();
            ids.sort();
            ids
        };
        let before = sorted_ids(&all);
        edit(&mut all, &mut groups);
        if sorted_ids(&all) != before {
            return Err(MantaError::Connection("connection set changed".into()));
        }
        let mut seen: Vec<String> = Vec::new();
        for g in &groups {
            if has_group(&seen, g) {
                return Err(MantaError::Connection("duplicate group name".into()));
            }
            seen.push(g.clone());
        }
        self.write_all(&all)?;
        let json = serde_json::to_vec_pretty(&GroupsFile {
            version: 1,
            groups: groups.clone(),
        })
        .map_err(|e| MantaError::Io(std::io::Error::new(std::io::ErrorKind::InvalidData, e)))?;
        write_atomic(&self.groups_path(), &json)?;
        Ok((all, groups))
    }

    /// Inserts `copy` (new id/name already set) right after `id`, with a copy of `id`'s
    /// secrets under a fresh `secret_ref` (`None` when `id` has no secrets).
    pub fn duplicate(&self, id: &str, mut copy: ConnectionConfig) -> Result<ConnectionConfig> {
        let _guard = self.write_lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut all = self.list()?;
        let idx = all
            .iter()
            .position(|c| c.id == id)
            .ok_or_else(|| MantaError::Connection(format!("unknown connection: {id}")))?;
        let blob = match &all[idx].secret_ref {
            Some(r) => self.secrets.get(r)?,
            None => None,
        };
        copy.secret_ref = None;
        if let Some(blob) = blob {
            let key = uuid::Uuid::new_v4().to_string();
            self.secrets.set(&key, &blob)?;
            copy.secret_ref = Some(key);
        }
        all.insert(idx + 1, copy.clone());
        if let Err(e) = self.write_all(&all) {
            if let Some(key) = &copy.secret_ref {
                let _ = self.secrets.delete(key);
            }
            return Err(e);
        }
        Ok(copy)
    }

    pub fn get(&self, id: &str) -> Result<Option<ConnectionConfig>> {
        Ok(self.list()?.into_iter().find(|c| c.id == id))
    }

    /// Saves (insert or replace by id) `cfg`; its secrets replace any previously stored ones.
    ///
    /// A `secret_ref` is generated when secrets are given and none is set. Returns the
    /// config as persisted.
    pub fn save(
        &self,
        mut cfg: ConnectionConfig,
        secrets: ResolvedSecrets,
    ) -> Result<ConnectionConfig> {
        let _guard = self.write_lock.lock().unwrap_or_else(|e| e.into_inner());
        if is_empty(&secrets) {
            if let Some(r) = &cfg.secret_ref {
                self.secrets.delete(r)?;
            }
        } else {
            let key = cfg
                .secret_ref
                .get_or_insert_with(|| uuid::Uuid::new_v4().to_string())
                .clone();
            let blob = serde_json::to_string(&SecretBlob::from(secrets))
                .map_err(|e| MantaError::Auth(format!("encode secrets: {e}")))?;
            self.secrets.set(&key, &blob)?;
        }
        let mut all = self.list()?;
        match all.iter_mut().find(|c| c.id == cfg.id) {
            Some(slot) => *slot = cfg.clone(),
            None => all.push(cfg.clone()),
        }
        self.write_all(&all)?;
        Ok(cfg)
    }

    /// The stored secrets of `cfg.id` (none when unknown) with `edits` applied, restricted to
    /// the secrets that apply to `cfg`.
    pub fn merged_secrets(
        &self,
        cfg: &ConnectionConfig,
        edits: &SecretEdits,
    ) -> Result<ResolvedSecrets> {
        let stored = if self.get(&cfg.id)?.is_some() {
            self.resolve_secrets(&cfg.id)?
        } else {
            ResolvedSecrets::default()
        };
        let merged = ResolvedSecrets {
            password: edits.password.apply(stored.password),
            sqlcipher_key: edits.sqlcipher_key.apply(stored.sqlcipher_key),
            ssh_password: edits.ssh_password.apply(stored.ssh_password),
            ssh_passphrase: edits.ssh_passphrase.apply(stored.ssh_passphrase),
            jump_ssh_password: edits.jump_ssh_password.apply(stored.jump_ssh_password),
            jump_ssh_passphrase: edits.jump_ssh_passphrase.apply(stored.jump_ssh_passphrase),
            tls_client_key_pem: edits.tls_client_key_pem.apply(stored.tls_client_key_pem),
            access_token: edits.access_token.apply(stored.access_token),
            private_key_pem: edits.private_key_pem.apply(stored.private_key_pem),
            private_key_passphrase: edits
                .private_key_passphrase
                .apply(stored.private_key_passphrase),
            service_account_json: edits
                .service_account_json
                .apply(stored.service_account_json),
            client_secret: edits.client_secret.apply(stored.client_secret),
            aws_access_key_id: edits.aws_access_key_id.apply(stored.aws_access_key_id),
            aws_secret_access_key: edits
                .aws_secret_access_key
                .apply(stored.aws_secret_access_key),
            aws_session_token: edits.aws_session_token.apply(stored.aws_session_token),
            oauth_refresh_token: edits
                .oauth_refresh_token
                .apply(stored.oauth_refresh_token),
            oauth_access_token: edits.oauth_access_token.apply(stored.oauth_access_token),
            oauth_expires_at: match edits.oauth_expires_at {
                None => stored.oauth_expires_at,
                Some(v) => v,
            },
        };
        Ok(applicable_secrets(cfg, merged))
    }

    /// Edit-mode save: merges `edits` over the stored secrets, then saves.
    pub fn update(&self, cfg: ConnectionConfig, edits: SecretEdits) -> Result<ConnectionConfig> {
        let secrets = self.merged_secrets(&cfg, &edits)?;
        self.save(cfg, secrets)
    }

    /// Atomically updates persisted OAuth2 tokens for connection `id` without modifying any other
    /// stored secret fields. Preserves the existing refresh token if `tokens.refresh_token` is `None`.
    pub fn update_oauth_tokens(&self, id: &str, tokens: OAuthTokenSet) -> Result<()> {
        let _guard = self.write_lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut all = self.list()?;
        let Some(slot) = all.iter_mut().find(|c| c.id == id) else {
            return Err(MantaError::Connection(format!("unknown connection: {id}")));
        };

        let (key, created_ref, mut blob) = match &slot.secret_ref {
            Some(existing) => {
                let blob = match self.secrets.get(existing)? {
                    Some(json) => serde_json::from_str::<SecretBlob>(&json)
                        .map_err(|e| MantaError::Auth(format!("decode secrets: {e}")))?,
                    None => SecretBlob::default(),
                };
                (existing.clone(), false, blob)
            }
            None => (uuid::Uuid::new_v4().to_string(), true, SecretBlob::default()),
        };

        blob.oauth_access_token = Some(tokens.access_token);
        if let Some(rt) = tokens.refresh_token {
            blob.oauth_refresh_token = Some(rt);
        }
        blob.oauth_expires_at = Some(tokens.expires_at);

        let encoded = serde_json::to_string(&blob)
            .map_err(|e| MantaError::Auth(format!("encode secrets: {e}")))?;
        self.secrets.set(&key, &encoded)?;

        if created_ref {
            slot.secret_ref = Some(key.clone());
            if let Err(e) = self.write_all(&all) {
                let _ = self.secrets.delete(&key);
                return Err(e);
            }
        }
        Ok(())
    }

    /// Updates connection metadata in place without touching the [`SecretStore`].
    ///
    /// Returns `Ok(None)` when `id` is not found.
    pub fn update_metadata(
        &self,
        id: &str,
        edit: impl FnOnce(&mut ConnectionConfig),
    ) -> Result<Option<ConnectionConfig>> {
        let _guard = self.write_lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut all = self.list()?;
        let Some(slot) = all.iter_mut().find(|c| c.id == id) else {
            return Ok(None);
        };
        edit(slot);
        let updated = slot.clone();
        self.write_all(&all)?;
        Ok(Some(updated))
    }

    /// Saves a batch of connections atomically into `connections.json` under a single lock.
    ///
    /// Loads the existing config list before touching the [`SecretStore`], writes fresh
    /// secret keys only for connections with non-empty applicable secrets, rolls back only
    /// newly created secret keys on failure (never deleting pre-existing secrets), and
    /// cleans up replaced secret keys only after `connections.json` is durably written.
    pub fn save_batch(
        &self,
        items: Vec<(ConnectionConfig, ResolvedSecrets)>,
    ) -> Result<Vec<ConnectionConfig>> {
        if items.is_empty() {
            return Ok(Vec::new());
        }
        let _guard = self.write_lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut all = self.list()?;
        let mut newly_written_refs: Vec<String> = Vec::new();
        let mut old_refs_to_cleanup: Vec<String> = Vec::new();
        let mut saved: Vec<ConnectionConfig> = Vec::with_capacity(items.len());

        let rollback = |refs: &[String]| {
            for key in refs {
                let _ = self.secrets.delete(key);
            }
        };

        for (mut cfg, raw_secrets) in items {
            let secrets = applicable_secrets(&cfg, raw_secrets);
            if let Some(existing_ref) = all
                .iter()
                .find(|c| c.id == cfg.id)
                .and_then(|c| c.secret_ref.clone())
            {
                old_refs_to_cleanup.push(existing_ref);
            }
            if let Some(incoming_ref) = cfg.secret_ref.take() {
                old_refs_to_cleanup.push(incoming_ref);
            }

            if !is_empty(&secrets) {
                let new_ref = uuid::Uuid::new_v4().to_string();
                let blob = match serde_json::to_string(&SecretBlob::from(secrets)) {
                    Ok(blob) => blob,
                    Err(e) => {
                        rollback(&newly_written_refs);
                        return Err(MantaError::Auth(format!("encode secrets: {e}")));
                    }
                };
                if let Err(e) = self.secrets.set(&new_ref, &blob) {
                    rollback(&newly_written_refs);
                    return Err(e);
                }
                newly_written_refs.push(new_ref.clone());
                cfg.secret_ref = Some(new_ref);
            }

            match all.iter_mut().find(|c| c.id == cfg.id) {
                Some(slot) => *slot = cfg.clone(),
                None => all.push(cfg.clone()),
            }
            saved.push(cfg);
        }

        if let Err(e) = self.write_all(&all) {
            rollback(&newly_written_refs);
            return Err(e);
        }

        for old_ref in old_refs_to_cleanup {
            let still_used = all.iter().any(|c| c.secret_ref.as_deref() == Some(&old_ref));
            if !still_used {
                let _ = self.secrets.delete(&old_ref);
            }
        }
        Ok(saved)
    }

    /// Removes a connection and its stored secrets. Unknown ids are a no-op. The secrets go
    /// first: if the secret store fails, the connection stays listed and a retry works; if
    /// the config write then fails, the connection stays without secrets and a retry still
    /// works (a missing secret deletes as `Ok`).
    pub fn delete(&self, id: &str) -> Result<()> {
        let _guard = self.write_lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut all = self.list()?;
        let Some(pos) = all.iter().position(|c| c.id == id) else {
            return Ok(());
        };
        let removed = all.remove(pos);
        if let Some(r) = removed.secret_ref {
            self.secrets.delete(&r)?;
        }
        self.write_all(&all)
    }

    /// Loads the secrets saved for connection `id` (empty when it has none).
    pub fn resolve_secrets(&self, id: &str) -> Result<ResolvedSecrets> {
        let cfg = self
            .get(id)?
            .ok_or_else(|| MantaError::Connection(format!("unknown connection: {id}")))?;
        let Some(key) = cfg.secret_ref else {
            return Ok(ResolvedSecrets::default());
        };
        match self.secrets.get(&key)? {
            Some(json) => serde_json::from_str::<SecretBlob>(&json)
                .map(Into::into)
                .map_err(|e| MantaError::Auth(format!("decode secrets: {e}"))),
            None => Ok(ResolvedSecrets::default()),
        }
    }

    fn write_all(&self, all: &[ConnectionConfig]) -> Result<()> {
        let json = serde_json::to_vec_pretty(all)
            .map_err(|e| MantaError::Io(std::io::Error::new(std::io::ErrorKind::InvalidData, e)))?;
        write_atomic(&self.config_path, &json)?;
        Ok(())
    }
}

/// Writes `bytes` to a temp file (0600 on unix) next to `path`, then renames it into place.
fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(dir)?;
    let tmp = dir.join(format!(".connections.{}.tmp", uuid::Uuid::new_v4()));
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let result = (|| {
        let mut f = opts.open(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        std::fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

#[cfg(test)]
mod tests {
    use manta_core::connection::{
        AwsAuthMode, BigQueryAuthMode, DatabricksAuthMode, EngineKind, EngineOptions, EnvTag,
        HttpAuthMode, RedshiftAuthMode, SnowflakeAuthMode,
    };
    use manta_core::driver::OAuthTokenSet;

    use super::*;

    /// So an older Manta does not lose the connections of a newer one.
    #[test]
    fn a_file_with_an_unknown_engine_is_never_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("connections.json");
        let store = ConnectionStore::new(path.clone(), Arc::new(InMemorySecretStore::default()));
        let cfg = ConnectionConfig::new("cache", EngineKind::Dragonfly, EnvTag::Local);
        store.save(cfg.clone(), ResolvedSecrets::default()).unwrap();
        let newer = std::fs::read_to_string(&path).unwrap().replace("Dragonfly", "NotYetKnown");
        std::fs::write(&path, &newer).unwrap();
        assert!(store.list().is_err());
        assert!(store.save(cfg.clone(), ResolvedSecrets::default()).is_err());
        assert!(store.delete(&cfg.id).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), newer);
    }

    #[test]
    fn legacy_secret_blob_deserializes_and_update_oauth_tokens_persists_without_clobbering_other_secrets()
     {
        let dir = tempfile::tempdir().unwrap();
        let secret_store = Arc::new(InMemorySecretStore::default());
        let store = ConnectionStore::new(dir.path().join("connections.json"), secret_store.clone());

        let mut cfg = ConnectionConfig::new("snow", EngineKind::Postgres, EnvTag::Prod);
        let secret_key = "legacy-secret-ref".to_string();
        cfg.secret_ref = Some(secret_key.clone());
        cfg.engine_options = Some(EngineOptions::Snowflake {
            account: "xy123".into(),
            warehouse: None,
            role: None,
            schema: None,
            auth_mode: SnowflakeAuthMode::OAuthPkce,
            oauth_client_id: Some("cid".into()),
            oauth_redirect_port: None,
            oauth_scope: None,
        });

        // Save config without touching secrets, then plant a legacy SecretBlob missing all new keys.
        let saved = store.save(cfg, ResolvedSecrets::default()).unwrap();
        let mut cfg_with_ref = saved.clone();
        cfg_with_ref.secret_ref = Some(secret_key.clone());
        // Write connections.json with the secret_ref pointing at the legacy blob.
        secret_store
            .set(
                &secret_key,
                r#"{"password":"legacy-pw","ssh_password":null,"ssh_passphrase":null,"tls_client_key_pem":null,"sqlcipher_key":null}"#,
            )
            .unwrap();
        // Re-save metadata via save_batch or direct write_all: use save with password? No, we want to test exact legacy JSON!
        store.write_all(&[cfg_with_ref.clone()]).unwrap();

        let loaded = store.resolve_secrets(&cfg_with_ref.id).unwrap();
        assert_eq!(loaded.password.as_deref(), Some("legacy-pw"));
        assert_eq!(loaded.access_token, None);
        assert_eq!(loaded.oauth_refresh_token, None);
        assert_eq!(loaded.oauth_access_token, None);
        assert_eq!(loaded.oauth_expires_at, None);

        store
            .update_oauth_tokens(
                &cfg_with_ref.id,
                OAuthTokenSet {
                    access_token: "acc-1".into(),
                    refresh_token: Some("ref-1".into()),
                    expires_at: 1_800_000_000,
                },
            )
            .unwrap();

        let after_first = store.resolve_secrets(&cfg_with_ref.id).unwrap();
        assert_eq!(after_first.password.as_deref(), Some("legacy-pw"));
        assert_eq!(after_first.oauth_access_token.as_deref(), Some("acc-1"));
        assert_eq!(after_first.oauth_refresh_token.as_deref(), Some("ref-1"));
        assert_eq!(after_first.oauth_expires_at, Some(1_800_000_000));

        // Refresh without a rotated refresh token must preserve the existing refresh token.
        store
            .update_oauth_tokens(
                &cfg_with_ref.id,
                OAuthTokenSet {
                    access_token: "acc-2".into(),
                    refresh_token: None,
                    expires_at: 1_800_003_600,
                },
            )
            .unwrap();

        let after_second = store.resolve_secrets(&cfg_with_ref.id).unwrap();
        assert_eq!(after_second.password.as_deref(), Some("legacy-pw"));
        assert_eq!(after_second.oauth_access_token.as_deref(), Some("acc-2"));
        assert_eq!(after_second.oauth_refresh_token.as_deref(), Some("ref-1"));
        assert_eq!(after_second.oauth_expires_at, Some(1_800_003_600));
    }

    #[test]
    fn applicable_secrets_retains_cloud_and_oauth_secrets_from_engine_options() {
        let full = ResolvedSecrets {
            password: Some("pw".into()),
            access_token: Some("tok".into()),
            private_key_pem: Some("pem".into()),
            private_key_passphrase: Some("pp".into()),
            service_account_json: Some("sa".into()),
            client_secret: Some("cs".into()),
            aws_access_key_id: Some("akid".into()),
            aws_secret_access_key: Some("asec".into()),
            aws_session_token: Some("atok".into()),
            oauth_refresh_token: Some("ort".into()),
            oauth_access_token: Some("oat".into()),
            oauth_expires_at: Some(1_800_000_000),
            ..Default::default()
        };

        // Snowflake KeyPair keeps only private_key_pem + private_key_passphrase.
        let mut cfg = ConnectionConfig::new("snow", EngineKind::Postgres, EnvTag::Prod);
        cfg.engine_options = Some(EngineOptions::Snowflake {
            account: "a".into(),
            warehouse: None,
            role: None,
            schema: None,
            auth_mode: SnowflakeAuthMode::KeyPair,
            oauth_client_id: None,
            oauth_redirect_port: None,
            oauth_scope: None,
        });
        let got = applicable_secrets(&cfg, full.clone());
        assert_eq!(got.private_key_pem.as_deref(), Some("pem"));
        assert_eq!(got.private_key_passphrase.as_deref(), Some("pp"));
        assert_eq!(got.password, None);
        assert_eq!(got.oauth_access_token, None);

        // BigQuery OAuthPkce keeps client_secret + oauth_* fields.
        cfg.engine_options = Some(EngineOptions::BigQuery {
            project_id: "p".into(),
            location: None,
            auth_mode: BigQueryAuthMode::OAuthPkce,
            service_account_path: None,
            oauth_client_id: Some("cid".into()),
            max_bytes_billed: None,
        });
        let got = applicable_secrets(&cfg, full.clone());
        assert_eq!(got.client_secret.as_deref(), Some("cs"));
        assert_eq!(got.oauth_refresh_token.as_deref(), Some("ort"));
        assert_eq!(got.oauth_access_token.as_deref(), Some("oat"));
        assert_eq!(got.oauth_expires_at, Some(1_800_000_000));
        assert_eq!(got.service_account_json, None);

        // Athena StaticKeys keeps AWS keys only.
        cfg.engine_options = Some(EngineOptions::Athena {
            region: "us-east-1".into(),
            workgroup: "primary".into(),
            s3_output_location: "s3://bucket/".into(),
            catalog: None,
            auth_mode: AwsAuthMode::StaticKeys,
            aws_profile: None,
        });
        let got = applicable_secrets(&cfg, full.clone());
        assert_eq!(got.aws_access_key_id.as_deref(), Some("akid"));
        assert_eq!(got.aws_secret_access_key.as_deref(), Some("asec"));
        assert_eq!(got.aws_session_token.as_deref(), Some("atok"));
        assert_eq!(got.password, None);

        // TrinoPresto BearerToken keeps access_token only.
        cfg.engine_options = Some(EngineOptions::TrinoPresto {
            catalog: None,
            schema: None,
            auth_mode: HttpAuthMode::BearerToken,
        });
        let got = applicable_secrets(&cfg, full.clone());
        assert_eq!(got.access_token.as_deref(), Some("tok"));
        assert_eq!(got.password, None);

        // Databricks OAuthM2m keeps client_secret + oauth_*; Redshift AwsIam keeps AWS keys.
        cfg.engine_options = Some(EngineOptions::Databricks {
            workspace_host: "ws".into(),
            http_path: "/sql".into(),
            catalog: None,
            schema: None,
            auth_mode: DatabricksAuthMode::OAuthM2m,
            oauth_client_id: Some("cid".into()),
            oauth_redirect_port: None,
        });
        let got = applicable_secrets(&cfg, full.clone());
        assert_eq!(got.client_secret.as_deref(), Some("cs"));
        assert_eq!(got.access_token, None);

        cfg.engine_options = Some(EngineOptions::Redshift {
            auth_mode: RedshiftAuthMode::AwsIam,
            aws_region: Some("us-east-1".into()),
            aws_profile: None,
            cluster_id: None,
            workgroup: None,
        });
        let got = applicable_secrets(&cfg, full);
        assert_eq!(got.aws_access_key_id.as_deref(), Some("akid"));
        assert_eq!(got.password, None);
    }

    #[test]
    fn secret_edits_handles_new_fields_redacts_expiry_and_is_empty_recognizes_oauth() {
        let dir = tempfile::tempdir().unwrap();
        let store = ConnectionStore::new(
            dir.path().join("connections.json"),
            Arc::new(InMemorySecretStore::default()),
        );

        let mut cfg = ConnectionConfig::new("bq", EngineKind::Postgres, EnvTag::Prod);
        cfg.engine_options = Some(EngineOptions::BigQuery {
            project_id: "p".into(),
            location: None,
            auth_mode: BigQueryAuthMode::OAuthPkce,
            service_account_path: None,
            oauth_client_id: Some("cid".into()),
            max_bytes_billed: None,
        });

        // Save with no secrets yet (secret_ref == None), then update_oauth_tokens assigns secret_ref.
        let saved = store.save(cfg, ResolvedSecrets::default()).unwrap();
        assert_eq!(saved.secret_ref, None);

        store
            .update_oauth_tokens(
                &saved.id,
                OAuthTokenSet {
                    access_token: "oat-1".into(),
                    refresh_token: Some("ort-1".into()),
                    expires_at: 1_850_000_000,
                },
            )
            .unwrap();
        let reloaded_cfg = store.get(&saved.id).unwrap().unwrap();
        assert!(reloaded_cfg.secret_ref.is_some());
        let loaded = store.resolve_secrets(&saved.id).unwrap();
        assert_eq!(loaded.oauth_access_token.as_deref(), Some("oat-1"));
        assert_eq!(loaded.oauth_refresh_token.as_deref(), Some("ort-1"));
        assert_eq!(loaded.oauth_expires_at, Some(1_850_000_000));

        // Unknown id returns an error.
        assert!(
            store
                .update_oauth_tokens(
                    "does-not-exist",
                    OAuthTokenSet {
                        access_token: "x".into(),
                        refresh_token: None,
                        expires_at: 1,
                    },
                )
                .is_err()
        );

        // SecretEdits Debug redacts oauth_expires_at, and any_change detects it + clear works.
        let edits = SecretEdits {
            client_secret: SecretEdit::Set("cs-secret".into()),
            oauth_expires_at: Some(Some(1_999_888_777)),
            ..Default::default()
        };
        assert!(edits.any_change());
        let dbg = format!("{edits:?}");
        assert!(!dbg.contains("cs-secret"));
        assert!(!dbg.contains("1999888777"));

        store.update(reloaded_cfg.clone(), edits).unwrap();
        let after = store.resolve_secrets(&saved.id).unwrap();
        assert_eq!(after.client_secret.as_deref(), Some("cs-secret"));
        assert_eq!(after.oauth_expires_at, Some(1_999_888_777));

        let clear_expiry = SecretEdits {
            oauth_expires_at: Some(None),
            ..Default::default()
        };
        assert!(clear_expiry.any_change());
        store.update(reloaded_cfg, clear_expiry).unwrap();
        let after_clear = store.resolve_secrets(&saved.id).unwrap();
        assert_eq!(after_clear.oauth_expires_at, None);
        assert_eq!(after_clear.oauth_access_token.as_deref(), Some("oat-1"));
    }
}
