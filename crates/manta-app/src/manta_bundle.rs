//! `.manta` connection bundle export/import (plain Git-safe JSON and password-encrypted
//! AES-256-GCM) plus zero-backend Linked Connection Folder synchronization.

use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use manta_core::connection::{ConnectionConfig, EngineKind, ResolvedSecrets};
use manta_drivers::store::{ConnectionStore, SecretEdits};
use ring::pbkdf2;
use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize};

use crate::rewind::crypto::RewindKey;

const PLAIN_FORMAT: &str = "manta-bundle-v1";
const ENCRYPTED_FORMAT: &str = "manta-encrypted-v1";
const PBKDF2_ITERATIONS: u32 = 100_000;
const SALT_LEN: usize = 16;

/// Serializable mirror of [`ResolvedSecrets`], used exclusively inside encrypted `.manta` envelopes.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct BundleSecrets {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    password: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ssh_password: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ssh_passphrase: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    jump_ssh_password: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    jump_ssh_passphrase: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    tls_client_key_pem: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sqlcipher_key: Option<String>,
}

impl From<&ResolvedSecrets> for BundleSecrets {
    fn from(s: &ResolvedSecrets) -> Self {
        Self {
            password: s.password.clone(),
            ssh_password: s.ssh_password.clone(),
            ssh_passphrase: s.ssh_passphrase.clone(),
            jump_ssh_password: s.jump_ssh_password.clone(),
            jump_ssh_passphrase: s.jump_ssh_passphrase.clone(),
            tls_client_key_pem: s.tls_client_key_pem.clone(),
            sqlcipher_key: s.sqlcipher_key.clone(),
        }
    }
}

impl From<BundleSecrets> for ResolvedSecrets {
    fn from(b: BundleSecrets) -> Self {
        Self {
            password: b.password,
            ssh_password: b.ssh_password,
            ssh_passphrase: b.ssh_passphrase,
            jump_ssh_password: b.jump_ssh_password,
            jump_ssh_passphrase: b.jump_ssh_passphrase,
            tls_client_key_pem: b.tls_client_key_pem,
            sqlcipher_key: b.sqlcipher_key,
        }
    }
}

/// One imported connection from a `.manta` bundle. `secrets` is only ever populated when
/// decrypted from an AES-256-GCM `.manta` envelope.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BundleEntry {
    pub config: ConnectionConfig,
    pub secrets: Option<ResolvedSecrets>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct WireBundleEntry {
    config: ConnectionConfig,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    secrets: Option<BundleSecrets>,
}

/// Plain (Git-safe, secret-free) `.manta` bundle JSON payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct MantaBundle {
    format: String,
    version: u32,
    exported_at_ms: u64,
    connections: Vec<WireBundleEntry>,
}

/// Password-protected `.manta` file wrapper using PBKDF2-HMAC-SHA256 + AES-256-GCM.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EncryptedMantaEnvelope {
    pub format: String,
    pub kdf: String,
    pub iterations: u32,
    pub salt_hex: String,
    pub payload_hex: String,
}

/// Summary of syncing a local Linked Connection Folder (e.g. from Git) into `ConnectionStore`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LinkedFolderSyncReport {
    pub files_scanned: usize,
    pub added: usize,
    pub updated: usize,
    pub warnings: Vec<String>,
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Returns a copy of `cfg` with all local keyring references stripped (safe to commit to Git).
pub fn strip_secret_refs(cfg: &ConnectionConfig) -> ConnectionConfig {
    let mut clean = cfg.clone();
    clean.secret_ref = None;
    clean.tls.client_key_secret_ref = None;
    if let Some(ssh) = clean.ssh.as_mut() {
        ssh.secret_ref = None;
    }
    clean
}

/// Serializes `connections` as a plain, secret-free `.manta` JSON bundle safe for Git.
pub fn export_plain_manta(connections: &[ConnectionConfig]) -> Result<String, String> {
    let entries = connections
        .iter()
        .map(|c| WireBundleEntry {
            config: strip_secret_refs(c),
            secrets: None,
        })
        .collect();
    let bundle = MantaBundle {
        format: PLAIN_FORMAT.into(),
        version: 1,
        exported_at_ms: now_ms(),
        connections: entries,
    };
    serde_json::to_string_pretty(&bundle).map_err(|e| format!("serialize .manta bundle: {e}"))
}

