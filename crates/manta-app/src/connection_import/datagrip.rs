//! DataGrip & JetBrains IDEs importer (`dataSources.xml` and `.idea/dataSources.xml`).

use crate::i18n::tr;
use crate::trf;
use std::path::{Path, PathBuf};

use manta_core::connection::{ConnectionConfig, EngineKind, EnvTag, ResolvedSecrets, SshConfig, TlsConfig};

use super::xml::{XmlNode, parse_xml};
use super::{
    ImportCandidate, ScanReport, SkippedEntry, clean_group, expand_tilde, is_sqlite_memory,
    map_supported_engine, non_empty_trimmed, push_mtls_warning,
};
use crate::connection_url::parse_connection_url;
use crate::form::default_port;

const JETBRAINS_PREFIXES: &[&str] = &[
    "DataGrip",
    "IntelliJIdea",
    "PyCharm",
    "WebStorm",
    "GoLand",
    "RustRover",
    "PhpStorm",
    "RubyMine",
];

pub fn default_paths() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    #[cfg(target_os = "macos")]
    if let Some(home) = dirs::home_dir() {
        roots.push(home.join("Library/Application Support/JetBrains"));
    }
    if let Some(cfg) = dirs::config_dir() {
        let jb = cfg.join("JetBrains");
        if !roots.contains(&jb) {
            roots.push(jb);
        }
    }

    let mut found = Vec::new();
    for root in roots {
        let Ok(entries) = std::fs::read_dir(&root) else {
            continue;
        };
        let mut dirs_list: Vec<PathBuf> = entries
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| {
                p.is_dir()
                    && p.file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| JETBRAINS_PREFIXES.iter().any(|pre| n.starts_with(pre)))
            })
            .collect();
        // Prefer newest versions first (reverse lexicographical).
        dirs_list.sort();
        dirs_list.reverse();
        for ide_dir in dirs_list {
            let candidate = ide_dir.join("options/dataSources.xml");
            if candidate.is_file() {
                found.push(candidate);
            }
        }
    }
    found
}

pub fn parse_file(path: &Path) -> Result<ScanReport, String> {
    let text = std::fs::read_to_string(path).map_err(|e| trf!("cannot read file: {err}", err = e))?;
    // If opened from `<project>/.idea/dataSources.xml`, infer `$PROJECT_DIR$`.
    let project_dir = path
        .parent()
        .filter(|p| p.file_name().and_then(|n| n.to_str()) == Some(".idea"))
        .and_then(Path::parent);
    parse_str(&text, project_dir)
}

fn expand_jb_vars(raw: &str, project_dir: Option<&Path>) -> String {
    let mut out = raw.to_string();
    if let Some(home) = dirs::home_dir() {
        out = out.replace("$USER_HOME$", &home.to_string_lossy());
    }
    if let Some(proj) = project_dir {
        out = out.replace("$PROJECT_DIR$", &proj.to_string_lossy());
    }
    out
}

fn collect_data_sources<'a>(node: &'a XmlNode, out: &mut Vec<&'a XmlNode>) {
    if node.tag == "data-source" {
        out.push(node);
    }
    for child in &node.children {
        collect_data_sources(child, out);
    }
}

fn is_truthy(val: Option<&str>) -> bool {
    matches!(
        val.map(|s| s.trim().to_ascii_lowercase()).as_deref(),
        Some("true" | "1" | "yes")
    )
}

