//! Beekeeper Studio importer (`app.db` opened strictly read-only, or JSON export).

use crate::i18n::tr;
use crate::trf;
use std::collections::HashSet;
use std::io::Read;
use std::path::{Path, PathBuf};

use manta_core::connection::{ConnectionConfig, EngineKind, EnvTag, ResolvedSecrets, SshConfig, TlsConfig};
use rusqlite::types::ValueRef;
use rusqlite::{Connection, OpenFlags};
use serde_json::Value;

use super::{
    ImportCandidate, ScanReport, SkippedEntry, expand_tilde, is_sqlite_memory,
    map_supported_engine, non_empty_trimmed, push_mtls_warning,
};
use crate::form::default_port;

const SQLITE_MAGIC: &[u8; 16] = b"SQLite format 3\0";

/// Explicit allowlist of non-secret columns queried from `saved_connection`.
/// Never queries `password`, `sshPassword`, or `sshKeyfilePassphrase`.
const SAFE_COLUMNS: &[&str] = &[
    "name",
    "connectionType",
    "host",
    "port",
    "username",
    "defaultDatabase",
    "ssl",
    "sslCaFile",
    "sslCertFile",
    "sslRejectUnauthorized",
    "sshEnabled",
    "sshHost",
    "sshPort",
    "sshUsername",
    "sshKeyfile",
];

pub fn default_paths() -> Vec<PathBuf> {
    let mut paths = Vec::new();
    #[cfg(target_os = "macos")]
    if let Some(home) = dirs::home_dir() {
        paths.push(home.join("Library/Application Support/beekeeper-studio/app.db"));
    }
    #[cfg(not(target_os = "macos"))]
    if let Some(cfg) = dirs::config_dir() {
        paths.push(cfg.join("beekeeper-studio/app.db"));
    }
    paths
}

fn is_sqlite_file(path: &Path) -> Result<bool, String> {
    let mut f = std::fs::File::open(path).map_err(|e| trf!("cannot open file: {err}", err = e))?;
    let mut header = [0u8; 16];
    let mut total = 0;
    while total < 16 {
        let n = f
            .read(&mut header[total..])
            .map_err(|e| trf!("cannot read file: {err}", err = e))?;
        if n == 0 {
            return Ok(false);
        }
        total += n;
    }
    Ok(&header == SQLITE_MAGIC)
}

pub fn parse_file(path: &Path) -> Result<ScanReport, String> {
    if is_sqlite_file(path)? {
        parse_sqlite_db(path)
    } else {
        let bytes = std::fs::read(path).map_err(|e| trf!("cannot read file: {err}", err = e))?;
        parse_json_bytes(&bytes)
    }
}

