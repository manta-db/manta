//! Connection configuration persistence. Secrets only ever go through a [`SecretStore`].

use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use manta_core::connection::{
    ConnectionConfig, EngineKind, ResolvedSecrets, SshAuthMethod, normalize_group,
};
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
            ..Default::default()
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
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SecretEdits {
    pub password: SecretEdit,
    pub sqlcipher_key: SecretEdit,
    pub ssh_password: SecretEdit,
    pub ssh_passphrase: SecretEdit,
    pub jump_ssh_password: SecretEdit,
    pub jump_ssh_passphrase: SecretEdit,
    pub tls_client_key_pem: SecretEdit,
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
        ]
        .into_iter()
        .any(|e| *e != SecretEdit::Keep)
    }
}

/// Drops the secrets that do not apply to `cfg` (inactive SSH/TLS sections, a TLS client key
/// without a client cert, engine-irrelevant ones).
pub fn applicable_secrets(cfg: &ConnectionConfig, s: ResolvedSecrets) -> ResolvedSecrets {
    let mut out = ResolvedSecrets::default();
    if matches!(cfg.engine, EngineKind::Sqlite | EngineKind::DuckDb) {
        out.sqlcipher_key = s.sqlcipher_key;
        return out;
    }
    out.password = s.password;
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
            ..Default::default()
        };
        Ok(applicable_secrets(cfg, merged))
    }

    /// Edit-mode save: merges `edits` over the stored secrets, then saves.
    pub fn update(&self, cfg: ConnectionConfig, edits: SecretEdits) -> Result<ConnectionConfig> {
        let secrets = self.merged_secrets(&cfg, &edits)?;
        self.save(cfg, secrets)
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
