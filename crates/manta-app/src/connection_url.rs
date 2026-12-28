//! "Paste a connection URL": parses `postgres://user:pass@host:5432/db`-style URLs (and
//! `sqlite:` paths) into the parts that fill the connection form.

use crate::i18n::tr;
use crate::trf;
use std::fmt;

use manta_core::connection::{ConnectionConfig, EngineKind, EngineOptions};
use manta_core::driver::DataModel;
use manta_core::engine_spec::{ConnectionFormKind, DdlSyncGroup, EngineOptionsKind};
use manta_core::keyvalue::KvTopology;
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, percent_decode_str, utf8_percent_encode};

use crate::form::{
    ConnectionForm, FormKind, SshAuth, TunnelMode, engine_label, form_kind,
    parse_additional_hosts, parse_bool_extra,
};

/// What a database name keeps unescaped in a URL path (RFC 3986 unreserved).
const PATH_KEEP: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');

/// What a list of nodes keeps unescaped in a URL query.
const NODES_KEEP: &AsciiSet = &PATH_KEEP.remove(b':').remove(b',').remove(b'[').remove(b']');

/// The extra form fields that every Redis URL sets, also when it does not name them.
pub const REDIS_URL_FIELDS: [&str; 4] =
    ["topology", "extra_nodes", "sentinel_master", "sentinel_uses_auth"];

/// SSH tunnel parts parsed from a `+ssh` or SSH-parameterized URL.
/// Deliberately not `Debug`: it can hold SSH secrets.
#[derive(Clone, Default)]
pub struct UrlSshFill {
    pub host: Option<String>,
    pub port: Option<u16>,
    pub username: Option<String>,
    pub password: Option<String>,
    pub key_path: Option<String>,
    pub passphrase: Option<String>,
}

/// The parts a URL gave. Deliberately not `Debug`: it can hold a password.
#[derive(Clone)]
pub struct UrlFill {
    pub engine: EngineKind,
    pub host: Option<String>,
    pub port: Option<u16>,
    pub username: Option<String>,
    pub password: Option<String>,
    pub database: Option<String>,
    pub file_path: Option<String>,
    /// The URL asks for TLS (`sslmode=require`, `ssl=true`, `useSSL=true`, ...).
    pub tls: bool,
    /// SSH tunnel settings when the URL uses a `+ssh` scheme or SSH query parameters.
    pub ssh: Option<UrlSshFill>,
    /// MongoDB SRV DNS discovery (`mongodb+srv://`).
    pub mongo_use_srv: bool,
    /// Additional MongoDB seed hosts (`host2:port2`, ...) parsed from multi-host URIs.
    pub mongo_additional_hosts: Vec<String>,
    /// MongoDB `authSource` query option.
    pub mongo_auth_source: Option<String>,
    /// MongoDB `replicaSet` query option.
    pub mongo_replica_set: Option<String>,
    /// MongoDB `readPreference` query option.
    pub mongo_read_preference: Option<String>,
    /// [`EngineOptions::Redis`] when the URL asks for Cluster or Sentinel.
    pub redis_options: Option<EngineOptions>,
}

/// Why a URL was not used. Its text never includes the URL (it may hold a password).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UrlError {
    NotAUrl,
    Unsupported(String),
    MissingPath,
    BadPort,
    /// A URL for another engine than the form's.
    WrongEngine(EngineKind),
    /// Settings that cannot work, and why.
    Invalid(String),
}

impl fmt::Display for UrlError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotAUrl => {
                f.write_str(tr("Not a connection URL (e.g. postgres://user@host:5432/db)"))
            }
            Self::Unsupported(scheme) => f.write_str(&trf!(
                "“{scheme}” URLs are not supported — PostgreSQL, MySQL, MariaDB, SQLite, DuckDB, \
                 ClickHouse, MSSQL, Redis, Valkey, KeyDB, Dragonfly and MongoDB URLs are supported",
                scheme = scheme
            )),
            Self::MissingPath => f.write_str(tr("The SQLite URL has no file path")),
            Self::BadPort => f.write_str(tr("Port must be 1-65535")),
            Self::WrongEngine(engine) => f.write_str(&trf!(
                "Not a {engine} URL ({scheme}://…)",
                engine = engine_label(*engine),
                scheme = url_scheme(*engine).unwrap_or("?")
            )),
            Self::Invalid(why) => f.write_str(why),
        }
    }
}

fn decode(s: &str) -> String {
    percent_decode_str(s).decode_utf8_lossy().into_owned()
}

fn non_empty(s: String) -> Option<String> {
    (!s.is_empty()).then_some(s)
}

/// The scheme before the first `:`, lowercased, when it looks like one.
fn scheme(text: &str) -> Option<String> {
    let (scheme, _) = text.split_once(':')?;
    let mut chars = scheme.chars();
    let valid = chars.next().is_some_and(|c| c.is_ascii_alphabetic())
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'));
    valid.then(|| scheme.to_ascii_lowercase())
}

fn engine_for_scheme(base_scheme: &str) -> Option<EngineKind> {
    EngineKind::ALL
        .iter()
        .copied()
        .find(|e| e.spec().url_schemes.contains(&base_scheme))
}