fn parse_sqlite_db(path: &Path) -> Result<ScanReport, String> {
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| trf!("cannot open Beekeeper SQLite database: {err}", err = e))?;

    let mut available: HashSet<String> = HashSet::new();
    {
        let mut stmt = conn
            .prepare("PRAGMA table_info(saved_connection)")
            .map_err(|e| trf!("cannot inspect saved_connection table: {err}", err = e))?;
        let rows = stmt
            .query_map([], |row| row.get::<_, String>(1))
            .map_err(|e| trf!("cannot read saved_connection schema: {err}", err = e))?;
        for col in rows.flatten() {
            available.insert(col);
        }
    }

    let mut report = ScanReport::default();
    if available.is_empty() {
        report.warnings.push(
            tr("Beekeeper database does not contain a 'saved_connection' table").into(),
        );
        return Ok(report);
    }

    let selected: Vec<&'static str> = SAFE_COLUMNS
        .iter()
        .copied()
        .filter(|col| available.contains(*col))
        .collect();
    if selected.is_empty() {
        report.warnings.push(
            tr("Beekeeper 'saved_connection' table has no recognized columns").into(),
        );
        return Ok(report);
    }

    let sql = format!(
        "SELECT {} FROM saved_connection",
        selected
            .iter()
            .map(|c| format!("\"{c}\""))
            .collect::<Vec<_>>()
            .join(", ")
    );
    let mut stmt = conn
        .prepare(&sql)
        .map_err(|e| trf!("cannot query saved_connection: {err}", err = e))?;
    let mut rows = stmt
        .query([])
        .map_err(|e| trf!("cannot execute saved_connection query: {err}", err = e))?;

    while let Some(row) = rows
        .next()
        .map_err(|e| trf!("error reading saved_connection row: {err}", err = e))?
    {
        let col_idx = |name: &str| selected.iter().position(|&c| c == name);
        let get_str = |name: &str| -> Option<String> {
            let idx = col_idx(name)?;
            match row.get_ref(idx).ok()? {
                ValueRef::Text(b) => non_empty_trimmed(&String::from_utf8_lossy(b)),
                ValueRef::Integer(n) => Some(n.to_string()),
                _ => None,
            }
        };
        let get_u16 = |name: &str| -> Option<u16> {
            let idx = col_idx(name)?;
            match row.get_ref(idx).ok()? {
                ValueRef::Integer(n) => u16::try_from(n).ok().filter(|p| *p != 0),
                ValueRef::Text(b) => String::from_utf8_lossy(b)
                    .trim()
                    .parse::<u16>()
                    .ok()
                    .filter(|p| *p != 0),
                _ => None,
            }
        };
        let get_bool = |name: &str| -> Option<bool> {
            let idx = col_idx(name)?;
            match row.get_ref(idx).ok()? {
                ValueRef::Integer(n) => Some(n != 0),
                ValueRef::Text(b) => match String::from_utf8_lossy(b).trim().to_ascii_lowercase().as_str() {
                    "1" | "true" | "yes" => Some(true),
                    "0" | "false" | "no" | "" => Some(false),
                    _ => None,
                },
                _ => None,
            }
        };

        let raw = RawBeekeeperRow {
            name: get_str("name"),
            connection_type: get_str("connectionType"),
            host: get_str("host"),
            port: get_u16("port"),
            username: get_str("username"),
            password: None, // Encrypted in app.db — never imported.
            default_database: get_str("defaultDatabase"),
            ssl: get_bool("ssl").unwrap_or(false),
            ssl_ca_file: get_str("sslCaFile"),
            ssl_cert_file: get_str("sslCertFile"),
            ssl_reject_unauthorized: get_bool("sslRejectUnauthorized"),
            ssh_enabled: get_bool("sshEnabled").unwrap_or(false),
            ssh_host: get_str("sshHost"),
            ssh_port: get_u16("sshPort"),
            ssh_username: get_str("sshUsername"),
            ssh_keyfile: get_str("sshKeyfile"),
        };
        push_beekeeper_row(raw, &mut report);
    }

    Ok(report)
}

