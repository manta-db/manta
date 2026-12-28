//! Sequel Ace (and legacy Sequel Pro) importer (`Favorites.plist`).

use crate::i18n::tr;
use crate::trf;
use std::path::{Path, PathBuf};

use manta_core::connection::{ConnectionConfig, EngineKind, EnvTag, ResolvedSecrets, SshConfig, TlsConfig};

use super::plist::{PlistValue, parse_plist};
use super::{
    ImportCandidate, ScanReport, SkippedEntry, clean_group, expand_tilde, non_empty_trimmed,
    push_mtls_warning,
};
use crate::form::default_port;

pub fn default_paths() -> Vec<PathBuf> {
    #[cfg(target_os = "macos")]
    if let Some(home) = dirs::home_dir() {
        return vec![
            home.join(
                "Library/Containers/com.sequel-ace.sequel-ace/Data/Library/Application Support/Sequel Ace/Data/Favorites.plist",
            ),
            home.join("Library/Application Support/Sequel Pro/Data/Favorites.plist"),
        ];
    }
    Vec::new()
}

pub fn parse_file(path: &Path) -> Result<ScanReport, String> {
    let bytes = std::fs::read(path).map_err(|e| trf!("cannot read file: {err}", err = e))?;
    parse_bytes(&bytes)
}

pub fn parse_bytes(bytes: &[u8]) -> Result<ScanReport, String> {
    let plist = parse_plist(bytes)?;
    let mut report = ScanReport::default();

    let children = plist
        .get("Favorites Root")
        .and_then(|r| r.get("Children"))
        .and_then(PlistValue::as_array)
        .or_else(|| plist.get("Children").and_then(PlistValue::as_array))
        .or_else(|| plist.as_array())
        .ok_or_else(|| tr("Sequel Ace Favorites.plist missing 'Favorites Root' / 'Children'").to_string())?;

    let mut folder_stack: Vec<String> = Vec::new();
    walk_nodes(children, &mut folder_stack, &mut report);
    Ok(report)
}

