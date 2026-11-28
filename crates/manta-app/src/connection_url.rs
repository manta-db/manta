//! "Paste a connection URL": parses `postgres://user:pass@host:5432/db`-style URLs (and
//! `sqlite:` paths) into the parts that fill the connection form.

use std::fmt;

use manta_core::connection::EngineKind;
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, percent_decode_str, utf8_percent_encode};

use crate::form::{ConnectionForm, FormKind, engine_label, form_kind};

/// What a database name keeps unescaped in a URL path (RFC 3986 unreserved).
const PATH_KEEP: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');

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
    /// The URL asks for TLS (`sslmode=require`, `ssl=true`, ...).
    pub tls: bool,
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
}

impl fmt::Display for UrlError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotAUrl => {
                f.write_str("Not a connection URL (e.g. postgres://user@host:5432/db)")
            }
            Self::Unsupported(scheme) => write!(
                f,
                "“{scheme}” URLs are not supported — PostgreSQL, MySQL, MariaDB and SQLite URLs \
                 are supported"
            ),
            Self::MissingPath => f.write_str("The SQLite URL has no file path"),
            Self::BadPort => f.write_str("Port must be 1-65535"),
            Self::WrongEngine(engine) => write!(
                f,
                "Not a {} URL ({}://…)",
                engine_label(*engine),
                url_scheme(*engine).unwrap_or("?")
            ),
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

pub fn parse_connection_url(text: &str) -> Result<UrlFill, UrlError> {
    let text = text.trim();
    // A JDBC URL is the plain URL behind a `jdbc:` prefix.
    let text = match text.get(..5) {
        Some(prefix) if prefix.eq_ignore_ascii_case("jdbc:") => &text[5..],
        _ => text,
    };
    let scheme = scheme(text).ok_or(UrlError::NotAUrl)?;
    let engine = match scheme.as_str() {
        "postgres" | "postgresql" => EngineKind::Postgres,
        "mysql" => EngineKind::MySql,
        "mariadb" => EngineKind::MariaDb,
        "sqlite" | "file" => return parse_file_url(&text[scheme.len() + 1..]),
        // `user:pass@host` and the like: without `//` the "scheme" is not one.
        _ if !text[scheme.len() + 1..].starts_with("//") => return Err(UrlError::NotAUrl),
        _ => return Err(UrlError::Unsupported(scheme)),
    };
    if !text[scheme.len() + 1..].starts_with("//") {
        return Err(UrlError::NotAUrl);
    }
    let url = url::Url::parse(text).map_err(|e| match e {
        url::ParseError::InvalidPort => UrlError::BadPort,
        _ => UrlError::NotAUrl,
    })?;
    let port = match url.port() {
        Some(0) => return Err(UrlError::BadPort),
        port => port,
    };
    let host = url
        .host_str()
        .map(|h| h.trim_start_matches('[').trim_end_matches(']').to_string())
        .and_then(non_empty);
    let tls = url.query_pairs().any(|(key, value)| {
        let value = value.to_ascii_lowercase();
        match key.as_ref() {
            "sslmode" => matches!(value.as_str(), "require" | "verify-ca" | "verify-full"),
            "ssl" => matches!(value.as_str(), "true" | "1"),
            _ => false,
        }
    });
    Ok(UrlFill {
        engine,
        host,
        port,
        username: non_empty(decode(url.username())),
        password: url.password().map(decode).and_then(non_empty),
        database: non_empty(decode(url.path().trim_start_matches('/'))),
        file_path: None,
        tls,
    })
}

/// The scheme a URL for `engine` is written with (servers with a driver only).
fn url_scheme(engine: EngineKind) -> Option<&'static str> {
    match engine {
        EngineKind::Postgres => Some("postgresql"),
        EngineKind::MySql => Some("mysql"),
        EngineKind::MariaDb => Some("mariadb"),
        _ => None,
    }
}

/// The URL of the form's server fields (`postgresql://host:port/db`), without username or
/// password. None for file engines or while Host is blank.
pub fn connection_url(form: &ConnectionForm) -> Option<String> {
    if form_kind(form.engine) != FormKind::Server {
        return None;
    }
    let scheme = url_scheme(form.engine)?;
    let host = form.host.trim();
    if host.is_empty() {
        return None;
    }
    let mut url = if host.contains(':') {
        format!("{scheme}://[{host}]")
    } else {
        format!("{scheme}://{host}")
    };
    let port = form.port.trim();
    if !port.is_empty() {
        url.push(':');
        url.push_str(port);
    }
    let database = form.database.trim();
    if !database.is_empty() {
        url.push('/');
        url.extend(utf8_percent_encode(database, PATH_KEEP));
    }
    Some(url)
}

/// Parses `text` as a URL for the form's `engine`. MySQL and MariaDB accept each other's
/// scheme; the fill then carries `engine`.
pub fn parse_for_engine(text: &str, engine: EngineKind) -> Result<UrlFill, UrlError> {
    let mut fill = parse_connection_url(text)?;
    let family = |e: EngineKind| match e {
        EngineKind::MariaDb => EngineKind::MySql,
        e => e,
    };
    if family(fill.engine) != family(engine) {
        return Err(UrlError::WrongEngine(engine));
    }
    fill.engine = engine;
    Ok(fill)
}

/// `rest` is what follows `sqlite:` / `file:`: `///abs/path`, `//rel.db` or `rel.db`,
/// optionally followed by `?options` (ignored).
fn parse_file_url(rest: &str) -> Result<UrlFill, UrlError> {
    let path = rest.split('?').next().unwrap_or_default();
    let path = path.strip_prefix("//").unwrap_or(path);
    let path = non_empty(decode(path)).ok_or(UrlError::MissingPath)?;
    Ok(UrlFill {
        engine: EngineKind::Sqlite,
        host: None,
        port: None,
        username: None,
        password: None,
        database: None,
        file_path: Some(path),
        tls: false,
    })
}

impl ConnectionForm {
    /// Fills the form from `fill`: switches the engine, overwrites only the fields the URL
    /// gave and keeps everything else typed (name, password the URL lacks, SSH, safety).
    /// TLS is only ever switched on.
    pub fn apply_url(&mut self, fill: &UrlFill) {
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
        if fill.tls {
            self.tls_enabled = true;
        }
    }
}