pub fn parse_connection_url(text: &str) -> Result<UrlFill, UrlError> {
    let fill = parse_url(text)?;
    check_topology(&fill)?;
    Ok(fill)
}

fn check_topology(fill: &UrlFill) -> Result<(), UrlError> {
    if fill.redis_options.is_some() {
        let mut form = ConnectionForm::new(fill.engine);
        form.apply_url(fill);
        if let Some((_, why)) = form.topology_problems(fill.engine.spec()).into_iter().next() {
            return Err(UrlError::Invalid(why));
        }
    }
    Ok(())
}

fn parse_url(text: &str) -> Result<UrlFill, UrlError> {
    let text = text.trim();
    // A JDBC URL is the plain URL behind a `jdbc:` prefix.
    let text = match text.get(..5) {
        Some(prefix) if prefix.eq_ignore_ascii_case("jdbc:") => &text[5..],
        _ => text,
    };
    let raw_scheme = scheme(text).ok_or(UrlError::NotAUrl)?;
    let (base_scheme, has_ssh_suffix) = match raw_scheme.strip_suffix("+ssh") {
        Some(base) => (base, true),
        None => (raw_scheme.as_str(), false),
    };
    let after_scheme = &text[raw_scheme.len() + 1..];
    let engine = match engine_for_scheme(base_scheme) {
        Some(engine) if engine.spec().form_kind == ConnectionFormKind::File => {
            if !has_ssh_suffix {
                // Support double-scheme `jdbc:sqlite:file:/path/to/db` for file engines with `file` scheme.
                let rest = if engine.spec().url_schemes.contains(&"file") {
                    after_scheme
                        .strip_prefix("file:")
                        .or_else(|| after_scheme.strip_prefix("FILE:"))
                        .unwrap_or(after_scheme)
                } else {
                    after_scheme
                };
                return parse_file_url(engine, rest);
            }
            if !after_scheme.starts_with("//") {
                return Err(UrlError::NotAUrl);
            }
            return Err(UrlError::Unsupported(raw_scheme));
        }
        Some(engine) => engine,
        // `user:pass@host` and the like: without `//` the "scheme" is not one.
        None if !after_scheme.starts_with("//") => return Err(UrlError::NotAUrl),
        None => return Err(UrlError::Unsupported(raw_scheme)),
    };
    if !after_scheme.starts_with("//") {
        return Err(UrlError::NotAUrl);
    }
    let is_mongo_opts = engine.spec().options_kind == EngineOptionsKind::MongoDb;
    let is_redis_opts = engine.spec().options_kind == EngineOptionsKind::Redis;
    let mongo_use_srv = is_mongo_opts && base_scheme == "mongodb+srv";
    let mut mongo_additional_hosts = Vec::new();
    let parse_target = if is_mongo_opts {
        let after_slashes = &after_scheme[2..];
        let auth_end = after_slashes
            .find(['/', '?', '#'])
            .unwrap_or(after_slashes.len());
        let authority = &after_slashes[..auth_end];
        let rest = &after_slashes[auth_end..];
        let (userinfo, hosts_part) = match authority.rsplit_once('@') {
            Some((u, h)) => (Some(u), h),
            None => (None, authority),
        };
        if hosts_part.contains(',') {
            if mongo_use_srv {
                return Err(UrlError::NotAUrl);
            }
            let mut parts = hosts_part.split(',');
            let primary = parts.next().unwrap_or_default().trim();
            if primary.is_empty() {
                return Err(UrlError::NotAUrl);
            }
            for extra in parts {
                let extra = extra.trim();
                if extra.is_empty() {
                    continue;
                }
                validate_host_port(extra)?;
                mongo_additional_hosts.push(extra.to_string());
            }
            match userinfo {
                Some(u) => format!("{raw_scheme}://{u}@{primary}{rest}"),
                None => format!("{raw_scheme}://{primary}{rest}"),
            }
        } else {
            text.to_string()
        }
    } else {
        text.to_string()
    };
    let url = url::Url::parse(&parse_target).map_err(|e| match e {
        url::ParseError::InvalidPort => UrlError::BadPort,
        _ => UrlError::NotAUrl,
    })?;
    let port = match url.port() {
        Some(0) => return Err(UrlError::BadPort),
        Some(_) if mongo_use_srv => return Err(UrlError::BadPort),
        port => port,
    };
    let host = url
        .host_str()
        .map(|h| h.trim_start_matches('[').trim_end_matches(']').to_string())
        .and_then(non_empty);

    let mut username = non_empty(decode(url.username()));
    let mut password = url.password().map(decode).and_then(non_empty);
    let mut tls = matches!(
        base_scheme,
        "clickhouses"
            | "redshifts"
            | "trinos"
            | "prestos"
            | "druids"
            | "pinots"
            | "snowflake"
            | "bigquery"
            | "bq"
            | "databricks"
            | "athena"
            | "rediss"
            | "valkeys"
            | "keydbs"
            | "dragonflys"
            | "mongodb+srv"
    );
    let mut ssh = UrlSshFill::default();
    let mut saw_ssh_param = has_ssh_suffix;
    let mut mongo_auth_source = None;
    let mut mongo_replica_set = None;
    let mut mongo_read_preference = None;
    let mut redis_topology = KvTopology::Standalone;
    let mut redis_nodes = Vec::new();
    let mut redis_master = None;

    for (key, value) in url.query_pairs() {
        let k = key.to_ascii_lowercase();
        let v_trimmed = value.trim();
        let v_lower = v_trimmed.to_ascii_lowercase();
        match k.as_str() {
            "sslmode" => {
                if matches!(v_lower.as_str(), "require" | "verify-ca" | "verify-full") {
                    tls = true;
                }
            }
            "ssl" | "usessl" | "tls" => {
                if matches!(v_lower.as_str(), "true" | "1") {
                    tls = true;
                }
            }
            "authsource" if is_mongo_opts => {
                mongo_auth_source = non_empty(v_trimmed.to_string());
            }
            "replicaset" if is_mongo_opts => {
                mongo_replica_set = non_empty(v_trimmed.to_string());
            }
            "readpreference" if is_mongo_opts => {
                mongo_read_preference = non_empty(v_trimmed.to_string());
            }
            "topology" if is_redis_opts => {
                redis_topology = KvTopology::from_id(&v_lower).ok_or_else(|| {
                    UrlError::Invalid(trf!("Unknown topology “{topology}”. Use standalone, cluster or sentinel", topology = v_trimmed))
                })?;
            }
            "nodes" if is_redis_opts => redis_nodes = parse_additional_hosts(Some(v_trimmed)),
            "master" if is_redis_opts => redis_master = non_empty(v_trimmed.to_string()),
            "user" | "username" if username.is_none() => {
                username = non_empty(value.into_owned());
            }
            "password" if password.is_none() => {
                password = non_empty(value.into_owned());
            }
            "ssh" => {
                if !v_trimmed.is_empty() {
                    saw_ssh_param = true;
                    parse_compact_ssh_spec(v_trimmed, &mut ssh)?;
                }
            }
            "sshhost" | "ssh_host" => {
                if !v_trimmed.is_empty() {
                    saw_ssh_param = true;
                    ssh.host = Some(v_trimmed.to_string());
                }
            }
            "sshport" | "ssh_port" => {
                if !v_trimmed.is_empty() {
                    saw_ssh_param = true;
                    let p = v_trimmed.parse::<u16>().map_err(|_| UrlError::BadPort)?;
                    if p == 0 {
                        return Err(UrlError::BadPort);
                    }
                    ssh.port = Some(p);
                }
            }
            "sshuser" | "ssh_user" | "sshusername" | "ssh_username" => {
                if !v_trimmed.is_empty() {
                    saw_ssh_param = true;
                    ssh.username = Some(v_trimmed.to_string());
                }
            }
            "sshpassword" | "ssh_password" => {
                if !value.is_empty() {
                    saw_ssh_param = true;
                    ssh.password = Some(value.into_owned());
                }
            }
            "sshkey" | "ssh_key" | "sshkeypath" | "ssh_key_path" => {
                if !v_trimmed.is_empty() {
                    saw_ssh_param = true;
                    ssh.key_path = Some(v_trimmed.to_string());
                }
            }
            "sshpassphrase" | "ssh_passphrase" if !value.is_empty() => {
                saw_ssh_param = true;
                ssh.passphrase = Some(value.into_owned());
            }
            _ => {}
        }
    }

    let (port, redis_options) = match redis_topology {
        KvTopology::Standalone => (port, None),
        topology @ (KvTopology::Cluster | KvTopology::Sentinel) => (
            port.or(Some(topology.default_port())),
            Some(EngineOptions::Redis {
                topology,
                extra_nodes: redis_nodes,
                sentinel_master: redis_master.filter(|_| topology == KvTopology::Sentinel),
                sentinel_uses_auth: false,
                key_separator: None,
            }),
        ),
    };
    Ok(UrlFill {
        engine,
        host,
        port,
        username,
        password,
        database: non_empty(decode(url.path().trim_start_matches('/'))),
        file_path: None,
        tls,
        ssh: saw_ssh_param.then_some(ssh),
        mongo_use_srv,
        mongo_additional_hosts,
        mongo_auth_source,
        mongo_replica_set,
        mongo_read_preference,
        redis_options,
    })
}