pub fn parse_str(xml: &str, project_dir: Option<&Path>) -> Result<ScanReport, String> {
    let root = parse_xml(xml)?;
    let mut nodes = Vec::new();
    collect_data_sources(&root, &mut nodes);

    let mut report = ScanReport::default();

    for ds in nodes {
        let name = ds
            .attr_or_child("name")
            .and_then(non_empty_trimmed)
            .unwrap_or_else(|| "Unnamed DataGrip connection".into());
        let jdbc_driver = ds.attr_or_child("jdbc-driver").unwrap_or_default();
        let jdbc_url_raw = ds.attr_or_child("jdbc-url").unwrap_or_default();
        let jdbc_url = expand_jb_vars(jdbc_url_raw, project_dir);

        // Normalize `jdbc:sqlite:file:/path/to/db` (double scheme) before `parse_connection_url`.
        let normalized_url = strip_nested_sqlite_file_scheme(&jdbc_url);
        let parsed = parse_connection_url(&normalized_url).ok();

        let engine = map_supported_engine(jdbc_driver).or_else(|| parsed.as_ref().map(|u| u.engine));
        let Some(engine) = engine else {
            report.skipped.push(SkippedEntry {
                name,
                reason: trf!("Unsupported JDBC driver ({driver})", driver = if jdbc_driver.is_empty() { tr("unknown") } else { jdbc_driver }),
            });
            continue;
        };

        let group = clean_group(ds.attr_or_child("group"));
        let mut cfg = ConnectionConfig::new(name.clone(), engine, EnvTag::Local);
        cfg.group = group;

        if engine == EngineKind::Sqlite {
            let raw_path = parsed
                .as_ref()
                .and_then(|u| u.file_path.clone())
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
                source_label: "DataGrip".into(),
                needs_password: false,
                already_exists: false,
            });
            continue;
        }

        let Some(fill) = parsed else {
            report.skipped.push(SkippedEntry {
                name,
                reason: tr("Could not parse JDBC URL").into(),
            });
            continue;
        };
        let Some(host) = fill.host.and_then(|h| non_empty_trimmed(&h)) else {
            report.skipped.push(SkippedEntry {
                name,
                reason: tr("Missing server host in JDBC URL").into(),
            });
            continue;
        };

        cfg.host = Some(host);
        cfg.port = fill.port.or_else(|| default_port(engine));
        cfg.default_database = fill.database;
        cfg.engine_options = fill.redis_options;
        cfg.username = ds
            .attr_or_child("user-name")
            .and_then(non_empty_trimmed)
            .or(fill.username);

        let mut tls_enabled = fill.tls;
        let mut tls_ca = None;
        if let Some(ssl) = ds.child("ssl-properties") {
            if is_truthy(ssl.attr_or_child("enabled")) {
                tls_enabled = true;
            }
            if let Some(ca) = ssl.attr_or_child("ca-file").and_then(non_empty_trimmed) {
                tls_ca = expand_tilde(&expand_jb_vars(&ca, project_dir));
            }
            if ssl
                .attr_or_child("client-cert-file")
                .and_then(non_empty_trimmed)
                .is_some()
            {
                push_mtls_warning(&mut report.warnings, &name);
            }
        }
        if tls_enabled {
            cfg.tls = TlsConfig {
                enabled: true,
                ca_cert_path: tls_ca,
                ..TlsConfig::default()
            };
        }

        if let Some(ssh) = ds.child("ssh-properties")
            && is_truthy(ssh.attr_or_child("enabled"))
            && let Some(ssh_host) = ssh.attr_or_child("host").and_then(non_empty_trimmed)
        {
            let ssh_port = ssh
                .attr_or_child("port")
                .and_then(|p| p.trim().parse::<u16>().ok())
                .filter(|p| *p != 0)
                .unwrap_or(22);
            let ssh_user = ssh
                .attr_or_child("username")
                .and_then(non_empty_trimmed)
                .unwrap_or_default();
            let ssh_key = ssh
                .attr_or_child("key-file")
                .and_then(non_empty_trimmed)
                .and_then(|k| expand_tilde(&expand_jb_vars(&k, project_dir)));
            cfg.ssh = Some(SshConfig {
                host: ssh_host,
                port: ssh_port,
                username: ssh_user,
                private_key_path: ssh_key,
                secret_ref: None,
                ..Default::default()
            });
        }

        let needs_password = fill.password.is_none();
        report.candidates.push(ImportCandidate {
            config: cfg,
            secrets: ResolvedSecrets {
                password: fill.password,
                ..Default::default()
            },
            source_label: "DataGrip".into(),
            needs_password,
            already_exists: false,
        });
    }

    Ok(report)
}