pub fn parse_json_bytes(bytes: &[u8]) -> Result<ScanReport, String> {
    let val: Value =
        serde_json::from_slice(bytes).map_err(|e| trf!("invalid Beekeeper JSON: {err}", err = e))?;
    let items: Vec<&Value> = if let Some(arr) = val.as_array() {
        arr.iter().collect()
    } else if let Some(arr) = val.get("connections").and_then(Value::as_array) {
        arr.iter().collect()
    } else if val.is_object() {
        vec![&val]
    } else {
        return Err(tr("Beekeeper JSON must be an object or array of connections").into());
    };

    let mut report = ScanReport::default();
    for item in items {
        let s = |k: &str| item.get(k).and_then(Value::as_str).and_then(non_empty_trimmed);
        let p = |k: &str| {
            let v = item.get(k)?;
            if let Some(n) = v.as_u64() {
                u16::try_from(n).ok().filter(|p| *p != 0)
            } else if let Some(st) = v.as_str() {
                st.trim().parse::<u16>().ok().filter(|p| *p != 0)
            } else {
                None
            }
        };
        let b = |k: &str| {
            let v = item.get(k)?;
            if let Some(flag) = v.as_bool() {
                Some(flag)
            } else {
                v.as_i64().map(|n| n != 0)
            }
        };
        let raw = RawBeekeeperRow {
            name: s("name"),
            connection_type: s("connectionType"),
            host: s("host"),
            port: p("port"),
            username: s("username"),
            password: item
                .get("password")
                .and_then(Value::as_str)
                .filter(|pw| !pw.is_empty())
                .map(str::to_string),
            default_database: s("defaultDatabase"),
            ssl: b("ssl").unwrap_or(false),
            ssl_ca_file: s("sslCaFile"),
            ssl_cert_file: s("sslCertFile"),
            ssl_reject_unauthorized: b("sslRejectUnauthorized"),
            ssh_enabled: b("sshEnabled").unwrap_or(false),
            ssh_host: s("sshHost"),
            ssh_port: p("sshPort"),
            ssh_username: s("sshUsername"),
            ssh_keyfile: s("sshKeyfile"),
        };
        push_beekeeper_row(raw, &mut report);
    }
    Ok(report)
}

struct RawBeekeeperRow {
    name: Option<String>,
    connection_type: Option<String>,
    host: Option<String>,
    port: Option<u16>,
    username: Option<String>,
    password: Option<String>,
    default_database: Option<String>,
    ssl: bool,
    ssl_ca_file: Option<String>,
    ssl_cert_file: Option<String>,
    ssl_reject_unauthorized: Option<bool>,
    ssh_enabled: bool,
    ssh_host: Option<String>,
    ssh_port: Option<u16>,
    ssh_username: Option<String>,
    ssh_keyfile: Option<String>,
}