/// Validates an extra `host[:port]` entry (including `[ipv6]:port`) from a multi-host URI.
fn validate_host_port(entry: &str) -> Result<(), UrlError> {
    if entry.is_empty()
        || entry
            .chars()
            .any(|c| c.is_whitespace() || matches!(c, '/' | '@' | '?' | '#' | ','))
    {
        return Err(UrlError::NotAUrl);
    }
    if let Some(rest) = entry.strip_prefix('[') {
        let (host, after) = rest.split_once(']').ok_or(UrlError::NotAUrl)?;
        if host.is_empty() || host.contains('[') || host.contains(']') {
            return Err(UrlError::NotAUrl);
        }
        if let Some(port_s) = after.strip_prefix(':') {
            let p = port_s.parse::<u16>().map_err(|_| UrlError::BadPort)?;
            if p == 0 {
                return Err(UrlError::BadPort);
            }
        } else if !after.is_empty() {
            return Err(UrlError::NotAUrl);
        }
        return Ok(());
    }
    if entry.contains('[') || entry.contains(']') {
        return Err(UrlError::NotAUrl);
    }
    if let Some((host, port_s)) = entry.rsplit_once(':') {
        if host.is_empty() || host.contains(':') {
            return Err(UrlError::NotAUrl);
        }
        let p = port_s.parse::<u16>().map_err(|_| UrlError::BadPort)?;
        if p == 0 {
            return Err(UrlError::BadPort);
        }
    }
    Ok(())
}