/// Encrypts `entries` (configs + optional secrets) into an AES-256-GCM `.manta` envelope
/// using a key derived from `passphrase` via PBKDF2-HMAC-SHA256.
pub fn export_encrypted_manta(
    entries: &[(ConnectionConfig, Option<ResolvedSecrets>)],
    passphrase: &str,
) -> Result<String, String> {
    if passphrase.trim().is_empty() {
        return Err("Enter a passphrase to encrypt the .manta bundle".into());
    }
    let bundle = MantaBundle {
        format: PLAIN_FORMAT.into(),
        version: 1,
        exported_at_ms: now_ms(),
        connections: entries
            .iter()
            .map(|(cfg, sec)| WireBundleEntry {
                config: strip_secret_refs(cfg),
                secrets: sec.as_ref().map(BundleSecrets::from),
            })
            .collect(),
    };
    let plaintext =
        serde_json::to_vec(&bundle).map_err(|e| format!("serialize bundle payload: {e}"))?;

    let mut salt = [0u8; SALT_LEN];
    SystemRandom::new()
        .fill(&mut salt)
        .map_err(|_| "cannot generate salt".to_string())?;

    let key = derive_key(passphrase, &salt, PBKDF2_ITERATIONS)?;
    let sealed = key.seal(&plaintext)?;

    let env = EncryptedMantaEnvelope {
        format: ENCRYPTED_FORMAT.into(),
        kdf: "pbkdf2-hmac-sha256".into(),
        iterations: PBKDF2_ITERATIONS,
        salt_hex: encode_hex(&salt),
        payload_hex: encode_hex(&sealed),
    };
    serde_json::to_string_pretty(&env).map_err(|e| format!("serialize encrypted .manta: {e}"))
}

/// Returns `true` when `content` is an encrypted `.manta` envelope requiring a passphrase.
pub fn is_encrypted_manta(content: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(content)
        .ok()
        .and_then(|v| v.get("format")?.as_str().map(|s| s == ENCRYPTED_FORMAT))
        .unwrap_or(false)
}

/// Parses either a plain `.manta` bundle or an AES-256-GCM encrypted `.manta` envelope.
pub fn import_manta_str(
    content: &str,
    passphrase: Option<&str>,
) -> Result<Vec<BundleEntry>, String> {
    let val: serde_json::Value =
        serde_json::from_str(content).map_err(|e| format!("invalid .manta JSON: {e}"))?;
    let format = val
        .get("format")
        .and_then(|v| v.as_str())
        .unwrap_or(PLAIN_FORMAT);

    if format == ENCRYPTED_FORMAT {
        let pass = passphrase
            .filter(|p| !p.is_empty())
            .ok_or_else(|| "This .manta file is encrypted — enter its passphrase".to_string())?;
        let env: EncryptedMantaEnvelope = serde_json::from_value(val)
            .map_err(|e| format!("malformed encrypted .manta envelope: {e}"))?;
        let salt = decode_hex(&env.salt_hex).ok_or_else(|| "invalid salt hex".to_string())?;
        let blob =
            decode_hex(&env.payload_hex).ok_or_else(|| "invalid ciphertext hex".to_string())?;
        let iters = env.iterations.max(10_000);
        let key = derive_key(pass, &salt, iters)?;
        let plaintext = key.open(&blob).map_err(|_| {
            "Decryption failed — wrong passphrase or corrupted .manta file".to_string()
        })?;
        let bundle: MantaBundle = serde_json::from_slice(&plaintext)
            .map_err(|e| format!("corrupt decrypted .manta bundle: {e}"))?;
        return Ok(bundle
            .connections
            .into_iter()
            .map(|w| BundleEntry {
                config: w.config,
                secrets: w.secrets.map(ResolvedSecrets::from),
            })
            .collect());
    }

    if format != PLAIN_FORMAT {
        return Err(format!("unsupported .manta format '{format}'"));
    }
    let bundle: MantaBundle =
        serde_json::from_value(val).map_err(|e| format!("invalid .manta bundle: {e}"))?;
    Ok(bundle
        .connections
        .into_iter()
        .map(|w| BundleEntry {
            config: w.config,
            secrets: None,
        })
        .collect())
}

/// Classifies each incoming connection against `existing`, returning `Some(existing_id)` when it
/// matches an existing connection by `id` or by `(engine, case-insensitive name)`, or `None` when
/// it is new.
pub fn classify_bundle_duplicates(
    incoming: &[ConnectionConfig],
    existing: &[ConnectionConfig],
) -> Vec<Option<String>> {
    incoming
        .iter()
        .map(|inc| {
            existing
                .iter()
                .find(|c| {
                    c.id == inc.id
                        || (c.engine == inc.engine && c.name.eq_ignore_ascii_case(&inc.name))
                })
                .map(|c| c.id.clone())
        })
        .collect()
}

/// Returns the default TCP port for a server engine in the Cloud Tunnels preset tab.
pub fn default_port_for_cloud_preset_engine(engine: EngineKind) -> u16 {
    match engine {
        EngineKind::Postgres => 5432,
        EngineKind::MySql | EngineKind::MariaDb => 3306,
        EngineKind::MsSql => 1433,
        EngineKind::ClickHouse => 8123,
        EngineKind::MongoDb => 27017,
        EngineKind::Redis => 6379,
        EngineKind::Sqlite | EngineKind::DuckDb => 5432,
    }
}