fn push_beekeeper_row(raw: RawBeekeeperRow, report: &mut ScanReport) {
    let name = raw
        .name
        .unwrap_or_else(|| "Unnamed Beekeeper connection".into());
    let conn_type = raw.connection_type.as_deref().unwrap_or_default();
    let Some(engine) = map_supported_engine(conn_type) else {
        report.skipped.push(SkippedEntry {
            name,
            reason: trf!("Unsupported engine ({engine})", engine = if conn_type.is_empty() { tr("unknown") } else { conn_type }),
        });
        return;
    };

    let mut cfg = ConnectionConfig::new(name.clone(), engine, EnvTag::Local);
    if engine == EngineKind::Sqlite {
        let raw_path = raw.default_database.unwrap_or_default();
        if is_sqlite_memory(&raw_path) {
            report.skipped.push(SkippedEntry {
                name,
                reason: tr("SQLite connection has no file path").into(),
            });
            return;
        }
        cfg.file_path = expand_tilde(&raw_path);
        report.candidates.push(ImportCandidate {
            config: cfg,
            secrets: ResolvedSecrets::default(),
            source_label: "Beekeeper".into(),
            needs_password: false,
            already_exists: false,
        });
        return;
    }

    let Some(host) = raw.host else {
        report.skipped.push(SkippedEntry {
            name,
            reason: tr("Missing server host").into(),
        });
        return;
    };
    cfg.host = Some(host);
    cfg.port = raw.port.or_else(|| default_port(engine));
    cfg.username = raw.username;
    cfg.default_database = raw.default_database;

    if raw.ssl {
        if raw.ssl_cert_file.is_some() {
            push_mtls_warning(&mut report.warnings, &name);
        }
        cfg.tls = TlsConfig {
            enabled: true,
            ca_cert_path: raw.ssl_ca_file.as_deref().and_then(expand_tilde),
            client_cert_path: None,
            client_key_secret_ref: None,
            danger_accept_invalid_certs: raw.ssl_reject_unauthorized == Some(false),
        };
    }

    if raw.ssh_enabled
        && let Some(ssh_host) = raw.ssh_host
    {
        cfg.ssh = Some(SshConfig {
            host: ssh_host,
            port: raw.ssh_port.unwrap_or(22),
            username: raw.ssh_username.unwrap_or_default(),
            private_key_path: raw.ssh_keyfile.as_deref().and_then(expand_tilde),
            secret_ref: None,
            ..Default::default()
        });
    }

    let needs_password = raw.password.is_none();
    report.candidates.push(ImportCandidate {
        config: cfg,
        secrets: ResolvedSecrets {
            password: raw.password,
            ..Default::default()
        },
        source_label: "Beekeeper".into(),
        needs_password,
        already_exists: false,
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_beekeeper_sqlite_read_only_without_encrypted_passwords_and_handles_missing_table() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("app.db");
        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute_batch(
                "CREATE TABLE saved_connection (
                    id INTEGER PRIMARY KEY,
                    name TEXT,
                    connectionType TEXT,
                    host TEXT,
                    port TEXT,
                    username TEXT,
                    password TEXT,
                    defaultDatabase TEXT,
                    ssl INTEGER,
                    sslRejectUnauthorized INTEGER,
                    sslCertFile TEXT,
                    sshEnabled INTEGER,
                    sshHost TEXT,
                    sshPort INTEGER,
                    sshUsername TEXT
                );
                INSERT INTO saved_connection VALUES (
                    1, 'Prod PG', 'postgresql', 'pg.example', '5432', 'app',
                    'ENC_CIPHERTEXT_NEVER_IMPORT', 'main', 1, 0, '/certs/c.pem', 1, 'jump', 22, 'ops'
                );
                INSERT INTO saved_connection (id, name, connectionType, defaultDatabase)
                    VALUES (2, 'Local SQ', 'sqlite', '/tmp/local.db');
                INSERT INTO saved_connection (id, name, connectionType, host)
                    VALUES (3, 'MSSQL', 'sqlserver', 'ms.example');",
            )
            .unwrap();
        }

        let report = parse_file(&db_path).unwrap();
        assert_eq!(report.candidates.len(), 2);
        assert_eq!(report.skipped.len(), 1);
        assert_eq!(report.warnings.len(), 1);

        let pg = &report.candidates[0];
        assert!(pg.secrets.password.is_none(), "encrypted column must never be imported");
        assert!(pg.needs_password);
        assert!(pg.config.tls.enabled);
        assert!(pg.config.tls.danger_accept_invalid_certs);
        assert!(pg.config.tls.client_cert_path.is_none());
        assert_eq!(pg.config.ssh.as_ref().unwrap().host, "jump");

        let sq = &report.candidates[1];
        assert_eq!(sq.config.engine, EngineKind::Sqlite);
        assert_eq!(sq.config.file_path, Some(PathBuf::from("/tmp/local.db")));
        assert!(!sq.needs_password);

        // Missing table must not error with broken SQL.
        let empty_db = dir.path().join("empty.db");
        Connection::open(&empty_db)
            .unwrap()
            .execute("CREATE TABLE other (x INT)", [])
            .unwrap();
        let empty_report = parse_file(&empty_db).unwrap();
        assert!(empty_report.candidates.is_empty());
        assert!(!empty_report.warnings.is_empty());
    }

    #[test]
    fn parses_beekeeper_json_export_with_plaintext_password() {
        let json = br#"[{
            "name": "Dev MySQL",
            "connectionType": "mysql",
            "host": "127.0.0.1",
            "port": 3306,
            "username": "root",
            "password": "dev",
            "defaultDatabase": "app"
        }]"#;
        let report = parse_json_bytes(json).unwrap();
        assert_eq!(report.candidates.len(), 1);
        assert_eq!(report.candidates[0].secrets.password.as_deref(), Some("dev"));
        assert!(!report.candidates[0].needs_password);
    }
}