/// Parses a compact `[user@]host[:port]` SSH target (e.g. `ops@bastion.internal:2222`).
fn parse_compact_ssh_spec(spec: &str, out: &mut UrlSshFill) -> Result<(), UrlError> {
    let (user_part, host_port) = match spec.rsplit_once('@') {
        Some((u, hp)) => (non_empty(u.to_string()), hp),
        None => (None, spec),
    };
    if let Some(u) = user_part {
        out.username = Some(u);
    }
    if let Some(rest) = host_port.strip_prefix('[')
        && let Some((host, after)) = rest.split_once(']')
    {
        out.host = non_empty(host.to_string());
        if let Some(port_s) = after.strip_prefix(':') {
            let p = port_s.parse::<u16>().map_err(|_| UrlError::BadPort)?;
            if p == 0 {
                return Err(UrlError::BadPort);
            }
            out.port = Some(p);
        }
        return Ok(());
    }
    if let Some((host, port_s)) = host_port.rsplit_once(':')
        && !host.contains(':')
    {
        let p = port_s.parse::<u16>().map_err(|_| UrlError::BadPort)?;
        if p == 0 {
            return Err(UrlError::BadPort);
        }
        out.host = non_empty(host.to_string());
        out.port = Some(p);
    } else {
        out.host = non_empty(host_port.to_string());
    }
    Ok(())
}

/// The scheme a URL for `engine` is written with (servers with a driver only).
fn url_scheme(engine: EngineKind) -> Option<&'static str> {
    let spec = engine.spec();
    (spec.form_kind == ConnectionFormKind::Server)
        .then(|| spec.url_schemes.first().copied())
        .flatten()
}

/// The URL of the form's server fields (`postgresql://host:port/db`), without username or
/// password. None for file engines or while Host is blank.
pub fn connection_url(form: &ConnectionForm) -> Option<String> {
    if form_kind(form.engine) != FormKind::Server {
        return None;
    }
    let is_mongo_opts = form.engine.spec().options_kind == EngineOptionsKind::MongoDb;
    let mongo_srv = is_mongo_opts
        && parse_bool_extra(form.extra_fields.get("use_srv").map(String::as_str)).unwrap_or(false);
    let is_redis_opts = form.engine.spec().options_kind == EngineOptionsKind::Redis;
    let scheme = if mongo_srv {
        "mongodb+srv"
    } else if is_redis_opts && form.tls_enabled {
        form.engine.spec().url_schemes.last()?
    } else {
        url_scheme(form.engine)?
    };
    let host = form.host.trim();
    if host.is_empty() {
        return None;
    }
    let mut url = if host.contains(':') {
        format!("{scheme}://[{host}]")
    } else {
        format!("{scheme}://{host}")
    };
    if !mongo_srv {
        let port = form.port.trim();
        if !port.is_empty() {
            url.push(':');
            url.push_str(port);
        }
        if is_mongo_opts {
            for extra in parse_additional_hosts(
                form.extra_fields
                    .get("additional_hosts")
                    .map(String::as_str),
            ) {
                url.push(',');
                url.push_str(&extra);
            }
        }
    }
    let database = form.database.trim();
    if !database.is_empty() {
        url.push('/');
        url.extend(utf8_percent_encode(database, PATH_KEEP));
    }
    if is_mongo_opts {
        let mut params: Vec<(&str, String)> = Vec::new();
        if let Some(rs) = form
            .extra_fields
            .get("replica_set")
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
        {
            params.push(("replicaSet", utf8_percent_encode(rs, PATH_KEEP).to_string()));
        }
        if let Some(auth_src) = form
            .extra_fields
            .get("auth_source")
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
        {
            params.push((
                "authSource",
                utf8_percent_encode(auth_src, PATH_KEEP).to_string(),
            ));
        }
        if let Some(rp) = form
            .extra_fields
            .get("read_preference")
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
        {
            params.push((
                "readPreference",
                utf8_percent_encode(rp, PATH_KEEP).to_string(),
            ));
        }
        if !mongo_srv && form.tls_enabled {
            params.push(("tls", "true".to_string()));
        }
        if !params.is_empty() {
            url.push('?');
            for (i, (k, v)) in params.iter().enumerate() {
                if i > 0 {
                    url.push('&');
                }
                url.push_str(k);
                url.push('=');
                url.push_str(v);
            }
        }
    }
    if is_redis_opts && form.kv_topology() != KvTopology::Standalone {
        let topology = form.kv_topology();
        let field = |id: &str| form.extra_fields.get(id).map(String::as_str);
        url.push_str("?topology=");
        url.push_str(topology.id());
        let master = field("sentinel_master").unwrap_or_default().trim();
        if topology == KvTopology::Sentinel && !master.is_empty() {
            url.push_str("&master=");
            url.extend(utf8_percent_encode(master, PATH_KEEP));
        }
        let mut nodes = parse_additional_hosts(field("extra_nodes"));
        nodes.retain(|node| !node.contains('@')); // It can hold a password.
        if !nodes.is_empty() {
            url.push_str("&nodes=");
            url.extend(utf8_percent_encode(&nodes.join(","), NODES_KEEP));
        }
    }
    Some(url)
}

