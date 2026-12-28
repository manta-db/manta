//! TablePlus importer (`Connections.plist` + optional sibling `ConnectionGroups.plist`).

use crate::i18n::tr;
use crate::trf;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

use manta_core::connection::{ConnectionConfig, EngineKind, ResolvedSecrets, SshConfig, TlsConfig};

use super::plist::{PlistValue, parse_plist};
use super::{
    ImportCandidate, ScanReport, SkippedEntry, clean_group, expand_tilde, infer_env_tag,
    is_sqlite_memory, map_supported_engine, non_empty_trimmed,
};
use crate::form::default_port;

pub fn default_paths() -> Vec<PathBuf> {
    let mut paths = Vec::new();
    #[cfg(target_os = "macos")]
    if let Some(home) = dirs::home_dir() {
        paths.push(
            home.join("Library/Application Support/com.tinyapp.TablePlus/Data/Connections.plist"),
        );
        paths.push(
            home.join(
                "Library/Application Support/com.tinyapp.TablePlus-setapp/Data/Connections.plist",
            ),
        );
    }
    #[cfg(target_os = "linux")]
    {
        if let Some(data) = dirs::data_dir() {
            paths.push(data.join("tableplus/config/Connections.plist"));
        }
        if let Some(cfg) = dirs::config_dir() {
            paths.push(cfg.join("tableplus/Connections.plist"));
        }
    }
    #[cfg(target_os = "windows")]
    if let Some(cfg) = dirs::config_dir() {
        paths.push(cfg.join("TablePlus/Data/Connections.plist"));
    }
    paths
}

pub fn parse_file(path: &Path) -> Result<ScanReport, String> {
    let bytes = std::fs::read(path).map_err(|e| trf!("cannot read file: {err}", err = e))?;
    let groups = path
        .parent()
        .map(|dir| dir.join("ConnectionGroups.plist"))
        .filter(|p| p.is_file())
        .and_then(|p| std::fs::read(&p).ok())
        .map(|b| parse_groups_bytes(&b))
        .unwrap_or_default();
    parse_bytes(&bytes, &groups)
}

pub fn parse_groups_bytes(bytes: &[u8]) -> HashMap<String, String> {
    let Ok(val) = parse_plist(bytes) else {
        return HashMap::new();
    };
    let Some(items) = val.as_array() else {
        return HashMap::new();
    };
    let mut map = HashMap::new();
    for item in items {
        let Some(id) = item.get("ID").and_then(PlistValue::as_str_lossy) else {
            continue;
        };
        let Some(name) = item
            .get("Name")
            .and_then(PlistValue::as_str_lossy)
            .and_then(|s| non_empty_trimmed(&s))
        else {
            continue;
        };
        map.insert(id, name);
    }
    map
}

