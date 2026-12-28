//! Importers for external database clients (TablePlus, DBeaver, DataGrip, Sequel Ace,
//! Beekeeper Studio, Navicat).

pub mod beekeeper;
pub mod datagrip;
pub mod dbeaver;
pub mod navicat;
pub mod plist;
pub mod sequel_ace;
pub mod tableplus;
pub mod xml;

use crate::i18n::tr;
use crate::trf;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use manta_core::connection::{ConnectionConfig, EngineKind, EnvTag, ResolvedSecrets, normalize_group};

use crate::connection_org::{ConnectionFingerprint, fingerprint};
use crate::form::is_file_engine;

/// Supported external database clients for connection import.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ClientKind {
    TablePlus,
    DBeaver,
    DataGrip,
    SequelAce,
    Beekeeper,
    Navicat,
}

impl ClientKind {
    pub const ALL: [Self; 6] = [
        Self::TablePlus,
        Self::DBeaver,
        Self::DataGrip,
        Self::SequelAce,
        Self::Beekeeper,
        Self::Navicat,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::TablePlus => "TablePlus",
            Self::DBeaver => "DBeaver",
            Self::DataGrip => "DataGrip",
            Self::SequelAce => "Sequel Ace",
            Self::Beekeeper => "Beekeeper",
            Self::Navicat => "Navicat",
        }
    }

    pub fn file_hint(self) -> &'static str {
        match self {
            Self::TablePlus => "Connections.plist",
            Self::DBeaver => "data-sources.json",
            Self::DataGrip => "dataSources.xml",
            Self::SequelAce => "Favorites.plist",
            Self::Beekeeper => tr("app.db or .json"),
            Self::Navicat => tr(".ncx export"),
        }
    }

    /// Standard OS locations searched automatically for this client.
    pub fn default_paths(self) -> Vec<PathBuf> {
        match self {
            Self::TablePlus => tableplus::default_paths(),
            Self::DBeaver => dbeaver::default_paths(),
            Self::DataGrip => datagrip::default_paths(),
            Self::SequelAce => sequel_ace::default_paths(),
            Self::Beekeeper => beekeeper::default_paths(),
            Self::Navicat => Vec::new(),
        }
    }
}

/// A candidate connection discovered from an external client or project folder.
///
/// Deliberately does NOT implement `Debug`: `secrets` may hold plaintext passwords.
#[derive(Clone)]
pub struct ImportCandidate {
    pub config: ConnectionConfig,
    pub secrets: ResolvedSecrets,
    pub source_label: String,
    pub needs_password: bool,
    pub already_exists: bool,
}

/// A discovered entry that was skipped (e.g. unsupported engine or missing host).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkippedEntry {
    pub name: String,
    pub reason: String,
}

/// Result of scanning a client or project folder.
#[derive(Default)]
pub struct ScanReport {
    pub candidates: Vec<ImportCandidate>,
    pub skipped: Vec<SkippedEntry>,
    pub scanned_paths: Vec<PathBuf>,
    pub warnings: Vec<String>,
}

/// Expands a leading `~` or `~/` to the user's home directory, mirroring `form::user_path`.
pub fn expand_tilde(raw: &str) -> Option<PathBuf> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    let home = || dirs::home_dir().filter(|h| !h.as_os_str().is_empty());
    let expanded = match s.strip_prefix('~') {
        Some("") => home(),
        Some(rest) if rest.starts_with('/') || rest.starts_with('\\') => {
            home().map(|h| h.join(&rest[1..]))
        }
        _ => None,
    };
    Some(expanded.unwrap_or_else(|| PathBuf::from(s)))
}

/// Maps free-form environment labels (`prod`, `production`, `staging`, `test`, ...) to `EnvTag`.
pub fn infer_env_tag(raw: &str) -> EnvTag {
    let lower = raw.trim().to_ascii_lowercase();
    if lower.contains("prod") {
        EnvTag::Prod
    } else if lower.contains("stag") || lower == "test" || lower == "qa" || lower == "uat" {
        EnvTag::Staging
    } else {
        EnvTag::Local
    }
}

/// Maps common external client engine/driver identifiers to Manta's supported `EngineKind`.
pub fn map_supported_engine(raw: &str) -> Option<EngineKind> {
    let lower = raw.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return None;
    }
    if lower.contains("mariadb") {
        Some(EngineKind::MariaDb)
    } else if lower.contains("mysql") {
        Some(EngineKind::MySql)
    } else if lower.contains("postgres")
        || lower == "pg"
        || lower == "pgsql"
        || lower == "cockroach"
    {
        Some(EngineKind::Postgres)
    } else if lower.contains("sqlite") {
        Some(EngineKind::Sqlite)
    } else {
        None
    }
}

