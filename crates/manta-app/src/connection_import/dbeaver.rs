//! DBeaver importer (`data-sources.json` workspace or exported JSON).

use std::path::{Path, PathBuf};

use manta_core::connection::{ConnectionConfig, EngineKind, ResolvedSecrets, SshConfig, TlsConfig};
use serde_json::Value;

use super::{
    ImportCandidate, ScanReport, SkippedEntry, clean_group, expand_tilde, infer_env_tag,
    is_sqlite_memory, map_supported_engine, non_empty_trimmed,
};
use crate::connection_url::parse_connection_url;
use crate::form::default_port;

pub fn default_paths() -> Vec<PathBuf> {
    let mut paths = Vec::new();
    #[cfg(target_os = "macos")]
    if let Some(home) = dirs::home_dir() {
        paths.push(
            home.join("Library/DBeaverData/workspace6/General/.dbeaver/data-sources.json"),
        );
    }
    #[cfg(target_os = "linux")]
    if let Some(data) = dirs::data_dir() {
        paths.push(data.join("DBeaverData/workspace6/General/.dbeaver/data-sources.json"));
    }
    #[cfg(target_os = "windows")]
    if let Some(cfg) = dirs::config_dir() {
        paths.push(cfg.join("DBeaverData/workspace6/General/.dbeaver/data-sources.json"));
    }
    paths
}

pub fn parse_file(path: &Path) -> Result<ScanReport, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("cannot read file: {e}"))?;
    parse_bytes(&bytes)
}

fn json_str<'a>(val: &'a Value, key: &str) -> Option<&'a str> {
    val.get(key).and_then(Value::as_str)
}

fn json_port(val: &Value, key: &str) -> Option<u16> {
    let raw = val.get(key)?;
    if let Some(n) = raw.as_u64() {
        u16::try_from(n).ok().filter(|p| *p != 0)
    } else if let Some(s) = raw.as_str() {
        s.trim().parse::<u16>().ok().filter(|p| *p != 0)
    } else {
        None
    }
}