/// Scans `folder` for plain `*.manta` files (non-recursive + 1 level) and upserts their
/// connections into `store` without clobbering existing local keyring secrets.
pub fn sync_linked_connection_folder(
    folder: &Path,
    store: &ConnectionStore,
) -> Result<LinkedFolderSyncReport, String> {
    if !folder.is_dir() {
        return Err(format!("Linked folder not found: {}", folder.display()));
    }
    let mut manta_files = Vec::new();
    collect_manta_files(folder, 0, &mut manta_files);
    manta_files.sort();

    let mut report = LinkedFolderSyncReport {
        files_scanned: manta_files.len(),
        ..Default::default()
    };
    let mut existing = store.list().map_err(|e| e.to_string())?;

    for path in manta_files {
        let content = match std::fs::read_to_string(&path) {
            Ok(s) => s,
            Err(e) => {
                report
                    .warnings
                    .push(format!("Skipped {}: {e}", path.display()));
                continue;
            }
        };
        if is_encrypted_manta(&content) {
            report.warnings.push(format!(
                "Skipped encrypted file {} (import manually with passphrase)",
                path.file_name().and_then(|n| n.to_str()).unwrap_or("file")
            ));
            continue;
        }
        let entries = match import_manta_str(&content, None) {
            Ok(e) => e,
            Err(err) => {
                report
                    .warnings
                    .push(format!("Skipped {}: {err}", path.display()));
                continue;
            }
        };
        for entry in entries {
            let incoming = strip_secret_refs(&entry.config);
            if let Some(pos) = existing.iter().position(|c| {
                c.id == incoming.id
                    || (c.engine == incoming.engine
                        && c.name.eq_ignore_ascii_case(&incoming.name))
            }) {
                let prev = &existing[pos];
                // Preserve local ID and keyring secret references while syncing team metadata.
                let mut merged = incoming;
                merged.id = prev.id.clone();
                merged.secret_ref = prev.secret_ref.clone();
                merged.tls.client_key_secret_ref = prev.tls.client_key_secret_ref.clone();
                if let (Some(new_ssh), Some(old_ssh)) = (merged.ssh.as_mut(), prev.ssh.as_ref()) {
                    new_ssh.secret_ref = old_ssh.secret_ref.clone();
                }
                if merged != *prev {
                    let saved = store
                        .update(merged, SecretEdits::default())
                        .map_err(|e| e.to_string())?;
                    existing[pos] = saved;
                    report.updated += 1;
                }
            } else {
                let saved = store
                    .save(incoming, ResolvedSecrets::default())
                    .map_err(|e| e.to_string())?;
                existing.push(saved);
                report.added += 1;
            }
        }
    }

    Ok(report)
}

fn collect_manta_files(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    if depth > 2 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if path.file_name().and_then(|n| n.to_str()) != Some(".git") {
                collect_manta_files(&path, depth + 1, out);
            }
        } else if path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("manta"))
        {
            out.push(path);
        }
    }
}

fn derive_key(passphrase: &str, salt: &[u8], iterations: u32) -> Result<RewindKey, String> {
    let iters =
        NonZeroU32::new(iterations).ok_or_else(|| "PBKDF2 iterations must be > 0".to_string())?;
    let mut key_bytes = [0u8; 32];
    pbkdf2::derive(
        pbkdf2::PBKDF2_HMAC_SHA256,
        iters,
        salt,
        passphrase.as_bytes(),
        &mut key_bytes,
    );
    Ok(RewindKey::from_bytes(key_bytes))
}