/// True when a SQLite path refers to an in-memory database rather than a file.
pub fn is_sqlite_memory(path: &str) -> bool {
    let lower = path.trim().to_ascii_lowercase();
    lower.is_empty()
        || lower == ":memory:"
        || lower.contains("mode=memory")
        || lower == "file::memory:"
}

/// Appends a standardized warning when an external client had an mTLS client certificate
/// configured (Manta requires selecting both cert and key in Edit to enable mTLS).
pub fn push_mtls_warning(warnings: &mut Vec<String>, conn_name: &str) {
    warnings.push(trf!("{name}: TLS client certificate skipped — select the client certificate and key in Edit to enable mTLS", name = conn_name));
}

/// Non-empty trimmed string helper.
pub fn non_empty_trimmed(raw: &str) -> Option<String> {
    let t = raw.trim();
    (!t.is_empty()).then(|| t.to_string())
}

/// Normalizes a group name string.
pub fn clean_group(raw: Option<&str>) -> Option<String> {
    raw.and_then(normalize_group)
}

fn env_rank(tag: EnvTag) -> u8 {
    match tag {
        EnvTag::Local => 0,
        EnvTag::Staging => 1,
        EnvTag::Prod => 2,
    }
}

/// Deduplicates candidates sharing the same [`ConnectionFingerprint`], merging source labels
/// and keeping the richest credentials / environment classification deterministically.
pub fn deduplicate_candidates(candidates: Vec<ImportCandidate>) -> Vec<ImportCandidate> {
    let mut out: Vec<ImportCandidate> = Vec::with_capacity(candidates.len());
    let mut index_by_fp: HashMap<ConnectionFingerprint, usize> = HashMap::new();

    for cand in candidates {
        let fp = fingerprint(&cand.config);
        if let Some(&idx) = index_by_fp.get(&fp) {
            let existing = &mut out[idx];
            // Merge source label if distinct.
            if !cand.source_label.is_empty()
                && !existing
                    .source_label
                    .split(", ")
                    .any(|s| s == cand.source_label)
            {
                if existing.source_label.is_empty() {
                    existing.source_label = cand.source_label;
                } else {
                    existing.source_label.push_str(", ");
                    existing.source_label.push_str(&cand.source_label);
                }
            }
            // Prefer candidate with a password over one without.
            if existing.secrets.password.is_none() && cand.secrets.password.is_some() {
                existing.secrets.password = cand.secrets.password;
                existing.needs_password = false;
            }
            if existing.secrets.ssh_password.is_none() && cand.secrets.ssh_password.is_some() {
                existing.secrets.ssh_password = cand.secrets.ssh_password;
            }
            if existing.secrets.ssh_passphrase.is_none() && cand.secrets.ssh_passphrase.is_some() {
                existing.secrets.ssh_passphrase = cand.secrets.ssh_passphrase;
            }
            // Prefer higher-severity environment tag (Prod > Staging > Local).
            if env_rank(cand.config.env_tag) > env_rank(existing.config.env_tag) {
                existing.config.env_tag = cand.config.env_tag;
            }
            // Fill missing optional metadata.
            if existing.config.group.is_none() {
                existing.config.group = cand.config.group;
            }
            if existing.config.project_repo_path.is_none() {
                existing.config.project_repo_path = cand.config.project_repo_path;
            }
            if !existing.config.tls.enabled && cand.config.tls.enabled {
                existing.config.tls = cand.config.tls;
            }
            if existing.config.ssh.is_none() && cand.config.ssh.is_some() {
                existing.config.ssh = cand.config.ssh;
            }
        } else {
            index_by_fp.insert(fp, out.len());
            out.push(cand);
        }
    }

    // Disambiguate duplicate names cleanly.
    let mut name_counts: HashMap<String, usize> = HashMap::new();
    for c in &out {
        *name_counts.entry(c.config.name.clone()).or_insert(0) += 1;
    }
    let mut seen_names: HashMap<String, usize> = HashMap::new();
    for c in &mut out {
        if name_counts.get(&c.config.name).copied().unwrap_or(0) > 1 {
            let n = seen_names.entry(c.config.name.clone()).or_insert(0);
            *n += 1;
            if *n > 1 {
                c.config.name = format!("{} ({n})", c.config.name);
            }
        }
    }

    out
}