/// What "Copy URL" puts on the clipboard: the server URL (no credentials) or the file path.
pub fn copy_text(cfg: &ConnectionConfig) -> Option<String> {
    match form_kind(cfg.engine) {
        FormKind::Server => connection_url(&ConnectionForm::from_config(cfg)),
        FormKind::File => cfg
            .file_path
            .as_ref()
            .map(|p| p.to_string_lossy().into_owned()),
        FormKind::Cloud => None,
    }
}

/// Parses `text` as a URL for the form's `engine`. MySQL and MariaDB accept each other's
/// scheme, and so do the key-value engines; the fill then carries `engine`.
pub fn parse_for_engine(text: &str, engine: EngineKind) -> Result<UrlFill, UrlError> {
    let mut fill = parse_url(text)?;
    let is_mysql_family = |e: EngineKind| {
        e.spec()
            .sql
            .is_some_and(|s| s.ddl_sync_group == Some(DdlSyncGroup::MySql))
    };
    let is_key_value = |e: EngineKind| e.spec().data_model == DataModel::KeyValue;
    let related = |family: &dyn Fn(EngineKind) -> bool| family(fill.engine) && family(engine);
    if fill.engine != engine && !related(&is_mysql_family) && !related(&is_key_value) {
        return Err(UrlError::WrongEngine(engine));
    }
    fill.engine = engine;
    check_topology(&fill)?;
    Ok(fill)
}

/// `rest` is what follows `sqlite:` / `file:` / `duckdb:`: `///abs/path`, `//rel.db` or
/// `rel.db`, optionally followed by `?options` (ignored).
fn parse_file_url(engine: EngineKind, rest: &str) -> Result<UrlFill, UrlError> {
    let path = rest.split('?').next().unwrap_or_default();
    let path = path.strip_prefix("//").unwrap_or(path);
    let path = non_empty(decode(path)).ok_or(UrlError::MissingPath)?;
    Ok(UrlFill {
        engine,
        host: None,
        port: None,
        username: None,
        password: None,
        database: None,
        file_path: Some(path),
        tls: false,
        ssh: None,
        mongo_use_srv: false,
        mongo_additional_hosts: Vec::new(),
        mongo_auth_source: None,
        mongo_replica_set: None,
        mongo_read_preference: None,
        redis_options: None,
    })
}

