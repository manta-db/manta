//! Deep link (`manta://`) and OS file-association launch argument parser.

use std::path::PathBuf;

use manta_core::connection::EngineKind;
use url::Url;

/// Action requested via a `manta://` URI or OS file-manager launch argument.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LaunchTarget {
    /// Opens a saved connection (matched by id or name), optional database, table, and/or SQL query.
    OpenConnection {
        connection: String,
        database: Option<String>,
        table: Option<String>,
        query: Option<String>,
    },
    /// Opens a local SQLite or DuckDB file directly (reusing or creating a local connection).
    OpenDatabaseFile { engine: EngineKind, path: PathBuf },
    /// Opens a standalone CSV/TSV/JSON/JSONL/XLSX file in Data Files mode (no DB needed).
    OpenDataFile { path: PathBuf },
    /// Opens a local `.sql` file in a Query tab.
    OpenSqlFile { path: PathBuf },
}

/// Parses a single CLI argument (`manta://...` URI or local file path) into a [`LaunchTarget`].
pub fn parse_launch_arg(arg: &str) -> Option<LaunchTarget> {
    let trimmed = arg.trim();
    if trimmed.is_empty() || trimmed.starts_with('-') {
        return None;
    }
    if trimmed
        .get(..8)
        .is_some_and(|p| p.eq_ignore_ascii_case("manta://"))
    {
        return parse_manta_uri(trimmed);
    }
    classify_file_path(PathBuf::from(trimmed))
}

/// Scans `args` (typically `std::env::args().skip(1)`) for the first supported launch target.
pub fn parse_launch_args<I, S>(args: I) -> Option<LaunchTarget>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    args.into_iter().find_map(|a| parse_launch_arg(a.as_ref()))
}

fn parse_manta_uri(raw: &str) -> Option<LaunchTarget> {
    let url = Url::parse(raw).ok()?;
    let host = url.host_str().unwrap_or("").to_ascii_lowercase();
    let mut connection = None;
    let mut database = None;
    let mut table = None;
    let mut query = None;
    let mut file_path = None;

    for (k, v) in url.query_pairs() {
        let val = v.trim();
        if val.is_empty() {
            continue;
        }
        match k.to_ascii_lowercase().as_str() {
            "connection" | "conn" | "id" | "name" => connection = Some(val.to_string()),
            "database" | "db" => database = Some(val.to_string()),
            "table" | "object" => table = Some(val.to_string()),
            "query" | "sql" => query = Some(v.into_owned()),
            "path" | "file" => file_path = Some(PathBuf::from(val)),
            _ => {}
        }
    }

    if host == "file"
        && let Some(p) = file_path
    {
        return classify_file_path(p);
    }

    if host == "connection" || host == "conn" {
        let seg = url.path().trim_matches('/');
        if !seg.is_empty() && connection.is_none() {
            let decoded = percent_encoding::percent_decode_str(seg)
                .decode_utf8_lossy()
                .into_owned();
            if !decoded.is_empty() {
                connection = Some(decoded);
            }
        }
    }

    connection.map(|connection| LaunchTarget::OpenConnection {
        connection,
        database,
        table,
        query,
    })
}

fn classify_file_path(path: PathBuf) -> Option<LaunchTarget> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())?;
    match ext.as_str() {
        "db" | "sqlite" | "sqlite3" => Some(LaunchTarget::OpenDatabaseFile {
            engine: EngineKind::Sqlite,
            path,
        }),
        "duckdb" | "ddb" => Some(LaunchTarget::OpenDatabaseFile {
            engine: EngineKind::DuckDb,
            path,
        }),
        "csv" | "tsv" | "json" | "jsonl" | "ndjson" | "xlsx" => {
            Some(LaunchTarget::OpenDataFile { path })
        }
        "sql" => Some(LaunchTarget::OpenSqlFile { path }),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_manta_deep_links_and_file_extensions() {
        assert_eq!(
            parse_launch_arg(
                "manta://open?connection=Staging%20PG&database=app&table=users&query=SELECT%201"
            ),
            Some(LaunchTarget::OpenConnection {
                connection: "Staging PG".into(),
                database: Some("app".into()),
                table: Some("users".into()),
                query: Some("SELECT 1".into()),
            })
        );

        assert_eq!(
            parse_launch_arg("manta://connection/prod-pg?db=core"),
            Some(LaunchTarget::OpenConnection {
                connection: "prod-pg".into(),
                database: Some("core".into()),
                table: None,
                query: None,
            })
        );

        assert_eq!(
            parse_launch_arg("/tmp/analytics.duckdb"),
            Some(LaunchTarget::OpenDatabaseFile {
                engine: EngineKind::DuckDb,
                path: PathBuf::from("/tmp/analytics.duckdb"),
            })
        );
        assert_eq!(
            parse_launch_arg("/tmp/orders.csv"),
            Some(LaunchTarget::OpenDataFile {
                path: PathBuf::from("/tmp/orders.csv"),
            })
        );
        assert_eq!(
            parse_launch_arg("/tmp/report.sql"),
            Some(LaunchTarget::OpenSqlFile {
                path: PathBuf::from("/tmp/report.sql"),
            })
        );
        assert_eq!(parse_launch_arg("--flag"), None);
    }
}