/// Marks `already_exists = true` on any candidate matching an existing saved connection's
/// [`ConnectionFingerprint`].
pub fn mark_existing(candidates: &mut [ImportCandidate], existing: &[ConnectionConfig]) {
    let existing_fps: HashSet<ConnectionFingerprint> = existing.iter().map(fingerprint).collect();
    for cand in candidates {
        cand.already_exists = existing_fps.contains(&fingerprint(&cand.config));
        if is_file_engine(cand.config.engine) {
            cand.needs_password = false;
        }
    }
}

/// Scans standard OS locations for `client`, deduplicating across discovered files and marking
/// matches against `existing`.
pub fn scan_client_default_paths(
    client: ClientKind,
    existing: &[ConnectionConfig],
) -> ScanReport {
    let mut combined = ScanReport::default();
    for path in client.default_paths() {
        if !path.is_file() {
            continue;
        }
        combined.scanned_paths.push(path.clone());
        match import_from_file(client, &path, existing) {
            Ok(mut rep) => {
                combined.candidates.append(&mut rep.candidates);
                combined.skipped.append(&mut rep.skipped);
                combined.warnings.append(&mut rep.warnings);
            }
            Err(err) => {
                combined
                    .warnings
                    .push(format!("{}: {err}", path.display()));
            }
        }
    }
    combined.candidates = deduplicate_candidates(combined.candidates);
    mark_existing(&mut combined.candidates, existing);
    combined
}

/// Parses a specific file using `client`'s parser, deduplicating and marking existing matches.
pub fn import_from_file(
    client: ClientKind,
    path: &Path,
    existing: &[ConnectionConfig],
) -> Result<ScanReport, String> {
    let mut report = match client {
        ClientKind::TablePlus => tableplus::parse_file(path)?,
        ClientKind::DBeaver => dbeaver::parse_file(path)?,
        ClientKind::DataGrip => datagrip::parse_file(path)?,
        ClientKind::SequelAce => sequel_ace::parse_file(path)?,
        ClientKind::Beekeeper => beekeeper::parse_file(path)?,
        ClientKind::Navicat => navicat::parse_file(path)?,
    };
    if !report.scanned_paths.contains(&path.to_path_buf()) {
        report.scanned_paths.push(path.to_path_buf());
    }
    report.candidates = deduplicate_candidates(report.candidates);
    mark_existing(&mut report.candidates, existing);
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dedup_merges_sources_and_keeps_password_and_prod_env() {
        let mut c1 = ConnectionConfig::new("app", EngineKind::Postgres, EnvTag::Local);
        c1.host = Some("localhost".into());
        c1.port = Some(5432);
        c1.default_database = Some("mydb".into());

        let mut c2 = ConnectionConfig::new("app", EngineKind::Postgres, EnvTag::Prod);
        c2.host = Some("127.0.0.1".into());
        c2.port = None;
        c2.default_database = Some("mydb".into());

        let merged = deduplicate_candidates(vec![
            ImportCandidate {
                config: c1,
                secrets: ResolvedSecrets::default(),
                source_label: ".env".into(),
                needs_password: true,
                already_exists: false,
            },
            ImportCandidate {
                config: c2,
                secrets: ResolvedSecrets {
                    password: Some("pw".into()),
                    ..Default::default()
                },
                source_label: "docker-compose.yml".into(),
                needs_password: false,
                already_exists: false,
            },
        ]);
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].source_label, ".env, docker-compose.yml");
        assert_eq!(merged[0].secrets.password.as_deref(), Some("pw"));
        assert!(!merged[0].needs_password);
        assert_eq!(merged[0].config.env_tag, EnvTag::Prod);
    }

    #[test]
    fn mark_existing_flags_matching_connection() {
        let mut saved = ConnectionConfig::new("Existing", EngineKind::Postgres, EnvTag::Local);
        saved.host = Some("127.0.0.1".into());
        saved.port = Some(5432);
        saved.default_database = Some("shop".into());

        let mut cand_cfg = ConnectionConfig::new("Imported", EngineKind::Postgres, EnvTag::Local);
        cand_cfg.host = Some("localhost".into());
        cand_cfg.default_database = Some("shop".into());

        let mut cands = vec![ImportCandidate {
            config: cand_cfg,
            secrets: ResolvedSecrets::default(),
            source_label: "TablePlus".into(),
            needs_password: true,
            already_exists: false,
        }];
        mark_existing(&mut cands, &[saved]);
        assert!(cands[0].already_exists);
    }
}