pub fn parse_bytes(bytes: &[u8]) -> Result<ScanReport, String> {
    let root: Value =
        serde_json::from_slice(bytes).map_err(|e| format!("invalid DBeaver JSON: {e}"))?;
    let conns = root
        .get("connections")
        .and_then(Value::as_object)
        .ok_or_else(|| "DBeaver JSON missing 'connections' object".to_string())?;

    let mut report = ScanReport::default();

    for (id, entry) in conns {
        let name = json_str(entry, "name")
            .and_then(non_empty_trimmed)
            .unwrap_or_else(|| id.clone());
        let driver = json_str(entry, "driver").unwrap_or_default();
        let provider = json_str(entry, "provider").unwrap_or_default();

        let conf = entry.get("configuration").unwrap_or(&Value::Null);
        let url_str = json_str(conf, "url").unwrap_or_default().trim();
        let parsed_url = if !url_str.is_empty() {
            parse_connection_url(url_str).ok()
        } else {
            None
        };
        let is_url_config = json_str(conf, "configurationType")
            .is_some_and(|t| t.trim().eq_ignore_ascii_case("url"));

        let engine = map_supported_engine(driver)
            .or_else(|| map_supported_engine(provider))
            .or_else(|| parsed_url.as_ref().map(|u| u.engine));

        let Some(engine) = engine else {
            let label = if !driver.is_empty() { driver } else { provider };
            report.skipped.push(SkippedEntry {
                name,
                reason: format!(
                    "Unsupported engine ({})",
                    if label.is_empty() { "unknown" } else { label }
                ),
            });
            continue;
        };

        let env_raw = json_str(conf, "type")
            .or_else(|| json_str(entry, "type"))
            .unwrap_or_default();
        let env_tag = infer_env_tag(env_raw);
        let group = clean_group(json_str(entry, "folder"));

        let mut cfg = ConnectionConfig::new(name.clone(), engine, env_tag);
        cfg.group = group;

        if engine == EngineKind::Sqlite {
            let url_path = parsed_url
                .as_ref()
                .and_then(|u| u.file_path.clone())
                .map(|p| p.strip_prefix("file:").unwrap_or(&p).to_string());
            if is_url_config && !url_str.is_empty() && url_path.is_none() {
                report.skipped.push(SkippedEntry {
                    name,
                    reason: "Could not parse connection URL".into(),
                });
                continue;
            }
            let conf_db = json_str(conf, "database").and_then(non_empty_trimmed);
            let raw_path = if is_url_config && !url_str.is_empty() {
                url_path
            } else {
                conf_db.or(url_path)
            }
            .unwrap_or_default();
            if is_sqlite_memory(&raw_path) {
                report.skipped.push(SkippedEntry {
                    name,
                    reason: "SQLite connection has no file path".into(),
                });
                continue;
            }
            cfg.file_path = expand_tilde(&raw_path);
            report.candidates.push(ImportCandidate {
                config: cfg,
                secrets: ResolvedSecrets::default(),
                source_label: "DBeaver".into(),
                needs_password: false,
                already_exists: false,
            });
            continue;
        }

        // In DBeaver "URL" mode (`configurationType: "URL"`), DBeaver leaves stale/default
        // `host` (often `"localhost"`), `port`, and `database` values in `configuration` while
        // connecting exclusively via `configuration.url`.
        let use_url_primary = is_url_config && !url_str.is_empty();
        let url_host = parsed_url
            .as_ref()
            .and_then(|u| u.host.as_deref())
            .and_then(non_empty_trimmed);

        let host = if use_url_primary {
            let Some(h) = url_host else {
                report.skipped.push(SkippedEntry {
                    name,
                    reason: "Could not parse connection URL".into(),
                });
                continue;
            };
            h
        } else {
            let Some(h) = json_str(conf, "host")
                .and_then(non_empty_trimmed)
                .or(url_host)
            else {
                report.skipped.push(SkippedEntry {
                    name,
                    reason: "Missing server host".into(),
                });
                continue;
            };
            h
        };

        cfg.host = Some(host);
        cfg.port = if use_url_primary {
            parsed_url
                .as_ref()
                .and_then(|u| u.port)
                .or_else(|| default_port(engine))
        } else {
            json_port(conf, "port")
                .or_else(|| parsed_url.as_ref().and_then(|u| u.port))
                .or_else(|| default_port(engine))
        };
        cfg.username = if use_url_primary {
            parsed_url
                .as_ref()
                .and_then(|u| u.username.clone())
                .or_else(|| json_str(conf, "user").and_then(non_empty_trimmed))
        } else {
            json_str(conf, "user")
                .and_then(non_empty_trimmed)
                .or_else(|| parsed_url.as_ref().and_then(|u| u.username.clone()))
        };
        cfg.default_database = if use_url_primary {
            parsed_url.as_ref().and_then(|u| u.database.clone())
        } else {
            json_str(conf, "database")
                .and_then(non_empty_trimmed)
                .or_else(|| parsed_url.as_ref().and_then(|u| u.database.clone()))
        };

        let plaintext_pw = if use_url_primary {
            parsed_url
                .as_ref()
                .and_then(|u| u.password.clone())
                .or_else(|| {
                    json_str(conf, "password")
                        .filter(|p| !p.is_empty())
                        .map(str::to_string)
                })
        } else {
            json_str(conf, "password")
                .filter(|p| !p.is_empty())
                .map(str::to_string)
                .or_else(|| parsed_url.as_ref().and_then(|u| u.password.clone()))
        };

        let mut tls_enabled = parsed_url.as_ref().is_some_and(|u| u.tls);
        if let Some(handlers) = conf.get("handlers").and_then(Value::as_object) {
            for ssl_key in ["ssl", "postgres_ssl", "mysql_ssl", "mariadb_ssl"] {
                if let Some(handler) = handlers.get(ssl_key)
                    && handler.get("enabled").and_then(Value::as_bool) == Some(true)
                {
                    tls_enabled = true;
                }
            }
            if let Some(ssh_handler) = handlers.get("ssh_tunnel")
                && ssh_handler.get("enabled").and_then(Value::as_bool) == Some(true)
            {
                let props = ssh_handler.get("properties").unwrap_or(&Value::Null);
                if let Some(ssh_host) = json_str(props, "host").and_then(non_empty_trimmed) {
                    let ssh_port = json_port(props, "port").unwrap_or(22);
                    let ssh_user = json_str(props, "user")
                        .and_then(non_empty_trimmed)
                        .unwrap_or_default();
                    let ssh_key = json_str(props, "keyPath").and_then(expand_tilde);
                    cfg.ssh = Some(SshConfig {
                        host: ssh_host,
                        port: ssh_port,
                        username: ssh_user,
                        private_key_path: ssh_key,
                        secret_ref: None,
                    });
                }
            }
        }
        if tls_enabled {
            cfg.tls = TlsConfig {
                enabled: true,
                ..TlsConfig::default()
            };
        }

        let needs_password = plaintext_pw.is_none();
        let secrets = ResolvedSecrets {
            password: plaintext_pw,
            ..Default::default()
        };
        report.candidates.push(ImportCandidate {
            config: cfg,
            secrets,
            source_label: "DBeaver".into(),
            needs_password,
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
    fn parses_dbeaver_ssl_enabled_flag_sqlite_database_ssh_and_env() {
        let json = br#"{
            "connections": {
                "pg-1": {
                    "provider": "postgresql",
                    "driver": "postgres-jdbc",
                    "name": "Analytics Prod",
                    "folder": "Data/Prod",
                    "type": "prod",
                    "configuration": {
                        "host": "pg.internal",
                        "port": "5432",
                        "database": "analytics",
                        "user": "reader",
                        "handlers": {
                            "postgres_ssl": { "enabled": false },
                            "ssh_tunnel": {
                                "enabled": true,
                                "properties": {
                                    "host": "jump.internal",
                                    "port": 2222,
                                    "user": "ec2-user",
                                    "keyPath": "~/.ssh/id_rsa"
                                }
                            }
                        }
                    }
                },
                "sq-1": {
                    "provider": "sqlite",
                    "driver": "sqlite_jdbc",
                    "name": "Local Cache",
                    "configuration": {
                        "database": "/tmp/cache.db"
                    }
                },
                "mongo-1": {
                    "provider": "mongodb",
                    "driver": "mongo",
                    "name": "Docs",
                    "configuration": { "host": "127.0.0.1" }
                }
            }
        }"#;
        let report = parse_bytes(json).unwrap();
        assert_eq!(report.candidates.len(), 2);
        assert_eq!(report.skipped.len(), 1);

        let pg = report
            .candidates
            .iter()
            .find(|c| c.config.name == "Analytics Prod")
            .unwrap();
        assert_eq!(pg.config.env_tag, EnvTag::Prod);
        assert_eq!(pg.config.group.as_deref(), Some("Data/Prod"));
        assert!(!pg.config.tls.enabled, "enabled: false must NOT turn TLS on");
        assert!(pg.needs_password);
        let ssh = pg.config.ssh.as_ref().unwrap();
        assert_eq!(ssh.host, "jump.internal");
        assert_eq!(ssh.port, 2222);

        let sq = report
            .candidates
            .iter()
            .find(|c| c.config.name == "Local Cache")
            .unwrap();
        assert_eq!(sq.config.engine, EngineKind::Sqlite);
        assert_eq!(sq.config.file_path, Some(PathBuf::from("/tmp/cache.db")));
        assert!(!sq.needs_password);
    }

    #[test]
    fn url_configuration_type_prefers_url_over_stale_host_port_and_database() {
        let json = br#"{
            "connections": {
                "mysql-url": {
                    "provider": "mysql",
                    "driver": "mysql8",
                    "name": "Remote MySQL URL",
                    "configuration": {
                        "host": "localhost",
                        "port": "3306",
                        "url": "jdbc:mysql://report:s3cr3t@203.0.113.10:3307/example_db",
                        "configurationType": "URL",
                        "type": "dev"
                    }
                },
                "pg-url": {
                    "provider": "postgresql",
                    "driver": "postgres-jdbc",
                    "name": "Staging PG URL",
                    "configuration": {
                        "host": "old.rds.internal",
                        "port": "5433",
                        "database": "postgres",
                        "url": "postgres://app:pw@new.rds.internal/ebdb",
                        "configurationType": "URL",
                        "type": "staging"
                    }
                },
                "mysql-url-auth-fallback": {
                    "provider": "mysql",
                    "driver": "mysql8",
                    "name": "MySQL URL Auth Fallback",
                    "configuration": {
                        "host": "localhost",
                        "port": "3306",
                        "user": "auth_user",
                        "database": "stale_db",
                        "url": "jdbc:mysql://10.0.0.5:3306/",
                        "configurationType": "URL"
                    }
                },
                "sq-url": {
                    "provider": "sqlite",
                    "driver": "sqlite_jdbc",
                    "name": "SQLite URL",
                    "configuration": {
                        "database": "/stale/old.db",
                        "url": "jdbc:sqlite:/real/app.db",
                        "configurationType": "URL"
                    }
                },
                "bad-url": {
                    "provider": "mysql",
                    "driver": "mysql8",
                    "name": "Broken URL Mode",
                    "configuration": {
                        "host": "localhost",
                        "port": "3306",
                        "url": "jdbc:mysql:loadbalance://a,b/db",
                        "configurationType": "URL"
                    }
                }
            }
        }"#;

        let report = parse_bytes(json).unwrap();
        assert_eq!(report.candidates.len(), 4);
        assert_eq!(report.skipped.len(), 1);
        assert_eq!(report.skipped[0].name, "Broken URL Mode");

        let mysql = report
            .candidates
            .iter()
            .find(|c| c.config.name == "Remote MySQL URL")
            .unwrap();
        assert_eq!(mysql.config.host.as_deref(), Some("203.0.113.10"));
        assert_eq!(mysql.config.port, Some(3307));
        assert_eq!(mysql.config.username.as_deref(), Some("report"));
        assert_eq!(mysql.config.default_database.as_deref(), Some("example_db"));
        assert_eq!(mysql.secrets.password.as_deref(), Some("s3cr3t"));
        assert!(!mysql.needs_password);

        let pg = report
            .candidates
            .iter()
            .find(|c| c.config.name == "Staging PG URL")
            .unwrap();
        assert_eq!(pg.config.host.as_deref(), Some("new.rds.internal"));
        assert_eq!(pg.config.port, Some(5432));
        assert_eq!(pg.config.username.as_deref(), Some("app"));
        assert_eq!(pg.config.default_database.as_deref(), Some("ebdb"));
        assert_eq!(pg.secrets.password.as_deref(), Some("pw"));
        assert!(!pg.needs_password);

        let fallback = report
            .candidates
            .iter()
            .find(|c| c.config.name == "MySQL URL Auth Fallback")
            .unwrap();
        assert_eq!(fallback.config.host.as_deref(), Some("10.0.0.5"));
        assert_eq!(fallback.config.port, Some(3306));
        assert_eq!(fallback.config.username.as_deref(), Some("auth_user"));
        assert_eq!(fallback.config.default_database, None);
        assert!(fallback.needs_password);

        let sq = report
            .candidates
            .iter()
            .find(|c| c.config.name == "SQLite URL")
            .unwrap();
        assert_eq!(sq.config.file_path, Some(PathBuf::from("/real/app.db")));
    }
}