pub fn parse_bytes(
    bytes: &[u8],
    groups: &HashMap<String, String>,
) -> Result<ScanReport, String> {
    let plist = parse_plist(bytes)?;
    let entries = plist
        .as_array()
        .ok_or_else(|| tr("TablePlus Connections.plist must contain a top-level array").to_string())?;

    let mut report = ScanReport::default();

    for entry in entries {
        let name = entry
            .get("ConnectionName")
            .and_then(PlistValue::as_str_lossy)
            .and_then(|s| non_empty_trimmed(&s))
            .unwrap_or_else(|| "Unnamed TablePlus connection".into());
        let driver = entry
            .get("Driver")
            .and_then(PlistValue::as_str_lossy)
            .unwrap_or_default();
        let Some(engine) = map_supported_engine(&driver) else {
            report.skipped.push(SkippedEntry {
                name,
                reason: trf!("Unsupported engine ({engine})", engine = if driver.is_empty() { tr("unknown") } else { &driver }),
            });
            continue;
        };

        let env_raw = entry
            .get("Enviroment")
            .or_else(|| entry.get("Environment"))
            .and_then(PlistValue::as_str_lossy)
            .unwrap_or_default();
        let env_tag = infer_env_tag(&env_raw);

        let group = entry
            .get("GroupID")
            .and_then(PlistValue::as_str_lossy)
            .and_then(|gid| groups.get(&gid).cloned())
            .as_deref()
            .and_then(|g| clean_group(Some(g)));

        let mut cfg = ConnectionConfig::new(name.clone(), engine, env_tag);
        cfg.group = group;

        if engine == EngineKind::Sqlite {
            let raw_path = entry
                .get("DatabasePath")
                .or_else(|| entry.get("DatabaseName"))
                .or_else(|| entry.get("ServerAddress"))
                .and_then(PlistValue::as_str_lossy)
                .unwrap_or_default();
            if is_sqlite_memory(&raw_path) {
                report.skipped.push(SkippedEntry {
                    name,
                    reason: tr("SQLite connection has no file path").into(),
                });
                continue;
            }
            cfg.file_path = expand_tilde(&raw_path);
            report.candidates.push(ImportCandidate {
                config: cfg,
                secrets: ResolvedSecrets::default(),
                source_label: "TablePlus".into(),
                needs_password: false,
                already_exists: false,
            });
            continue;
        }

        let Some(host) = entry
            .get("ServerAddress")
            .and_then(PlistValue::as_str_lossy)
            .and_then(|s| non_empty_trimmed(&s))
        else {
            report.skipped.push(SkippedEntry {
                name,
                reason: tr("Missing server host (socket-only connections are not supported)").into(),
            });
            continue;
        };

        cfg.host = Some(host);
        cfg.port = entry
            .get("ServerPort")
            .and_then(PlistValue::as_u16_lossy)
            .or_else(|| default_port(engine));
        cfg.username = entry
            .get("DatabaseUser")
            .and_then(PlistValue::as_str_lossy)
            .and_then(|s| non_empty_trimmed(&s));
        cfg.default_database = entry
            .get("DatabaseName")
            .and_then(PlistValue::as_str_lossy)
            .and_then(|s| non_empty_trimmed(&s));

        let use_tls = entry
            .get("UseTLS")
            .and_then(PlistValue::as_bool_lossy)
            .unwrap_or(false);
        let tls_key_name = entry
            .get("TlsKeyName")
            .and_then(PlistValue::as_str_lossy)
            .unwrap_or_default();
        let tls_key_enabled = !matches!(
            tls_key_name.trim().to_ascii_lowercase().as_str(),
            "" | "disabled" | "none" | "false" | "0"
        );
        if use_tls || tls_key_enabled {
            cfg.tls = TlsConfig {
                enabled: true,
                ..TlsConfig::default()
            };
        }

        let over_ssh = entry
            .get("OverSSH")
            .and_then(PlistValue::as_bool_lossy)
            .unwrap_or(false);
        if over_ssh
            && let Some(ssh_host) = entry
                .get("SSHServer")
                .and_then(PlistValue::as_str_lossy)
                .and_then(|s| non_empty_trimmed(&s))
        {
            let ssh_port = entry
                .get("SSHPort")
                .and_then(PlistValue::as_u16_lossy)
                .unwrap_or(22);
            let ssh_user = entry
                .get("SSHUser")
                .and_then(PlistValue::as_str_lossy)
                .and_then(|s| non_empty_trimmed(&s))
                .unwrap_or_default();
            let ssh_key = entry
                .get("SSHKeyFile")
                .and_then(PlistValue::as_str_lossy)
                .and_then(|s| expand_tilde(&s));
            cfg.ssh = Some(SshConfig {
                host: ssh_host,
                port: ssh_port,
                username: ssh_user,
                private_key_path: ssh_key,
                secret_ref: None,
                ..Default::default()
            });
        }

        report.candidates.push(ImportCandidate {
            config: cfg,
            secrets: ResolvedSecrets::default(),
            source_label: "TablePlus".into(),
            needs_password: true,
            already_exists: false,
        });
    }

    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use manta_core::connection::EnvTag;

    #[test]
    fn parses_tableplus_connections_groups_ssh_tls_sqlite_and_skips_redis() {
        let groups_xml = br#"<?xml version="1.0" encoding="UTF-8"?>
        <plist version="1.0"><array>
            <dict><key>ID</key><string>grp-1</string><key>Name</key><string>Payments</string></dict>
        </array></plist>"#;
        let groups = parse_groups_bytes(groups_xml);

        let conns_xml = br#"<?xml version="1.0" encoding="UTF-8"?>
        <plist version="1.0"><array>
            <dict>
                <key>ConnectionName</key><string>Billing Prod</string>
                <key>Driver</key><string>PostgreSQL</string>
                <key>ServerAddress</key><string>db.prod.internal</string>
                <key>ServerPort</key><string>5433</string>
                <key>DatabaseUser</key><string>app</string>
                <key>DatabaseName</key><string>billing</string>
                <key>Enviroment</key><string>production</string>
                <key>GroupID</key><string>grp-1</string>
                <key>TlsKeyName</key><string>preferred</string>
                <key>OverSSH</key><integer>1</integer>
                <key>SSHServer</key><string>bastion.prod</string>
                <key>SSHPort</key><integer>2222</integer>
                <key>SSHUser</key><string>ops</string>
                <key>SSHKeyFile</key><string>~/.ssh/id_ed25519</string>
            </dict>
            <dict>
                <key>ConnectionName</key><string>Local SQLite</string>
                <key>Driver</key><string>SQLite</string>
                <key>DatabasePath</key><string>/tmp/dev.sqlite</string>
                <key>TlsKeyName</key><string>disabled</string>
            </dict>
            <dict>
                <key>ConnectionName</key><string>Cache</string>
                <key>Driver</key><string>Redis</string>
                <key>ServerAddress</key><string>127.0.0.1</string>
            </dict>
        </array></plist>"#;

        let report = parse_bytes(conns_xml, &groups).unwrap();
        assert_eq!(report.candidates.len(), 2);
        assert_eq!(report.skipped.len(), 1);
        assert_eq!(report.skipped[0].name, "Cache");

        let pg = &report.candidates[0];
        assert_eq!(pg.config.engine, EngineKind::Postgres);
        assert_eq!(pg.config.env_tag, EnvTag::Prod);
        assert_eq!(pg.config.group.as_deref(), Some("Payments"));
        assert_eq!(pg.config.port, Some(5433));
        assert!(pg.config.tls.enabled);
        assert!(pg.needs_password);
        let ssh = pg.config.ssh.as_ref().unwrap();
        assert_eq!(ssh.host, "bastion.prod");
        assert_eq!(ssh.port, 2222);
        assert!(ssh.private_key_path.as_ref().is_some_and(|p| !p.starts_with("~")));

        let sq = &report.candidates[1];
        assert_eq!(sq.config.engine, EngineKind::Sqlite);
        assert_eq!(sq.config.file_path, Some(PathBuf::from("/tmp/dev.sqlite")));
        assert!(!sq.needs_password);
    }
}
