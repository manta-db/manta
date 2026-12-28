//! Navicat `.ncx` XML export importer.

use crate::i18n::tr;
use crate::trf;
use std::path::Path;

use manta_core::connection::{ConnectionConfig, EngineKind, EnvTag, ResolvedSecrets, SshConfig, TlsConfig};

use super::xml::{XmlNode, parse_xml};
use super::{
    ImportCandidate, ScanReport, SkippedEntry, expand_tilde, is_sqlite_memory,
    map_supported_engine, non_empty_trimmed, push_mtls_warning,
};
use crate::form::default_port;

pub fn parse_file(path: &Path) -> Result<ScanReport, String> {
    let text = std::fs::read_to_string(path).map_err(|e| trf!("cannot read file: {err}", err = e))?;
    parse_str(&text)
}

fn collect_connections<'a>(node: &'a XmlNode, out: &mut Vec<&'a XmlNode>) {
    if node.tag.eq_ignore_ascii_case("Connection") {
        out.push(node);
    }
    for child in &node.children {
        collect_connections(child, out);
    }
}

fn is_truthy(val: Option<&str>) -> bool {
    matches!(
        val.map(|s| s.trim().to_ascii_lowercase()).as_deref(),
        Some("true" | "1" | "yes")
    )
}

pub fn parse_str(xml: &str) -> Result<ScanReport, String> {
    let root = parse_xml(xml)?;
    let mut nodes = Vec::new();
    collect_connections(&root, &mut nodes);

    let mut report = ScanReport::default();

    for node in nodes {
        let name = node
            .attr("ConnectionName")
            .and_then(non_empty_trimmed)
            .unwrap_or_else(|| "Unnamed Navicat connection".into());
        let conn_type = node.attr("ConnType").unwrap_or_default();
        let Some(engine) = map_supported_engine(conn_type) else {
            report.skipped.push(SkippedEntry {
                name,
                reason: trf!("Unsupported engine ({engine})", engine = if conn_type.is_empty() { tr("unknown") } else { conn_type }),
            });
            continue;
        };

        let mut cfg = ConnectionConfig::new(name.clone(), engine, EnvTag::Local);

        if engine == EngineKind::Sqlite {
            let raw_path = node
                .attr("DatabaseFileName")
                .or_else(|| node.attr("Database"))
                .unwrap_or_default();
            if is_sqlite_memory(raw_path) {
                report.skipped.push(SkippedEntry {
                    name,
                    reason: tr("SQLite connection has no file path").into(),
                });
                continue;
            }
            cfg.file_path = expand_tilde(raw_path);
            report.candidates.push(ImportCandidate {
                config: cfg,
                secrets: ResolvedSecrets::default(),
                source_label: "Navicat".into(),
                needs_password: false,
                already_exists: false,
            });
            continue;
        }

        let Some(host) = node.attr("Host").and_then(non_empty_trimmed) else {
            report.skipped.push(SkippedEntry {
                name,
                reason: tr("Missing server host").into(),
            });
            continue;
        };
        cfg.host = Some(host);
        cfg.port = node
            .attr("Port")
            .and_then(|p| p.trim().parse::<u16>().ok())
            .filter(|p| *p != 0)
            .or_else(|| default_port(engine));
        cfg.username = node.attr("UserName").and_then(non_empty_trimmed);
        cfg.default_database = node.attr("Database").and_then(non_empty_trimmed);

        if is_truthy(node.attr("SSL")) {
            let ca = node.attr("SSL_CA").and_then(expand_tilde);
            if node.attr("SSL_Cert").and_then(non_empty_trimmed).is_some() {
                push_mtls_warning(&mut report.warnings, &name);
            }
            cfg.tls = TlsConfig {
                enabled: true,
                ca_cert_path: ca,
                ..TlsConfig::default()
            };
        }

        if is_truthy(node.attr("SSH"))
            && let Some(ssh_host) = node.attr("SSH_Host").and_then(non_empty_trimmed)
        {
            let ssh_port = node
                .attr("SSH_Port")
                .and_then(|p| p.trim().parse::<u16>().ok())
                .filter(|p| *p != 0)
                .unwrap_or(22);
            let ssh_user = node
                .attr("SSH_UserName")
                .and_then(non_empty_trimmed)
                .unwrap_or_default();
            let ssh_key = node.attr("SSH_PublicKey").and_then(expand_tilde);
            cfg.ssh = Some(SshConfig {
                host: ssh_host,
                port: ssh_port,
                username: ssh_user,
                private_key_path: ssh_key,
                secret_ref: None,
                ..Default::default()
            });
        }

        // Navicat `.ncx` encrypts `Password`; never attempt to decrypt foreign app ciphers.
        report.candidates.push(ImportCandidate {
            config: cfg,
            secrets: ResolvedSecrets::default(),
            source_label: "Navicat".into(),
            needs_password: true,
            already_exists: false,
        });
    }

    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_navicat_ncx_ignores_encrypted_password_and_warns_on_mtls() {
        let ncx = r#"<?xml version="1.0" encoding="UTF-8"?>
        <Connections Ver="1.1">
            <Connection ConnectionName="Maria Prod" ConnType="MARIADB"
                Host="maria.internal" Port="3307" UserName="svc" Password="DEADBEAF_ENCRYPTED"
                Database="app" SSL="true" SSL_CA="~/certs/ca.pem" SSL_Cert="~/certs/client.pem"
                SSH="true" SSH_Host="bastion" SSH_Port="2222" SSH_UserName="ops" SSH_PublicKey="~/.ssh/id" />
            <Connection ConnectionName="Local SQ" ConnType="SQLITE" DatabaseFileName="/tmp/n.db" />
            <Connection ConnectionName="Oracle" ConnType="ORA" Host="ora.internal" />
        </Connections>"#;

        let report = parse_str(ncx).unwrap();
        assert_eq!(report.candidates.len(), 2);
        assert_eq!(report.skipped.len(), 1);
        assert_eq!(report.warnings.len(), 1);

        let m = &report.candidates[0];
        assert_eq!(m.config.engine, EngineKind::MariaDb);
        assert_eq!(m.config.port, Some(3307));
        assert!(m.secrets.password.is_none());
        assert!(m.needs_password);
        assert!(m.config.tls.enabled);
        assert!(m.config.tls.ca_cert_path.is_some());
        assert!(m.config.tls.client_cert_path.is_none());
        assert_eq!(m.config.ssh.as_ref().unwrap().host, "bastion");

        let sq = &report.candidates[1];
        assert_eq!(sq.config.engine, EngineKind::Sqlite);
        assert!(!sq.needs_password);
    }
}