fn encode_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn decode_hex(s: &str) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) {
        return None;
    }
    let mut out = Vec::with_capacity(s.len() / 2);
    for i in (0..s.len()).step_by(2) {
        out.push(u8::from_str_radix(&s[i..i + 2], 16).ok()?);
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use manta_core::connection::{EngineKind, EnvTag};
    use manta_drivers::store::InMemorySecretStore;

    use super::*;

    fn sample_conn(name: &str, host: &str) -> ConnectionConfig {
        let mut c = ConnectionConfig::new(name, EngineKind::Postgres, EnvTag::Staging);
        c.host = Some(host.into());
        c.port = Some(5432);
        c.username = Some("team".into());
        c.secret_ref = Some("keyring-local-ref".into());
        c
    }

    #[test]
    fn plain_manta_strips_secrets_and_roundtrips() {
        let c = sample_conn("Staging PG", "pg.staging.internal");
        let raw = export_plain_manta(&[c]).unwrap();
        assert!(!raw.contains("keyring-local-ref"));
        assert!(!is_encrypted_manta(&raw));

        let imported = import_manta_str(&raw, None).unwrap();
        assert_eq!(imported.len(), 1);
        assert_eq!(imported[0].config.name, "Staging PG");
        assert!(imported[0].config.secret_ref.is_none());
        assert!(imported[0].secrets.is_none());
    }

    #[test]
    fn encrypted_manta_roundtrips_secrets_and_rejects_wrong_passphrase() {
        let c = sample_conn("Prod PG", "pg.prod.internal");
        let sec = ResolvedSecrets {
            password: Some("super-secret-42".into()),
            ..Default::default()
        };
        let raw = export_encrypted_manta(&[(c, Some(sec))], "correct-horse-battery").unwrap();
        assert!(is_encrypted_manta(&raw));
        assert!(!raw.contains("super-secret-42"));
        assert!(!raw.contains("pg.prod.internal"));

        assert!(import_manta_str(&raw, None).is_err());
        assert!(import_manta_str(&raw, Some("wrong-pass")).is_err());

        let imported = import_manta_str(&raw, Some("correct-horse-battery")).unwrap();
        assert_eq!(imported.len(), 1);
        assert_eq!(
            imported[0]
                .secrets
                .as_ref()
                .and_then(|s| s.password.as_deref()),
            Some("super-secret-42")
        );
    }

    #[test]
    fn linked_connection_folder_syncs_and_preserves_local_secrets() {
        let dir = tempfile::tempdir().unwrap();
        let store_path = dir.path().join("connections.json");
        let secrets = Arc::new(InMemorySecretStore::default());
        let store = ConnectionStore::new(store_path, secrets);

        // Pre-existing local connection with a local keyring secret.
        let mut local = sample_conn("Team Staging", "old.host");
        local.secret_ref = None;
        store
            .save(
                local.clone(),
                ResolvedSecrets {
                    password: Some("my-local-pw".into()),
                    ..Default::default()
                },
            )
            .unwrap();

        let shared_dir = dir.path().join("git-connections");
        std::fs::create_dir_all(&shared_dir).unwrap();
        let team_c1 = sample_conn("Team Staging", "new.host");
        let team_c2 = sample_conn("Team Analytics", "ch.internal");
        std::fs::write(
            shared_dir.join("team.manta"),
            export_plain_manta(&[team_c1, team_c2]).unwrap(),
        )
        .unwrap();
        std::fs::write(
            shared_dir.join("vault.manta"),
            export_encrypted_manta(&[(sample_conn("Locked", "h"), None)], "pw").unwrap(),
        )
        .unwrap();

        let report = sync_linked_connection_folder(&shared_dir, &store).unwrap();
        assert_eq!(report.files_scanned, 2);
        assert_eq!(report.added, 1);
        assert_eq!(report.updated, 1);
        assert_eq!(report.warnings.len(), 1);

        let all = store.list().unwrap();
        let staging = all.iter().find(|c| c.name == "Team Staging").unwrap();
        assert_eq!(staging.host.as_deref(), Some("new.host"));
        let resolved = store.resolve_secrets(&staging.id).unwrap();
        assert_eq!(resolved.password.as_deref(), Some("my-local-pw"));
    }

    #[test]
    fn classify_bundle_duplicates_matches_by_id_or_engine_and_case_insensitive_name() {
        let existing_a = sample_conn("Prod PG", "pg.prod");
        let existing_b = sample_conn("Analytics", "pg.bi");
        let existing = vec![existing_a.clone(), existing_b.clone()];

        let mut by_id = sample_conn("Renamed PG", "pg.new");
        by_id.id = existing_a.id.clone();

        let by_name_ci = sample_conn("analytics", "pg.bi.2");

        let mut diff_engine = sample_conn("Analytics", "ch.bi");
        diff_engine.engine = EngineKind::ClickHouse;

        let unique = sample_conn("Brand New", "pg.fresh");

        let res = classify_bundle_duplicates(&[by_id, by_name_ci, diff_engine, unique], &existing);
        assert_eq!(
            res,
            vec![
                Some(existing_a.id.clone()),
                Some(existing_b.id.clone()),
                None,
                None,
            ]
        );
    }

    #[test]
    fn default_port_for_cloud_preset_engine_covers_all_server_engines() {
        assert_eq!(default_port_for_cloud_preset_engine(EngineKind::Postgres), 5432);
        assert_eq!(default_port_for_cloud_preset_engine(EngineKind::MySql), 3306);
        assert_eq!(default_port_for_cloud_preset_engine(EngineKind::MariaDb), 3306);
        assert_eq!(default_port_for_cloud_preset_engine(EngineKind::MsSql), 1433);
        assert_eq!(default_port_for_cloud_preset_engine(EngineKind::ClickHouse), 8123);
        assert_eq!(default_port_for_cloud_preset_engine(EngineKind::MongoDb), 27017);
        assert_eq!(default_port_for_cloud_preset_engine(EngineKind::Redis), 6379);
    }
}