fn walk_nodes(nodes: &[PlistValue], folders: &mut Vec<String>, report: &mut ScanReport) {
    for node in nodes {
        if let Some(sub) = node.get("Children").and_then(PlistValue::as_array) {
            let folder_name = node
                .get("Name")
                .or_else(|| node.get("name"))
                .and_then(PlistValue::as_str_lossy)
                .and_then(|s| non_empty_trimmed(&s));
            if let Some(f) = folder_name {
                folders.push(f);
                walk_nodes(sub, folders, report);
                folders.pop();
            } else {
                walk_nodes(sub, folders, report);
            }
            continue;
        }

        let name = node
            .get("name")
            .or_else(|| node.get("Name"))
            .and_then(PlistValue::as_str_lossy)
            .and_then(|s| non_empty_trimmed(&s))
            .unwrap_or_else(|| "Unnamed Sequel Ace connection".into());

        // Sequel Ace connection type: 0 = TCP/IP, 1 = Socket, 2 = SSH
        let conn_type = node
            .get("type")
            .and_then(|v| match v {
                PlistValue::Integer(n) => Some(*n),
                PlistValue::String(s) => s.trim().parse::<i64>().ok(),
                _ => None,
            })
            .unwrap_or(0);
        if conn_type == 1 {
            report.skipped.push(SkippedEntry {
                name,
                reason: tr("Unix socket connections are not supported").into(),
            });
            continue;
        }

        let Some(host) = node
            .get("host")
            .and_then(PlistValue::as_str_lossy)
            .and_then(|s| non_empty_trimmed(&s))
        else {
            report.skipped.push(SkippedEntry {
                name,
                reason: tr("Missing server host").into(),
            });
            continue;
        };

        let mut cfg = ConnectionConfig::new(name.clone(), EngineKind::MySql, EnvTag::Local);
        cfg.host = Some(host);
        cfg.port = node
            .get("port")
            .and_then(PlistValue::as_u16_lossy)
            .or_else(|| default_port(EngineKind::MySql));
        cfg.username = node
            .get("user")
            .and_then(PlistValue::as_str_lossy)
            .and_then(|s| non_empty_trimmed(&s));
        cfg.default_database = node
            .get("database")
            .and_then(PlistValue::as_str_lossy)
            .and_then(|s| non_empty_trimmed(&s));
        if !folders.is_empty() {
            cfg.group = clean_group(Some(&folders.join(" / ")));
        }

        let use_ssl = node
            .get("useSSL")
            .and_then(PlistValue::as_bool_lossy)
            .unwrap_or(false);
        if use_ssl {
            let ca_enabled = node
                .get("sslCACertFileLocationEnabled")
                .and_then(PlistValue::as_bool_lossy)
                .unwrap_or(false);
            let ca_path = if ca_enabled {
                node.get("sslCACertFileLocation")
                    .and_then(PlistValue::as_str_lossy)
                    .and_then(|s| expand_tilde(&s))
            } else {
                None
            };
            let client_cert_enabled = node
                .get("sslCertificateFileLocationEnabled")
                .and_then(PlistValue::as_bool_lossy)
                .unwrap_or(false);
            if client_cert_enabled
                && node
                    .get("sslCertificateFileLocation")
                    .and_then(PlistValue::as_str_lossy)
                    .and_then(|s| non_empty_trimmed(&s))
                    .is_some()
            {
                push_mtls_warning(&mut report.warnings, &name);
            }
            cfg.tls = TlsConfig {
                enabled: true,
                ca_cert_path: ca_path,
                ..TlsConfig::default()
            };
        }

        if conn_type == 2
            && let Some(ssh_host) = node
                .get("sshHost")
                .and_then(PlistValue::as_str_lossy)
                .and_then(|s| non_empty_trimmed(&s))
        {
            let ssh_port = node
                .get("sshPort")
                .and_then(PlistValue::as_u16_lossy)
                .unwrap_or(22);
            let ssh_user = node
                .get("sshUser")
                .and_then(PlistValue::as_str_lossy)
                .and_then(|s| non_empty_trimmed(&s))
                .unwrap_or_default();
            let key_enabled = node
                .get("sshKeyLocationEnabled")
                .and_then(PlistValue::as_bool_lossy)
                .unwrap_or(false);
            let ssh_key = if key_enabled {
                node.get("sshKeyLocation")
                    .and_then(PlistValue::as_str_lossy)
                    .and_then(|s| expand_tilde(&s))
            } else {
                None
            };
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
            source_label: "Sequel Ace".into(),
            needs_password: true,
            already_exists: false,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_sequel_ace_nested_folders_ssl_enabled_flags_and_skips_socket() {
        let xml = br#"<?xml version="1.0" encoding="UTF-8"?>
        <plist version="1.0"><dict>
            <key>Favorites Root</key>
            <dict>
                <key>Children</key>
                <array>
                    <dict>
                        <key>Name</key><string>Client A</string>
                        <key>Children</key>
                        <array>
                            <dict>
                                <key>name</key><string>Orders MySQL</string>
                                <key>host</key><string>10.0.0.5</string>
                                <key>port</key><integer>3306</integer>
                                <key>user</key><string>admin</string>
                                <key>database</key><string>orders</string>
                                <key>type</key><integer>2</integer>
                                <key>sshHost</key><string>jump.clienta</string>
                                <key>sshPort</key><integer>22</integer>
                                <key>sshUser</key><string>ops</string>
                                <key>sshKeyLocationEnabled</key><integer>1</integer>
                                <key>sshKeyLocation</key><string>~/.ssh/clienta</string>
                                <key>useSSL</key><integer>1</integer>
                                <key>sslCACertFileLocationEnabled</key><integer>0</integer>
                                <key>sslCACertFileLocation</key><string>/stale/ca.pem</string>
                                <key>sslCertificateFileLocationEnabled</key><integer>1</integer>
                                <key>sslCertificateFileLocation</key><string>/certs/client.pem</string>
                            </dict>
                            <dict>
                                <key>name</key><string>Local Socket</string>
                                <key>type</key><integer>1</integer>
                            </dict>
                        </array>
                    </dict>
                </array>
            </dict>
        </dict></plist>"#;

        let report = parse_bytes(xml).unwrap();
        assert_eq!(report.candidates.len(), 1);
        assert_eq!(report.skipped.len(), 1);
        assert_eq!(report.warnings.len(), 1);
        let c = &report.candidates[0];
        assert_eq!(c.config.group.as_deref(), Some("Client A"));
        assert!(c.config.tls.enabled);
        assert!(
            c.config.tls.ca_cert_path.is_none(),
            "CA cert disabled flag must be respected"
        );
        assert!(c.config.tls.client_cert_path.is_none());
        assert_eq!(c.config.ssh.as_ref().unwrap().host, "jump.clienta");
    }
}
