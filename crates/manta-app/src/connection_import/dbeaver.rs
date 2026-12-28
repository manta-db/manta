//! DBeaver importer (`data-sources.json` workspace or exported JSON, plus sibling
//! `credentials-config.json` decrypted with DBeaver CE's default local AES-128-CBC key).

use crate::i18n::tr;
use crate::trf;
use std::path::{Path, PathBuf};

use aes::Aes128;
use cbc::cipher::{BlockDecryptMut, KeyIvInit, block_padding::Pkcs7};
use manta_core::connection::{ConnectionConfig, EngineKind, ResolvedSecrets, SshConfig, TlsConfig};
use serde_json::Value;

use super::{
    ImportCandidate, ScanReport, SkippedEntry, clean_group, expand_tilde, infer_env_tag,
    is_sqlite_memory, map_supported_engine, non_empty_trimmed,
};
use crate::connection_url::{UrlError, parse_connection_url};
use crate::form::default_port;

/// DBeaver CE's open-source local credentials key (`DefaultCredentialStore` / `LOCAL_KEY_CACHE`).
/// Used to decrypt `credentials-config.json` when no custom workspace master password is set.
const DBEAVER_LOCAL_KEY: [u8; 16] = [
    0xba, 0xbb, 0x4a, 0x9f, 0x77, 0x4a, 0xb8, 0x53, 0xc9, 0x6c, 0x2d, 0x65, 0x3d, 0xfe, 0x54, 0x4a,
];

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
    let bytes = std::fs::read(path).map_err(|e| trf!("cannot read file: {err}", err = e))?;
    let cred_path = path.parent().map(|dir| dir.join("credentials-config.json"));
    let mut read_warning = None;
    let cred_bytes = match cred_path.filter(|p| p.is_file()) {
        Some(p) => match std::fs::read(&p) {
            Ok(data) => Some(data),
            Err(err) => {
                read_warning = Some(trf!("Could not read {path}: {err}; usernames and passwords will need to be entered manually.", path = p.display(), err = err));
                None
            }
        },
        None => None,
    };
    let mut report = parse_bytes_with_credentials(&bytes, cred_bytes.as_deref())?;
    if let Some(warn) = read_warning {
        report.warnings.push(warn);
    }
    Ok(report)
}

fn decode_credentials_json(raw: &[u8]) -> Result<Value, String> {
    if let Ok(val) = serde_json::from_slice::<Value>(raw)
        && val.is_object()
    {
        return Ok(val);
    }
    if raw.len() <= 16 || !(raw.len() - 16).is_multiple_of(16) {
        return Err(tr("invalid encrypted credentials payload length").into());
    }
    let iv: [u8; 16] = raw[..16]
        .try_into()
        .map_err(|_| tr("invalid IV length").to_string())?;
    let mut buf = raw[16..].to_vec();
    let plain = cbc::Decryptor::<Aes128>::new(&DBEAVER_LOCAL_KEY.into(), &iv.into())
        .decrypt_padded_mut::<Pkcs7>(&mut buf)
        .map_err(|_| tr("AES-128-CBC decryption failed").to_string())?;
    let val: Value =
        serde_json::from_slice(plain).map_err(|e| trf!("invalid decrypted JSON: {err}", err = e))?;
    if !val.is_object() {
        return Err(tr("decrypted credentials JSON is not an object").into());
    }
    Ok(val)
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
    parse_bytes_with_credentials(bytes, None)
}