impl ConnectionForm {
    /// Fills the form from `fill`: switches the engine, overwrites only the fields the URL
    /// gave and keeps everything else typed (name, password the URL lacks, SSH, safety).
    /// TLS and SSH tunnel are only ever switched on.
    pub fn apply_url(&mut self, fill: &UrlFill) {
        let key_separator = self.extra_fields.get("key_separator").cloned();
        // Not in a URL, so another Sentinel URL keeps what the form says about Sentinel.
        let sentinel_uses_auth = (self.kv_topology() == KvTopology::Sentinel)
            .then(|| self.extra_fields.get("sentinel_uses_auth").cloned())
            .flatten();
        self.switch_engine(fill.engine);
        let set = |field: &mut String, value: &Option<String>| {
            if let Some(v) = value {
                field.clone_from(v);
            }
        };
        set(&mut self.host, &fill.host);
        set(&mut self.username, &fill.username);
        set(&mut self.password, &fill.password);
        set(&mut self.database, &fill.database);
        set(&mut self.file_path, &fill.file_path);
        if let Some(port) = fill.port {
            self.port = port.to_string();
        }
        if fill.engine.spec().options_kind == EngineOptionsKind::MongoDb {
            if fill.mongo_use_srv {
                self.extra_fields.insert("use_srv".into(), "true".into());
                self.extra_fields.remove("additional_hosts");
                self.port.clear();
            } else {
                self.extra_fields.remove("use_srv");
            }
            if !fill.mongo_additional_hosts.is_empty() {
                self.extra_fields.insert(
                    "additional_hosts".into(),
                    fill.mongo_additional_hosts.join(", "),
                );
            }
            for (key, val) in [
                ("auth_source", &fill.mongo_auth_source),
                ("replica_set", &fill.mongo_replica_set),
                ("read_preference", &fill.mongo_read_preference),
            ] {
                if let Some(v) = val {
                    self.extra_fields.insert(key.into(), v.clone());
                }
            }
        }
        if fill.engine.spec().options_kind == EngineOptionsKind::Redis {
            let mut values =
                [KvTopology::Standalone.id().into(), "".into(), "".into(), "false".into()];
            if let Some(EngineOptions::Redis { topology, extra_nodes, sentinel_master, .. }) =
                &fill.redis_options
            {
                values[0] = topology.id().into();
                values[1] = extra_nodes.join(", ");
                values[2] = sentinel_master.clone().unwrap_or_default();
                if let (KvTopology::Sentinel, Some(auth)) = (topology, sentinel_uses_auth) {
                    values[3] = auth;
                }
            }
            self.extra_fields.extend(REDIS_URL_FIELDS.map(String::from).into_iter().zip(values));
            self.extra_fields.extend(key_separator.map(|text| ("key_separator".into(), text)));
        }
        if fill.tls {
            self.tls_enabled = true;
        }
        if let Some(ssh) = &fill.ssh {
            self.tunnel_mode = TunnelMode::Ssh;
            set(&mut self.ssh_host, &ssh.host);
            if let Some(port) = ssh.port {
                self.ssh_port = port.to_string();
            }
            set(&mut self.ssh_username, &ssh.username);
            set(&mut self.ssh_password, &ssh.password);
            set(&mut self.ssh_key_path, &ssh.key_path);
            set(&mut self.ssh_passphrase, &ssh.passphrase);
            if ssh.key_path.is_some() {
                self.ssh_auth = SshAuth::PrivateKey;
            } else if ssh.password.is_some() {
                self.ssh_auth = SshAuth::Password;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use manta_core::connection::EngineOptions;
    use manta_core::keyvalue::KvTopology;

    #[test]
    fn unsupported_url_error_mentions_all_engines() {
        let msg = UrlError::Unsupported("oracle".into()).to_string();
        for needle in [
            "PostgreSQL",
            "MySQL",
            "MariaDB",
            "SQLite",
            "DuckDB",
            "ClickHouse",
            "MSSQL",
            "Redis",
            "Valkey",
            "KeyDB",
            "Dragonfly",
            "MongoDB",
        ] {
            assert!(msg.contains(needle), "missing {needle} in: {msg}");
        }
    }

    fn cfg(engine: EngineKind) -> manta_core::connection::ConnectionConfig {
        manta_core::connection::ConnectionConfig::new("x", engine, manta_core::connection::EnvTag::Local)
    }

    #[test]
    fn copy_text_server_has_no_credentials() {
        let mut c = cfg(EngineKind::Postgres);
        c.host = Some("db".into());
        c.port = Some(5432);
        c.username = Some("u".into());
        c.default_database = Some("app".into());
        let text = copy_text(&c).unwrap();
        assert_eq!(text, "postgresql://db:5432/app");
        assert!(!text.contains("u@"));
    }

    #[test]
    fn copy_text_file_engine_is_path() {
        let mut c = cfg(EngineKind::Sqlite);
        c.file_path = Some("/tmp/a.db".into());
        assert_eq!(copy_text(&c).as_deref(), Some("/tmp/a.db"));
    }

    #[test]
    fn copy_text_blank_host_is_none() {
        assert_eq!(copy_text(&cfg(EngineKind::Postgres)), None);
    }

    #[test]
    fn connection_url_and_parse_for_engine_cover_all_engines_via_spec() {
        for &engine in EngineKind::ALL {
            let mut f = ConnectionForm::new(engine);
            f.host = "db.internal".into();
            f.database = "app".into();
            f.file_path = "/tmp/test.db".into();
            if form_kind(engine) == FormKind::Server {
                let built = connection_url(&f).expect("server engine builds url");
                let parsed = parse_for_engine(&built, engine).expect("built url parses back");
                assert_eq!(parsed.engine, engine);
                assert_eq!(parsed.host.as_deref(), Some("db.internal"));
            } else {
                assert_eq!(connection_url(&f), None);
            }
        }
        assert_eq!(
            parse_for_engine("mongodb://h/app", EngineKind::Redis).err(),
            Some(UrlError::WrongEngine(EngineKind::Redis))
        );
        assert_eq!(
            parse_for_engine("redis://h/0", EngineKind::MongoDb).err(),
            Some(UrlError::WrongEngine(EngineKind::MongoDb))
        );
    }

    #[test]
    fn parses_mongodb_srv_and_multihost_urls() {
        let srv = parse_connection_url(
            "mongodb+srv://alice:s3cr3t@cluster0.example.net/shop?authSource=admin&readPreference=secondaryPreferred",
        )
        .unwrap();
        assert_eq!(srv.engine, EngineKind::MongoDb);
        assert!(srv.tls);
        assert!(srv.mongo_use_srv);
        assert_eq!(srv.host.as_deref(), Some("cluster0.example.net"));
        assert_eq!(srv.port, None);
        assert_eq!(srv.database.as_deref(), Some("shop"));
        assert_eq!(srv.mongo_auth_source.as_deref(), Some("admin"));
        assert_eq!(
            srv.mongo_read_preference.as_deref(),
            Some("secondaryPreferred")
        );

        let multi = parse_connection_url(
            "mongodb://u:p@h1.internal:27017,h2.internal:27018/app?replicaSet=rs0&authSource=admin&tls=true",
        )
        .unwrap();
        assert_eq!(multi.engine, EngineKind::MongoDb);
        assert!(!multi.mongo_use_srv);
        assert_eq!(multi.host.as_deref(), Some("h1.internal"));
        assert_eq!(multi.port, Some(27017));
        assert_eq!(multi.mongo_additional_hosts, vec!["h2.internal:27018"]);
        assert_eq!(multi.mongo_replica_set.as_deref(), Some("rs0"));
        assert_eq!(multi.mongo_auth_source.as_deref(), Some("admin"));
        assert!(multi.tls);

        // Round-trip via ConnectionForm::apply_url and connection_url
        let mut srv_form = ConnectionForm::new(EngineKind::MongoDb);
        srv_form.apply_url(&srv);
        let srv_url = connection_url(&srv_form).unwrap();
        assert_eq!(
            srv_url,
            "mongodb+srv://cluster0.example.net/shop?authSource=admin&readPreference=secondaryPreferred"
        );

        let mut multi_form = ConnectionForm::new(EngineKind::MongoDb);
        multi_form.apply_url(&multi);
        let multi_url = connection_url(&multi_form).unwrap();
        assert_eq!(
            multi_url,
            "mongodb://h1.internal:27017,h2.internal:27018/app?replicaSet=rs0&authSource=admin&tls=true"
        );

        // Switching an existing multi-host form to mongodb+srv:// clears stale additional_hosts
        multi_form.apply_url(&srv);
        assert!(multi_form.extra_fields.get("additional_hosts").is_none());
        assert_eq!(
            multi_form.extra_fields.get("use_srv").map(String::as_str),
            Some("true")
        );
    }

    #[test]
    fn validate_host_port_rejects_whitespace_and_unbracketed_multi_colon() {
        assert!(validate_host_port("h2.internal:27018").is_ok());
        assert!(validate_host_port("h2.internal").is_ok());
        assert!(validate_host_port("[::1]:27018").is_ok());
        assert!(validate_host_port("[::1]").is_ok());

        for bad in [
            "a:b:c",
            "h2 bad:27017",
            "[::1 ]:27017",
            "h2.internal:27017/evil",
            "user@h2.internal:27017",
            "h2.internal:27017?tls=false",
            "h2.internal:27017#frag",
            "h2.internal:0",
            "h2.internal:notaport",
            ":27017",
        ] {
            assert!(
                validate_host_port(bad).is_err(),
                "expected validate_host_port to reject `{bad}`"
            );
        }

        assert!(parse_connection_url("mongodb://h1:27017,a:b:c/app").is_err());
        assert!(parse_connection_url("mongodb://h1:27017,h2 bad:27017/app").is_err());
    }

    /// The form that `text` fills, and the URL that it gives back.
    fn paste_redis(form: &mut ConnectionForm, text: &str) -> String {
        let fill = parse_for_engine(text, EngineKind::Redis).unwrap_or_else(|e| panic!("{e}"));
        form.apply_url(&fill);
        connection_url(form).unwrap()
    }

    fn redis_options(form: &ConnectionForm) -> Option<EngineOptions> {
        let mut form = form.clone();
        form.name = "cache".into();
        form.to_config_and_secrets().expect("a valid form").0.engine_options
    }

    #[test]
    fn cluster_url_round_trip() {
        let mut form = ConnectionForm::new(EngineKind::Redis);
        let url = paste_redis(
            &mut form,
            "rediss://u:p@h1:6379/0?topology=cluster&nodes=h2:6379,h3:6380",
        );
        assert_eq!(url, "rediss://h1:6379/0?topology=cluster&nodes=h2:6379,h3:6380");
        assert_eq!((form.username.as_str(), form.password.as_str()), ("u", "p"));
        let options = redis_options(&form);
        assert_eq!(
            options,
            Some(EngineOptions::Redis {
                topology: KvTopology::Cluster,
                extra_nodes: vec!["h2:6379".into(), "h3:6380".into()],
                sentinel_master: None,
                sentinel_uses_auth: false,
                key_separator: None,
            })
        );
        let mut again = ConnectionForm::new(EngineKind::Redis);
        assert_eq!(paste_redis(&mut again, &url), url);
        assert_eq!(redis_options(&again), options);
        assert!(again.tls_enabled);

        let ipv6 = "redis://[::1]:7000/0?topology=cluster&nodes=[::2]:7001,h3";
        assert_eq!(paste_redis(&mut ConnectionForm::new(EngineKind::Redis), ipv6), ipv6);
        form.name = "cache".into();
        let saved = form.to_config_and_secrets().unwrap().0;
        assert_eq!(copy_text(&saved).as_deref(), Some(&*url));
    }

    #[test]
    fn redis_url_pasted_into_a_valkey_form_keeps_valkey() {
        for (engine, scheme) in [
            (EngineKind::Valkey, "valkey"),
            (EngineKind::KeyDb, "keydb"),
            (EngineKind::Dragonfly, "dragonfly"),
        ] {
            let mut form = ConnectionForm::new(engine);
            for (pasted, copied) in [("redis://h:7000/2", ""), ("rediss://h:7000/2", "s")] {
                form.apply_url(&parse_for_engine(pasted, engine).unwrap());
                assert_eq!(form.engine, engine);
                let url = format!("{scheme}{copied}://h:7000/2");
                assert_eq!(connection_url(&form).as_deref(), Some(&*url));
                let back = parse_for_engine(&url, EngineKind::Redis).unwrap();
                assert_eq!((back.engine, back.tls), (EngineKind::Redis, form.tls_enabled));
            }
            assert!(parse_for_engine("mongodb://h", engine).is_err());
        }
    }

    #[test]
    fn a_cluster_url_in_a_form_without_clusters_is_kept_with_a_notice() {
        let url = "redis://h:7000/0?topology=cluster&nodes=h2:7000";
        let mut form = ConnectionForm::new(EngineKind::Dragonfly);
        assert_eq!(form.topology_notice(), None);
        form.apply_url(&parse_for_engine(url, EngineKind::Dragonfly).unwrap());
        let notice = form.topology_notice().unwrap();
        assert!(notice.starts_with("Cluster is not supported for this engine."), "{notice}");
        let topology = &EngineKind::Dragonfly.spec().server_extra_fields[0];
        assert!(form.shows_extra_field(topology));
        form.choose("topology", "standalone");
        assert!(!form.shows_extra_field(topology));
        assert_eq!(form.topology_notice(), None);
    }

    #[test]
    fn sentinel_url_round_trip() {
        let mut form = ConnectionForm::new(EngineKind::Redis);
        let url = "redis://s1:26379/2?topology=sentinel&master=my%20master%26co&nodes=s2:26379,s3";
        assert_eq!(paste_redis(&mut form, url), url);
        assert_eq!(
            redis_options(&form),
            Some(EngineOptions::Redis {
                topology: KvTopology::Sentinel,
                extra_nodes: vec!["s2:26379".into(), "s3".into()],
                sentinel_master: Some("my master&co".into()),
                sentinel_uses_auth: false,
                key_separator: None,
            })
        );
        // Sentinels listen on another port than servers.
        let fill = parse_connection_url("redis://s1?topology=Sentinel&master=m").unwrap();
        assert_eq!(fill.port, Some(26379));
    }

    #[test]
    fn a_redis_url_without_topology_leaves_no_old_nodes() {
        let mut form = ConnectionForm::new(EngineKind::Redis);
        form.extra_fields.insert("key_separator".into(), "/".into());
        form.extra_fields.insert("sentinel_uses_auth".into(), "true".into());
        paste_redis(&mut form, "redis://h1/0?topology=sentinel&master=m&nodes=h2");
        // Only for the Sentinels that it was typed for.
        assert_eq!(form.extra_fields["sentinel_uses_auth"], "false");
        form.extra_fields.insert("sentinel_uses_auth".into(), "true".into());
        paste_redis(&mut form, "redis://h1/1?topology=sentinel&master=m2&nodes=h2");
        assert_eq!(form.extra_fields["sentinel_uses_auth"], "true");
        paste_redis(&mut form, "redis://h1/0?topology=cluster&nodes=h3");
        assert_eq!(form.extra_fields["sentinel_master"], "");
        assert_eq!(form.extra_fields["sentinel_uses_auth"], "false");
        assert_eq!(form.extra_fields["extra_nodes"], "h3");
        let url = paste_redis(&mut form, "redis://h9:6379/1?client_name=x&nodes=h8&master=m");
        assert_eq!(url, "redis://h9:6379/1");
        assert_eq!(
            redis_options(&form),
            Some(EngineOptions::Redis {
                topology: KvTopology::Standalone,
                extra_nodes: Vec::new(),
                sentinel_master: None,
                sentinel_uses_auth: false,
                key_separator: Some("/".into()),
            })
        );
    }

    #[test]
    fn a_redis_url_that_cannot_work_says_why() {
        for (url, part) in [
            ("redis://h1?topology=foo", "“foo”"),
            ("redis://h1/1?topology=cluster", "database 0"),
            ("redis://h1?topology=sentinel", "master name"),
            ("redis://h1?topology=cluster&nodes=h2:x", "“h2:x”"),
            ("redis+ssh://h1?topology=cluster&ssh=ops@bastion", "SSH tunnel"),
        ] {
            let error = parse_connection_url(url).err().expect(url).to_string();
            assert!(error.contains(part), "{error}");
        }
        // It names the engine of the form and not the one of the scheme.
        let url = "redis://h1/1?topology=cluster";
        let error = parse_for_engine(url, EngineKind::Valkey).err().unwrap().to_string();
        assert!(error.contains("Valkey Cluster") && error.contains("database 0"), "{error}");
        let wrong = Some(UrlError::WrongEngine(EngineKind::Postgres));
        assert_eq!(parse_for_engine(url, EngineKind::Postgres).err(), wrong);
        for node in ["u:secret@h2", "u:$secret@h2"] {
            let url = format!("redis://h1?topology=cluster&nodes={node}");
            let error = parse_connection_url(&url).err().expect(&url).to_string();
            assert!(!error.contains("secret"), "{error}");
        }
        // From a file that somebody edited.
        let mut form = ConnectionForm::new(EngineKind::Redis);
        form.host = "h1".into();
        form.extra_fields.insert("topology".into(), "cluster".into());
        form.extra_fields.insert("extra_nodes".into(), "u:secret@h2, h3".into());
        let url = connection_url(&form).unwrap();
        assert!(url.ends_with("?topology=cluster&nodes=h3"), "{url}");
        // Not a setting of another engine.
        assert!(parse_connection_url("postgres://h1/app?topology=foo").is_ok());
    }
}