fn strip_nested_sqlite_file_scheme(url: &str) -> String {
    let trimmed = url.trim();
    let lower = trimmed.to_ascii_lowercase();
    if let Some(rest) = lower.strip_prefix("jdbc:sqlite:file:") {
        let orig_rest = &trimmed[trimmed.len() - rest.len()..];
        return format!("sqlite:{orig_rest}");
    }
    trimmed.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_datagrip_child_elements_ssh_ssl_and_nested_sqlite_file_url() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
        <project version="4">
          <component name="DataSourceManagerImpl">
            <data-source name="Core PG" group="Backend">
              <jdbc-driver>org.postgresql.Driver</jdbc-driver>
              <jdbc-url>jdbc:postgresql://pg.local:5432/core</jdbc-url>
              <user-name>dev</user-name>
              <ssh-properties>
                <enabled>true</enabled>
                <host>bastion.local</host>
                <port>2222</port>
                <username>ubuntu</username>
                <key-file>$USER_HOME$/.ssh/id_ed25519</key-file>
              </ssh-properties>
              <ssl-properties>
                <enabled>true</enabled>
                <client-cert-file>/certs/client.pem</client-cert-file>
              </ssl-properties>
            </data-source>
            <data-source name="App SQLite">
              <jdbc-driver>org.sqlite.JDBC</jdbc-driver>
              <jdbc-url>jdbc:sqlite:file:$PROJECT_DIR$/data/app.db</jdbc-url>
            </data-source>
            <data-source name="Warehouse">
              <jdbc-driver>com.clickhouse.jdbc.ClickHouseDriver</jdbc-driver>
              <jdbc-url>jdbc:clickhouse://ch:8123/default</jdbc-url>
            </data-source>
            <data-source name="Legacy Oracle">
              <jdbc-driver>oracle.jdbc.OracleDriver</jdbc-driver>
              <jdbc-url>jdbc:oracle://ora:1521/orcl</jdbc-url>
            </data-source>
          </component>
        </project>"#;

        let report = parse_str(xml, Some(Path::new("/work/proj"))).unwrap();
        assert_eq!(report.candidates.len(), 3);
        assert_eq!(report.candidates[2].config.engine, EngineKind::ClickHouse);
        assert_eq!(report.skipped.len(), 1);
        assert_eq!(report.warnings.len(), 1, "mTLS client cert should emit warning");

        let pg = &report.candidates[0];
        assert_eq!(pg.config.group.as_deref(), Some("Backend"));
        assert!(pg.config.tls.enabled);
        assert!(pg.config.tls.client_cert_path.is_none());
        let ssh = pg.config.ssh.as_ref().unwrap();
        assert_eq!(ssh.host, "bastion.local");
        assert_eq!(ssh.port, 2222);

        let sq = &report.candidates[1];
        assert_eq!(sq.config.engine, EngineKind::Sqlite);
        assert_eq!(
            sq.config.file_path,
            Some(PathBuf::from("/work/proj/data/app.db"))
        );
        assert!(!sq.needs_password);
    }

    #[test]
    fn a_redis_cluster_url_stays_a_cluster() {
        let xml = r#"<project><component name="DataSourceManagerImpl">
            <data-source name="Cache">
              <jdbc-driver>jdbc.RedisDriver</jdbc-driver>
              <jdbc-url>jdbc:redis://h1:6379/0?topology=cluster&amp;nodes=h2:6379</jdbc-url>
            </data-source>
        </component></project>"#;
        let report = parse_str(xml, None).unwrap();
        assert_eq!(
            report.candidates[0].config.engine_options,
            serde_json::from_str(
                r#"{"kind":"redis","topology":"cluster","extra_nodes":["h2:6379"]}"#
            )
            .unwrap()
        );
    }
}