pub fn parse_bytes_with_credentials(
    bytes: &[u8],
    credentials_bytes: Option<&[u8]>,
) -> Result<ScanReport, String> {
    let root: Value =
        serde_json::from_slice(bytes).map_err(|e| trf!("invalid DBeaver JSON: {err}", err = e))?;
    let conns = root
        .get("connections")
        .and_then(Value::as_object)
        .ok_or_else(|| tr("DBeaver JSON missing 'connections' object").to_string())?;

    let mut report = ScanReport::default();
    let creds_root = match credentials_bytes {
        Some(raw) => match decode_credentials_json(raw) {
            Ok(v) => Some(v),
            Err(_) => {
                report.warnings.push(
                    tr("Could not decrypt DBeaver credentials-config.json (custom master password?); usernames and passwords will need to be entered manually.").into(),
                );
                None
            }
        },
        None => None,
    };

    for (id, entry) in conns {
        let name = json_str(entry, "name")
            .and_then(non_empty_trimmed)
            .unwrap_or_else(|| id.clone());
        let driver = json_str(entry, "driver").unwrap_or_default();
        let provider = json_str(entry, "provider").unwrap_or_default();

        let conf = entry.get("configuration").unwrap_or(&Value::Null);
        let url_str = json_str(conf, "url").unwrap_or_default().trim();
        let parsed_url = match parse_connection_url(url_str) {
            Ok(url) => Some(url),
            // Without its settings, a Redis Cluster would be imported as one server.
            Err(UrlError::Invalid(reason)) => {
                report.skipped.push(SkippedEntry { name, reason });
                continue;
            }
            Err(_) => None,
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
                reason: trf!("Unsupported engine ({engine})", engine = if label.is_empty() { tr("unknown") } else { label }),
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
                    reason: tr("Could not parse connection URL").into(),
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
                    reason: tr("SQLite connection has no file path").into(),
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
                    reason: tr("Could not parse connection URL").into(),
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
                    reason: tr("Missing server host").into(),
                });
                continue;
            };
            h
        };

        cfg.host = Some(host);
        cfg.engine_options = parsed_url.as_ref().and_then(|u| u.redis_options.clone());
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
        let cred_entry = creds_root.as_ref().and_then(|c| c.get(id));
        let conn_cred = cred_entry.and_then(|e| e.get("#connection").or(Some(e)));
        let cred_user = conn_cred
            .and_then(|c| json_str(c, "user"))
            .and_then(non_empty_trimmed);
        let cred_pw = conn_cred
            .and_then(|c| json_str(c, "password"))
            .filter(|p| !p.is_empty())
            .map(str::to_string);

        cfg.username = if use_url_primary {
            parsed_url
                .as_ref()
                .and_then(|u| u.username.clone())
                .or_else(|| json_str(conf, "user").and_then(non_empty_trimmed))
                .or(cred_user)
        } else {
            json_str(conf, "user")
                .and_then(non_empty_trimmed)
                .or(cred_user)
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
                .or(cred_pw)
        } else {
            json_str(conf, "password")
                .filter(|p| !p.is_empty())
                .map(str::to_string)
                .or(cred_pw)
                .or_else(|| parsed_url.as_ref().and_then(|u| u.password.clone()))
        };

        let mut ssh_password = None;
        let mut ssh_passphrase = None;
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
                let ssh_cred = cred_entry.and_then(|e| {
                    e.get("ssh_tunnel")
                        .or_else(|| e.get("#network/ssh_tunnel"))
                });
                if let Some(ssh_host) = json_str(props, "host").and_then(non_empty_trimmed) {
                    let ssh_port = json_port(props, "port").unwrap_or(22);
                    let ssh_user = json_str(props, "user")
                        .and_then(non_empty_trimmed)
                        .or_else(|| {
                            ssh_cred
                                .and_then(|c| json_str(c, "user"))
                                .and_then(non_empty_trimmed)
                        })
                        .unwrap_or_default();
                    let ssh_key = json_str(props, "keyPath").and_then(expand_tilde);
                    ssh_password = json_str(props, "password")
                        .filter(|p| !p.is_empty())
                        .map(str::to_string)
                        .or_else(|| {
                            ssh_cred
                                .and_then(|c| json_str(c, "password"))
                                .filter(|p| !p.is_empty())
                                .map(str::to_string)
                        });
                    ssh_passphrase = json_str(props, "keyPassword")
                        .or_else(|| json_str(props, "passphrase"))
                        .filter(|p| !p.is_empty())
                        .map(str::to_string)
                        .or_else(|| {
                            ssh_cred
                                .and_then(|c| {
                                    json_str(c, "keyPassword")
                                        .or_else(|| json_str(c, "passphrase"))
                                })
                                .filter(|p| !p.is_empty())
                                .map(str::to_string)
                        });
                    cfg.ssh = Some(SshConfig {
                        host: ssh_host,
                        port: ssh_port,
                        username: ssh_user,
                        private_key_path: ssh_key,
                        secret_ref: None,
                        ..Default::default()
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
            ssh_password,
            ssh_passphrase,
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
                        "url": "jdbc:mysql://app_user:s3cr3t@203.0.113.10:3307/example_db",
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
        assert_eq!(mysql.config.username.as_deref(), Some("app_user"));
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

    #[test]
    fn decrypts_sibling_credentials_config_for_db_and_ssh_auth() {
        use aes::Aes128;
        use cbc::cipher::{BlockEncryptMut, KeyIvInit, block_padding::Pkcs7};

        let ds_json = br#"{
            "connections": {
                "pg-manual": {
                    "provider": "postgresql",
                    "driver": "postgres-jdbc",
                    "name": "Example Prod",
                    "configuration": {
                        "host": "198.51.100.20",
                        "port": "5432",
                        "database": "example_prod",
                        "url": "jdbc:postgresql://198.51.100.20:5432/example_prod",
                        "configurationType": "MANUAL",
                        "type": "prod",
                        "handlers": {
                            "ssh_tunnel": {
                                "enabled": true,
                                "properties": {
                                    "host": "bastion.example.internal",
                                    "port": 22
                                }
                            }
                        }
                    }
                },
                "pg-url-no-creds": {
                    "provider": "postgresql",
                    "driver": "postgres-jdbc",
                    "name": "URL No Creds",
                    "configuration": {
                        "host": "localhost",
                        "port": "5432",
                        "url": "jdbc:postgresql://10.0.0.8:5432/appdb",
                        "configurationType": "URL"
                    }
                },
                "pg-url-with-creds": {
                    "provider": "postgresql",
                    "driver": "postgres-jdbc",
                    "name": "URL With Creds",
                    "configuration": {
                        "host": "localhost",
                        "port": "5432",
                        "url": "jdbc:postgresql://urluser:urlpass@10.0.0.9:5432/appdb",
                        "configurationType": "URL"
                    }
                }
            }
        }"#;

        let creds_plain = br##"{
            "pg-manual": {
                "#connection": {
                    "user": "app_admin",
                    "password": "example-pg-password"
                },
                "ssh_tunnel": {
                    "user": "ops",
                    "password": "ssh-pw",
                    "keyPassword": "ssh-key-passphrase"
                }
            },
            "pg-url-no-creds": {
                "#connection": {
                    "user": "url_cred_user",
                    "password": "url_cred_pw"
                }
            },
            "pg-url-with-creds": {
                "#connection": {
                    "user": "ignored_user",
                    "password": "ignored_pw"
                }
            }
        }"##;

        let iv: [u8; 16] = [
            0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef, 0x10, 0x32, 0x54, 0x76, 0x98, 0xba,
            0xdc, 0xfe,
        ];
        let mut buf = vec![0u8; creds_plain.len() + 16];
        buf[..creds_plain.len()].copy_from_slice(creds_plain);
        let ct = cbc::Encryptor::<Aes128>::new(&DBEAVER_LOCAL_KEY.into(), &iv.into())
            .encrypt_padded_mut::<Pkcs7>(&mut buf, creds_plain.len())
            .unwrap();
        let mut encrypted_file = Vec::with_capacity(16 + ct.len());
        encrypted_file.extend_from_slice(&iv);
        encrypted_file.extend_from_slice(ct);

        let dir = tempfile::tempdir().unwrap();
        let ds_path = dir.path().join("data-sources.json");
        std::fs::write(&ds_path, ds_json).unwrap();
        std::fs::write(dir.path().join("credentials-config.json"), &encrypted_file).unwrap();

        let report = parse_file(&ds_path).unwrap();
        assert!(report.warnings.is_empty(), "warnings: {:?}", report.warnings);
        assert_eq!(report.candidates.len(), 3);

        let manual = report
            .candidates
            .iter()
            .find(|c| c.config.name == "Example Prod")
            .unwrap();
        assert_eq!(manual.config.username.as_deref(), Some("app_admin"));
        assert_eq!(
            manual.secrets.password.as_deref(),
            Some("example-pg-password")
        );
        assert!(!manual.needs_password);
        let ssh = manual.config.ssh.as_ref().unwrap();
        assert_eq!(ssh.username, "ops");
        assert_eq!(manual.secrets.ssh_password.as_deref(), Some("ssh-pw"));
        assert_eq!(
            manual.secrets.ssh_passphrase.as_deref(),
            Some("ssh-key-passphrase")
        );

        let url_no_creds = report
            .candidates
            .iter()
            .find(|c| c.config.name == "URL No Creds")
            .unwrap();
        assert_eq!(url_no_creds.config.username.as_deref(), Some("url_cred_user"));
        assert_eq!(url_no_creds.secrets.password.as_deref(), Some("url_cred_pw"));
        assert!(!url_no_creds.needs_password);

        let url_with_creds = report
            .candidates
            .iter()
            .find(|c| c.config.name == "URL With Creds")
            .unwrap();
        assert_eq!(url_with_creds.config.username.as_deref(), Some("urluser"));
        assert_eq!(url_with_creds.secrets.password.as_deref(), Some("urlpass"));
    }

    #[test]
    fn accepts_plaintext_credentials_and_warns_gracefully_on_undecryptable_file() {
        let ds_json = br#"{
            "connections": {
                "pg-1": {
                    "provider": "postgresql",
                    "driver": "postgres-jdbc",
                    "name": "App",
                    "configuration": {
                        "host": "db.internal",
                        "port": "5432",
                        "database": "app"
                    }
                }
            }
        }"#;
        let plain_creds =
            br##"{"pg-1": {"#connection": {"user": "plain_u", "password": "plain_p"}}}"##;
        let ok_report = parse_bytes_with_credentials(ds_json, Some(plain_creds)).unwrap();
        assert!(ok_report.warnings.is_empty());
        assert_eq!(ok_report.candidates[0].config.username.as_deref(), Some("plain_u"));
        assert_eq!(ok_report.candidates[0].secrets.password.as_deref(), Some("plain_p"));
        assert!(!ok_report.candidates[0].needs_password);

        let garbage = vec![0x42u8; 48];
        let warn_report = parse_bytes_with_credentials(ds_json, Some(&garbage)).unwrap();
        assert_eq!(warn_report.candidates.len(), 1);
        assert_eq!(warn_report.candidates[0].config.username, None);
        assert!(warn_report.candidates[0].needs_password);
        assert_eq!(warn_report.warnings.len(), 1);
    }

    #[test]
    fn a_refused_redis_url_is_reported_and_not_imported_as_one_server() {
        for mode in ["URL", "MANUAL"] {
            for (url, why) in [
                ("jdbc:redis://h1:6379/0?topology=foo", "Unknown topology “foo”"),
                ("jdbc:redis://h1:6379/1?topology=cluster", "only database 0"),
                ("jdbc:redis://h1:26379/0?topology=sentinel", "needs a master name"),
            ] {
                let json = serde_json::json!({"connections": {"r1": {
                    "provider": "redis", "driver": "redis_jedis", "name": "Cache",
                    "configuration": {"configurationType": mode, "host": "h1", "url": url},
                }}});
                let report = parse_bytes(json.to_string().as_bytes()).unwrap();
                assert_eq!(report.candidates.len(), 0, "{url}");
                assert_eq!(report.skipped[0].name, "Cache");
                assert!(report.skipped[0].reason.contains(why), "{}", report.skipped[0].reason);
            }
        }
    }

    #[test]
    fn a_redis_sentinel_url_stays_a_sentinel() {
        for mode in ["URL", "MANUAL"] {
            let json = serde_json::json!({"connections": {"r1": {
                "provider": "redis", "driver": "redis_jedis", "name": "Cache",
                "configuration": {
                    "configurationType": mode,
                    "url": "jdbc:redis://h1:26379/0?topology=sentinel&master=m",
                },
            }}});
            let report = parse_bytes(json.to_string().as_bytes()).unwrap();
            assert_eq!(
                report.candidates[0].config.engine_options,
                serde_json::from_str(
                    r#"{"kind":"redis","topology":"sentinel","sentinel_master":"m"}"#
                )
                .unwrap()
            );
        }
    }
}
