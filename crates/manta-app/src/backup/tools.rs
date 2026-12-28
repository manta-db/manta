//! External database CLI tool discovery (`pg_dump`, `pg_restore`, `psql`, `mysqldump`,
//! `mariadb-dump`, `mysql`, `mariadb`) and pure command-spec construction reusing connection
//! SSH tunnel, TLS, and secret configuration.

use crate::i18n::tr;
use crate::trf;
use std::fmt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use manta_core::connection::{
    AccessMode, ConnectionConfig, EngineKind, EngineOptions, HttpAuthMode, ResolvedSecrets,
};
use manta_core::driver::DataModel;
use manta_core::keyvalue::KvTopology;
use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};

use super::dialect::{CliCommandContext, backup_dialect, interactive_cli_dialect};
use super::temp_secrets::TempSecretDir;
use super::{BackupFormat, BackupOptions, RestoreFormat, RestoreOptions};
use crate::connection_edit::classify_change;
use crate::form::default_port;
use crate::grid::split_object_ref;

/// External CLI tool roles used by backup/restore and interactive DB CLI terminals.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ToolKind {
    PgDump,
    PgRestore,
    Psql,
    MysqlDump,
    MysqlClient,
    Sqlite3,
    DuckDbCli,
    ClickHouseClient,
    TrinoCli,
    PrestoCli,
    SnowCli,
    BigQueryCli,
    DatabricksCli,
    MongoDump,
    MongoRestore,
    Mongosh,
    RedisCli,
    ValkeyCli,
    KeyDbCli,
}

fn is_mariadb_flavor(engine: EngineKind) -> bool {
    backup_dialect(engine)
        .as_supported()
        .and_then(|d| d.mysql_flavor())
        == Some(MysqlFlavor::MariaDb)
        || interactive_cli_dialect(engine)
            .as_supported()
            .and_then(|d| d.mysql_flavor())
            == Some(MysqlFlavor::MariaDb)
}

impl ToolKind {
    pub(super) fn display_name_for(self, is_mariadb: bool) -> &'static str {
        match (self, is_mariadb) {
            (Self::PgDump, _) => "pg_dump",
            (Self::PgRestore, _) => "pg_restore",
            (Self::Psql, _) => "psql",
            (Self::MysqlDump, true) => "mariadb-dump / mysqldump",
            (Self::MysqlDump, false) => "mysqldump",
            (Self::MysqlClient, true) => "mariadb / mysql",
            (Self::MysqlClient, false) => "mysql",
            (Self::Sqlite3, _) => "sqlite3",
            (Self::DuckDbCli, _) => "duckdb",
            (Self::ClickHouseClient, _) => "clickhouse-client",
            (Self::TrinoCli, _) => "trino",
            (Self::PrestoCli, _) => "presto",
            (Self::SnowCli, _) => "snow",
            (Self::BigQueryCli, _) => "bq",
            (Self::DatabricksCli, _) => "databricks",
            (Self::MongoDump, _) => "mongodump",
            (Self::MongoRestore, _) => "mongorestore",
            (Self::Mongosh, _) => "mongosh",
            (Self::RedisCli, _) => "redis-cli / valkey-cli",
            (Self::ValkeyCli, _) => "valkey-cli / redis-cli",
            (Self::KeyDbCli, _) => "keydb-cli / redis-cli",
        }
    }

    pub fn display_name(self, engine: EngineKind) -> &'static str {
        self.display_name_for(is_mariadb_flavor(engine))
    }

    pub(super) fn install_hint_for(self, is_mariadb: bool) -> &'static str {
        match (self, is_mariadb) {
            (Self::PgDump | Self::PgRestore | Self::Psql, _) => {
                tr("Install PostgreSQL client tools (e.g. `brew install libpq` or `apt install postgresql-client`) or set a custom binary path.")
            }
            (Self::MysqlDump | Self::MysqlClient, true) => {
                tr("Install MariaDB or MySQL client tools (e.g. `brew install mariadb` or `apt install mariadb-client`) or set a custom binary path.")
            }
            (Self::MysqlDump | Self::MysqlClient, false) => {
                tr("Install MySQL client tools (e.g. `brew install mysql-client` or `apt install mysql-client`) or set a custom binary path.")
            }
            (Self::Sqlite3, _) => {
                tr("Install the SQLite CLI (`brew install sqlite` or `apt install sqlite3`).")
            }
            (Self::DuckDbCli, _) => {
                tr("Install the DuckDB CLI (`brew install duckdb` or download from duckdb.org).")
            }
            (Self::ClickHouseClient, _) => {
                tr("Install ClickHouse client tools (e.g. `brew install clickhouse` or `curl https://clickhouse.com/ | sh`) or set a custom binary path.")
            }
            (Self::TrinoCli, _) => {
                tr("Install the Trino CLI (e.g. `brew install trino` or download from trino.io) or set a custom binary path.")
            }
            (Self::PrestoCli, _) => {
                tr("Install the Presto CLI (e.g. `brew install presto` or download from prestodb.io) or set a custom binary path.")
            }
            (Self::SnowCli, _) => {
                tr("Install the Snowflake CLI (`brew install snowflake-cli` or `pip install snowflake-cli`) or set a custom binary path.")
            }
            (Self::BigQueryCli, _) => {
                tr("Install the Google Cloud SDK (`brew install --cask google-cloud-sdk`) to get the `bq` CLI or set a custom binary path.")
            }
            (Self::DatabricksCli, _) => {
                tr("Install the Databricks CLI (`brew install databricks/tap/databricks`) or set a custom binary path.")
            }
            (Self::MongoDump | Self::MongoRestore, _) => {
                tr("Install MongoDB Database Tools (e.g. `brew install mongodb-database-tools` or download from mongodb.com/try/download/database-tools) or set a custom binary path.")
            }
            (Self::Mongosh, _) => {
                tr("Install MongoDB Shell (e.g. `brew install mongosh` or download from mongodb.com/try/download/shell) or set a custom binary path.")
            }
            (Self::RedisCli | Self::ValkeyCli, _) => {
                tr("Install `redis-cli` (e.g. `brew install redis` or `apt install redis-tools`) or `valkey-cli` (e.g. `dnf install valkey`).")
            }
            (Self::KeyDbCli, _) => {
                tr("Install `keydb-cli`, which comes with KeyDB, or `redis-cli` (e.g. `brew install redis` or `apt install redis-tools`).")
            }
        }
    }

    pub fn install_hint(self, engine: EngineKind) -> &'static str {
        self.install_hint_for(is_mariadb_flavor(engine))
    }

    pub(super) fn binary_names_for(self, is_mariadb: bool) -> &'static [&'static str] {
        match (self, is_mariadb) {
            (Self::PgDump, _) => &["pg_dump"],
            (Self::PgRestore, _) => &["pg_restore"],
            (Self::Psql, _) => &["psql"],
            (Self::MysqlDump, true) => &["mariadb-dump", "mysqldump"],
            (Self::MysqlDump, false) => &["mysqldump", "mariadb-dump"],
            (Self::MysqlClient, true) => &["mariadb", "mysql"],
            (Self::MysqlClient, false) => &["mysql", "mariadb"],
            (Self::Sqlite3, _) => &["sqlite3"],
            (Self::DuckDbCli, _) => &["duckdb"],
            (Self::ClickHouseClient, _) => &["clickhouse-client"],
            (Self::TrinoCli, _) => &["trino"],
            (Self::PrestoCli, _) => &["presto"],
            (Self::SnowCli, _) => &["snow"],
            (Self::BigQueryCli, _) => &["bq"],
            (Self::DatabricksCli, _) => &["databricks"],
            (Self::MongoDump, _) => &["mongodump"],
            (Self::MongoRestore, _) => &["mongorestore"],
            (Self::Mongosh, _) => &["mongosh"],
            (Self::RedisCli, _) => &["redis-cli", "valkey-cli"],
            (Self::ValkeyCli, _) => &["valkey-cli", "redis-cli"],
            (Self::KeyDbCli, _) => &["keydb-cli", "redis-cli"],
        }
    }
}

/// Interactive CLI tool role for `engine`, if supported.
pub fn interactive_cli_tool(engine: EngineKind) -> Option<ToolKind> {
    interactive_cli_dialect(engine)
        .as_supported()
        .map(|d| d.cli_tool())
}

/// True when the CLI of `engine` cannot open a Read-Only connection.
pub fn interactive_cli_refuses_read_only(engine: EngineKind) -> bool {
    interactive_cli_dialect(engine)
        .as_supported()
        .is_some_and(|d| d.read_only_refusal().is_some())
}

/// Why the CLI that is built from the settings `built` must not start, when the saved ones are
/// `now`. `None` for `now` means that the connection was deleted.
pub fn interactive_cli_launch_refusal(
    built: &ConnectionConfig,
    now: Option<&ConnectionConfig>,
) -> Option<&'static str> {
    let Some(now) = now else {
        return Some(tr("The connection was deleted."));
    };
    if let Some(reason) = now.kv_topology().unsupported(now.engine.spec().kv_topologies) {
        return Some(reason);
    }
    let change = classify_change(built, now, false);
    if now.access_mode == AccessMode::ReadOnly
        && let Some(reason) =
            interactive_cli_dialect(now.engine).as_supported().and_then(|d| d.read_only_refusal())
    {
        Some(reason)
    } else if change.became_read_only {
        Some(tr("The connection is now read-only. Open the CLI again."))
    } else if change.details {
        Some(tr("The connection settings have changed. Open the CLI again."))
    } else {
        None
    }
}

/// CLI flavor distinction for MySQL vs MariaDB SSL & dump flags.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MysqlFlavor {
    OracleMysql,
    MariaDb,
}

/// Probed external CLI executable metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolInfo {
    pub path: PathBuf,
    pub version_line: Option<String>,
    pub mysql_flavor: Option<MysqlFlavor>,
}

/// Environment variables scrubbed before launching database CLIs so ambient host
/// configuration can never override Manta's TLS, host, or credential settings.
const AMBIENT_ENV_SCRUB: &[&str] = &[
    "PGHOST",
    "PGHOSTADDR",
    "PGPORT",
    "PGUSER",
    "PGDATABASE",
    "PGPASSWORD",
    "PGPASSFILE",
    "PGSERVICE",
    "PGOPTIONS",
    "PGSSLMODE",
    "PGSSLROOTCERT",
    "PGSSLCERT",
    "PGSSLKEY",
    "MYSQL_PWD",
    "MYSQL_HOST",
    "MYSQL_TCP_PORT",
    "CLICKHOUSE_PASSWORD",
    "TRINO_PASSWORD",
    "PRESTO_PASSWORD",
    "SNOWFLAKE_PASSWORD",
    "SNOWFLAKE_TOKEN",
    "DATABRICKS_TOKEN",
    "DATABRICKS_HOST",
    "MANTA_MONGO_URI",
    "REDISCLI_AUTH",
    "VALKEYCLI_AUTH",
    "VALKEYCLI_USER",
];

/// Pure, testable process specification built before spawning a database CLI.
///
/// Custom `Debug` redacts all environment variable values so `PGPASSWORD` never appears in logs.
#[derive(Clone, PartialEq, Eq)]
pub struct CommandSpec {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub env_additions: Vec<(String, String)>,
    pub env_removals: Vec<String>,
}

impl fmt::Debug for CommandSpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let env_keys: Vec<&str> = self.env_additions.iter().map(|(k, _)| k.as_str()).collect();
        f.debug_struct("CommandSpec")
            .field("program", &self.program)
            .field("args", &self.args)
            .field("env_keys", &env_keys)
            .field("env_removals", &self.env_removals)
            .finish()
    }
}

impl CommandSpec {
    pub fn to_std_command(&self) -> Command {
        let mut cmd = Command::new(&self.program);
        cmd.args(&self.args);
        for k in &self.env_removals {
            cmd.env_remove(k);
        }
        for (k, v) in &self.env_additions {
            cmd.env(k, v);
        }
        cmd
    }
}

pub(super) fn default_env_removals() -> Vec<String> {
    AMBIENT_ENV_SCRUB.iter().map(|s| (*s).to_string()).collect()
}

/// Detects the required CLI tool on `PATH` or standard OS install directories, or probes
/// `custom_override` when supplied.
pub fn detect_tool(
    engine: EngineKind,
    kind: ToolKind,
    custom_override: Option<&Path>,
) -> Option<ToolInfo> {
    if let Some(custom) = custom_override
        && !custom.as_os_str().is_empty()
    {
        return is_executable_file(custom).then(|| probe_tool_info(custom.to_path_buf(), kind));
    }

    let names = kind.binary_names_for(is_mariadb_flavor(engine));

    let search_dirs = candidate_bin_dirs(kind);
    for name in names {
        let bin_name = exe_name(name);
        for dir in &search_dirs {
            let candidate = dir.join(&bin_name);
            if is_executable_file(&candidate) {
                return Some(probe_tool_info(candidate, kind));
            }
        }
    }
    None
}

/// [`detect_tool`] for the CLI tab of `cfg`. When the CLI must check the server's name, one that can
/// is taken before one that would be refused.
pub fn detect_interactive_cli(cfg: &ConnectionConfig, kind: ToolKind) -> Option<ToolInfo> {
    pick_interactive_cli(cfg, kind, |kind| detect_tool(cfg.engine, kind, None))
}

fn pick_interactive_cli(
    cfg: &ConnectionConfig,
    kind: ToolKind,
    detect: impl Fn(ToolKind) -> Option<ToolInfo>,
) -> Option<ToolInfo> {
    let found = detect(kind)?;
    let must_check = cfg.engine.spec().data_model == DataModel::KeyValue
        && cfg.tls.enabled
        && !cfg.tls.danger_accept_invalid_certs;
    if must_check && !redis_cli_checks_host_name(&found) {
        return detect(ToolKind::RedisCli).filter(redis_cli_checks_host_name).or(Some(found));
    }
    Some(found)
}

fn exe_name(base: &str) -> String {
    #[cfg(windows)]
    {
        format!("{base}.exe")
    }
    #[cfg(not(windows))]
    {
        base.to_string()
    }
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        (meta.permissions().mode() & 0o111) != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

fn candidate_bin_dirs(kind: ToolKind) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(path_var) = std::env::var_os("PATH") {
        dirs.extend(std::env::split_paths(&path_var));
    }
    let is_pg = matches!(kind, ToolKind::PgDump | ToolKind::PgRestore | ToolKind::Psql);

    #[cfg(target_os = "macos")]
    {
        dirs.push(PathBuf::from("/opt/homebrew/bin"));
        dirs.push(PathBuf::from("/usr/local/bin"));
        if is_pg {
            dirs.push(PathBuf::from("/opt/homebrew/opt/libpq/bin"));
            dirs.push(PathBuf::from("/usr/local/opt/libpq/bin"));
            dirs.push(PathBuf::from(
                "/Applications/Postgres.app/Contents/Versions/latest/bin",
            ));
            dirs.extend(versioned_child_bins(
                Path::new("/opt/homebrew/opt"),
                "postgresql@",
            ));
            dirs.extend(versioned_child_bins(
                Path::new("/usr/local/opt"),
                "postgresql@",
            ));
        } else {
            dirs.push(PathBuf::from("/opt/homebrew/opt/mysql-client/bin"));
            dirs.push(PathBuf::from("/opt/homebrew/opt/mariadb/bin"));
            dirs.push(PathBuf::from("/usr/local/opt/mysql-client/bin"));
            dirs.push(PathBuf::from("/usr/local/opt/mariadb/bin"));
        }
    }

    #[cfg(target_os = "linux")]
    {
        dirs.push(PathBuf::from("/usr/bin"));
        dirs.push(PathBuf::from("/usr/local/bin"));
        if is_pg {
            dirs.extend(versioned_child_bins(Path::new("/usr/lib/postgresql"), ""));
        }
    }

    #[cfg(target_os = "windows")]
    {
        if is_pg {
            dirs.extend(versioned_child_bins(
                Path::new(r"C:\Program Files\PostgreSQL"),
                "",
            ));
        } else {
            dirs.extend(versioned_child_bins(
                Path::new(r"C:\Program Files\MySQL"),
                "MySQL Server ",
            ));
            dirs.extend(versioned_child_bins(
                Path::new(r"C:\Program Files"),
                "MariaDB ",
            ));
        }
    }

    dirs
}

/// Scans `root` for subdirectories matching `prefix` + version, sorted numerically descending
/// (e.g. `17 > 16 > 9`) and returns `<entry>/bin`.
pub(crate) fn versioned_child_bins(root: &Path, prefix: &str) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(root) else {
        return Vec::new();
    };
    let mut found: Vec<(Vec<u64>, PathBuf)> = entries
        .filter_map(Result::ok)
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            let rest = name.strip_prefix(prefix)?;
            let bin = e.path().join("bin");
            if !bin.is_dir() {
                return None;
            }
            Some((parse_version_tuple(rest), bin))
        })
        .collect();
    found.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
    found.into_iter().map(|(_, p)| p).collect()
}

pub(crate) fn parse_version_tuple(s: &str) -> Vec<u64> {
    s.split(|c: char| !c.is_ascii_digit())
        .filter(|part| !part.is_empty())
        .filter_map(|part| part.parse::<u64>().ok())
        .collect()
}

fn probe_tool_info(path: PathBuf, kind: ToolKind) -> ToolInfo {
    let version_line = run_version_probe(&path);
    let mysql_flavor = match kind {
        ToolKind::MysqlDump | ToolKind::MysqlClient => {
            let name_is_maria = path
                .file_name()
                .is_some_and(|n| n.to_string_lossy().to_ascii_lowercase().contains("mariadb"));
            if name_is_maria {
                Some(MysqlFlavor::MariaDb)
            } else {
                version_line.as_deref().map(|v| {
                    if v.to_ascii_lowercase().contains("mariadb") {
                        MysqlFlavor::MariaDb
                    } else {
                        MysqlFlavor::OracleMysql
                    }
                })
            }
        }
        _ => None,
    };
    ToolInfo {
        path,
        version_line,
        mysql_flavor,
    }
}

fn run_version_probe(path: &Path) -> Option<String> {
    let mut child = Command::new(path)
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .ok()?;
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        if let Ok(Some(_)) = child.try_wait() {
            let out = child.wait_with_output().ok()?;
            let text = if !out.stdout.is_empty() {
                String::from_utf8_lossy(&out.stdout).into_owned()
            } else {
                String::from_utf8_lossy(&out.stderr).into_owned()
            };
            return text
                .lines()
                .map(str::trim)
                .find(|l| !l.is_empty())
                .map(str::to_string);
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

// --------------------------------------------------------------------------- Command Builders

/// Escapes a value for a double-quoted entry inside a MySQL `[client]` option file.
pub fn escape_mysql_option_value(val: &str) -> String {
    let mut out = String::with_capacity(val.len() + 2);
    out.push('"');
    for ch in val.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Formats a PostgreSQL table reference as a SQL double-quoted pattern for `pg_dump -t`,
/// preserving mixed-case identifiers and preventing `*`/`?` globbing.
pub fn format_pg_table_pattern(table_ref: &str) -> String {
    let (schema, table) = split_object_ref(EngineKind::Postgres, table_ref);
    let quote = |s: &str| format!("\"{}\"", s.replace('"', "\"\""));
    match schema {
        Some(sc) => format!("{}.{}", quote(sc), quote(table)),
        None => quote(table),
    }
}

/// Builds the [`CommandSpec`] for a PostgreSQL `pg_dump` backup.
pub fn build_pg_dump_command(
    tool: &ToolInfo,
    cfg: &ConnectionConfig,
    secrets: &ResolvedSecrets,
    database: &str,
    tunnel_port: Option<u16>,
    opts: &BackupOptions,
    temp_dir: &mut TempSecretDir,
) -> Result<CommandSpec, String> {
    let mut args = Vec::new();
    let mut env = Vec::new();
    append_pg_connection(cfg, secrets, database, tunnel_port, temp_dir, &mut args, &mut env)?;

    match opts.format {
        BackupFormat::PgCustom => args.push("-Fc".to_string()),
        BackupFormat::SqlPlain | BackupFormat::SqlGzip => args.push("-Fp".to_string()),
        BackupFormat::SqliteFile
        | BackupFormat::DuckDbFile
        | BackupFormat::MongoArchive
        | BackupFormat::MongoArchiveGzip
        | BackupFormat::KeyValueDump => {
            return Err(trf!("{format} format is not valid for PostgreSQL", format = opts.format.label()));
        }
    }

    if opts.include_schema && !opts.include_data {
        args.push("--schema-only".to_string());
    } else if !opts.include_schema && opts.include_data {
        args.push("--data-only".to_string());
    }
    if opts.add_drop && opts.include_schema {
        args.push("--clean".to_string());
        args.push("--if-exists".to_string());
    }
    args.push("--no-owner".to_string());
    args.push("--no-privileges".to_string());

    for table in &opts.tables {
        let trimmed = table.trim();
        if !trimmed.is_empty() {
            args.push("-t".to_string());
            args.push(format_pg_table_pattern(trimmed));
        }
    }

    Ok(CommandSpec {
        program: tool.path.clone(),
        args,
        env_additions: env,
        env_removals: default_env_removals(),
    })
}

/// Builds the [`CommandSpec`] for a PostgreSQL restore (`pg_restore` for archives, `psql` for SQL).
#[allow(clippy::too_many_arguments)]
pub fn build_pg_restore_command(
    tool: &ToolInfo,
    cfg: &ConnectionConfig,
    secrets: &ResolvedSecrets,
    database: &str,
    tunnel_port: Option<u16>,
    format: RestoreFormat,
    input_path: &Path,
    opts: &RestoreOptions,
    temp_dir: &mut TempSecretDir,
) -> Result<CommandSpec, String> {
    let mut args = Vec::new();
    let mut env = Vec::new();
    append_pg_connection(cfg, secrets, database, tunnel_port, temp_dir, &mut args, &mut env)?;

    match format {
        RestoreFormat::PgArchive => {
            args.push("--no-owner".to_string());
            args.push("--no-privileges".to_string());
            if opts.clean_before_restore {
                args.push("--clean".to_string());
                args.push("--if-exists".to_string());
            }
            if opts.stop_on_error {
                args.push("--exit-on-error".to_string());
            }
            if opts.single_transaction {
                args.push("--single-transaction".to_string());
            }
            args.push("--".to_string());
            args.push(input_path.display().to_string());
        }
        RestoreFormat::SqlPlain | RestoreFormat::SqlGzip => {
            args.push("--no-psqlrc".to_string());
            if opts.stop_on_error {
                args.push("-v".to_string());
                args.push("ON_ERROR_STOP=1".to_string());
            }
            if opts.single_transaction {
                // psql applies --single-transaction only to -c/-f input, so read stdin as `-f -`.
                args.push("--single-transaction".to_string());
                args.push("--file=-".to_string());
            }
        }
        RestoreFormat::SqliteFile
        | RestoreFormat::DuckDbFile
        | RestoreFormat::MongoArchive
        | RestoreFormat::MongoArchiveGzip
        | RestoreFormat::KeyValueDump => {
            return Err(trf!("{format} cannot be restored into PostgreSQL", format = format.label()));
        }
    }

    Ok(CommandSpec {
        program: tool.path.clone(),
        args,
        env_additions: env,
        env_removals: default_env_removals(),
    })
}

pub(super) fn append_pg_connection(
    cfg: &ConnectionConfig,
    secrets: &ResolvedSecrets,
    database: &str,
    tunnel_port: Option<u16>,
    temp_dir: &mut TempSecretDir,
    args: &mut Vec<String>,
    env: &mut Vec<(String, String)>,
) -> Result<(), String> {
    append_pg_connection_with_user(
        cfg,
        secrets,
        database,
        tunnel_port,
        "postgres",
        temp_dir,
        args,
        env,
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn append_pg_connection_with_user(
    cfg: &ConnectionConfig,
    secrets: &ResolvedSecrets,
    database: &str,
    tunnel_port: Option<u16>,
    default_user: &str,
    temp_dir: &mut TempSecretDir,
    args: &mut Vec<String>,
    env: &mut Vec<(String, String)>,
) -> Result<(), String> {
    let spec = cfg.engine.spec();
    let real_host = cfg
        .host
        .as_deref()
        .map(str::trim)
        .filter(|h| !h.is_empty())
        .or(spec.default_host)
        .unwrap_or("localhost");
    let port = tunnel_port.unwrap_or_else(|| {
        cfg.port
            .or_else(|| default_port(cfg.engine))
            .unwrap_or(5432)
    });
    let user = cfg
        .username
        .as_deref()
        .map(str::trim)
        .filter(|u| !u.is_empty())
        .unwrap_or(default_user);
    let resolved_db = if database.trim().is_empty() {
        cfg.default_database
            .as_deref()
            .map(str::trim)
            .filter(|d| !d.is_empty())
            .or(spec.implicit_default_database)
            .unwrap_or("")
    } else {
        database.trim()
    };

    args.push("-h".to_string());
    args.push(real_host.to_string());
    args.push("-p".to_string());
    args.push(port.to_string());
    args.push("-U".to_string());
    args.push(user.to_string());
    if !resolved_db.is_empty() {
        args.push(format!("--dbname={resolved_db}"));
    }

    if tunnel_port.is_some() {
        // Connect over loopback SSH tunnel while keeping `-h <real_host>` for TLS hostname verification.
        env.push(("PGHOSTADDR".to_string(), "127.0.0.1".to_string()));
    }
    if let Some(pw) = &secrets.password {
        env.push(("PGPASSWORD".to_string(), pw.clone()));
    }

    if !cfg.tls.enabled {
        env.push(("PGSSLMODE".to_string(), "disable".to_string()));
    } else if cfg.tls.danger_accept_invalid_certs {
        // Omit PGSSLROOTCERT so libpq does not verify against CA when invalid certs are explicitly allowed.
        env.push(("PGSSLMODE".to_string(), "require".to_string()));
    } else if let Some(ca) = &cfg.tls.ca_cert_path {
        env.push(("PGSSLMODE".to_string(), "verify-full".to_string()));
        env.push(("PGSSLROOTCERT".to_string(), ca.display().to_string()));
    } else {
        env.push(("PGSSLMODE".to_string(), "require".to_string()));
    }

    if cfg.tls.enabled {
        match (&cfg.tls.client_cert_path, &secrets.tls_client_key_pem) {
            (Some(cert), Some(key_pem)) => {
                let key_path = temp_dir.write_secret_file("pg-client.key", key_pem.as_bytes())?;
                env.push(("PGSSLCERT".to_string(), cert.display().to_string()));
                env.push(("PGSSLKEY".to_string(), key_path.display().to_string()));
            }
            (Some(_), None) => {
                return Err(
                    tr("TLS client certificate is configured, but no client key is stored").into(),
                );
            }
            (None, Some(_)) => {
                return Err(
                    tr("TLS client key is stored, but no client certificate path is configured").into(),
                );
            }
            (None, None) => {}
        }
    }
    Ok(())
}

fn oracle_mysql_supports_column_statistics(tool: &ToolInfo) -> bool {
    let Some(ver) = tool.version_line.as_deref() else {
        return true;
    };
    // `mysqldump  Ver 8.0.36 ...` vs `Ver 10.13 Distrib 5.7.44`
    !ver.contains("Distrib 5.")
}

/// Builds the [`CommandSpec`] for a MySQL / MariaDB backup (`mysqldump` / `mariadb-dump`).
#[allow(clippy::too_many_arguments)]
pub(super) fn build_mysql_dump_command_with_flavor(
    tool: &ToolInfo,
    cfg: &ConnectionConfig,
    secrets: &ResolvedSecrets,
    database: &str,
    tunnel_port: Option<u16>,
    opts: &BackupOptions,
    default_flavor: MysqlFlavor,
    temp_dir: &mut TempSecretDir,
) -> Result<CommandSpec, String> {
    if !matches!(opts.format, BackupFormat::SqlPlain | BackupFormat::SqlGzip) {
        return Err(tr("Only Plain SQL and Gzip SQL formats are supported for MySQL/MariaDB").into());
    }
    let flavor = tool.mysql_flavor.unwrap_or(default_flavor);
    let mut args = Vec::new();
    append_mysql_connection(cfg, secrets, tunnel_port, flavor, temp_dir, &mut args)?;

    if opts.single_transaction && opts.include_data {
        args.push("--single-transaction".to_string());
    }
    if opts.include_schema {
        args.push("--triggers".to_string());
        if opts.include_routines && opts.tables.is_empty() {
            args.push("--routines".to_string());
        }
    } else {
        // `mysqldump` enables `--triggers` by default; omit them in data-only dumps so restoring
        // over existing tables does not fail with "Trigger already exists".
        args.push("--skip-triggers".to_string());
    }
    if opts.include_schema && !opts.include_data {
        args.push("--no-data".to_string());
    } else if !opts.include_schema && opts.include_data {
        args.push("--no-create-info".to_string());
    }
    if opts.add_drop && opts.include_schema {
        args.push("--add-drop-table".to_string());
    } else {
        args.push("--skip-add-drop-table".to_string());
    }
    args.push("--default-character-set=utf8mb4".to_string());

    if flavor == MysqlFlavor::OracleMysql {
        if oracle_mysql_supports_column_statistics(tool) {
            args.push("--column-statistics=0".to_string());
        }
        args.push("--set-gtid-purged=OFF".to_string());
    }

    // Terminate options before positional `<database> [tables...]` to prevent `-` injection.
    args.push("--".to_string());
    args.push(database.to_string());
    for table in &opts.tables {
        let (_, clean_table) = split_object_ref(cfg.engine, table.trim());
        if !clean_table.is_empty() {
            args.push(clean_table.to_string());
        }
    }

    Ok(CommandSpec {
        program: tool.path.clone(),
        args,
        env_additions: Vec::new(),
        env_removals: default_env_removals(),
    })
}

/// Builds the [`CommandSpec`] for a MySQL / MariaDB backup (`mysqldump` / `mariadb-dump`).
pub fn build_mysql_dump_command(
    tool: &ToolInfo,
    cfg: &ConnectionConfig,
    secrets: &ResolvedSecrets,
    database: &str,
    tunnel_port: Option<u16>,
    opts: &BackupOptions,
    temp_dir: &mut TempSecretDir,
) -> Result<CommandSpec, String> {
    let default_flavor = backup_dialect(cfg.engine)
        .as_supported()
        .and_then(|d| d.mysql_flavor())
        .unwrap_or(MysqlFlavor::OracleMysql);
    build_mysql_dump_command_with_flavor(
        tool,
        cfg,
        secrets,
        database,
        tunnel_port,
        opts,
        default_flavor,
        temp_dir,
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn build_mysql_restore_command_with_flavor(
    tool: &ToolInfo,
    cfg: &ConnectionConfig,
    secrets: &ResolvedSecrets,
    database: &str,
    tunnel_port: Option<u16>,
    format: RestoreFormat,
    opts: &RestoreOptions,
    default_flavor: MysqlFlavor,
    temp_dir: &mut TempSecretDir,
) -> Result<CommandSpec, String> {
    if !matches!(format, RestoreFormat::SqlPlain | RestoreFormat::SqlGzip) {
        return Err(tr("Only SQL scripts can be restored into MySQL/MariaDB").into());
    }
    let flavor = tool.mysql_flavor.unwrap_or(default_flavor);
    let mut args = Vec::new();
    append_mysql_connection(cfg, secrets, tunnel_port, flavor, temp_dir, &mut args)?;
    args.push("--default-character-set=utf8mb4".to_string());
    if !opts.stop_on_error {
        args.push("--force".to_string());
    }
    args.push(format!("--database={database}"));

    Ok(CommandSpec {
        program: tool.path.clone(),
        args,
        env_additions: Vec::new(),
        env_removals: default_env_removals(),
    })
}

/// Builds the [`CommandSpec`] for a MySQL / MariaDB restore (`mysql` / `mariadb`).
#[allow(clippy::too_many_arguments)]
pub fn build_mysql_restore_command(
    tool: &ToolInfo,
    cfg: &ConnectionConfig,
    secrets: &ResolvedSecrets,
    database: &str,
    tunnel_port: Option<u16>,
    format: RestoreFormat,
    opts: &RestoreOptions,
    temp_dir: &mut TempSecretDir,
) -> Result<CommandSpec, String> {
    let default_flavor = backup_dialect(cfg.engine)
        .as_supported()
        .and_then(|d| d.mysql_flavor())
        .unwrap_or(MysqlFlavor::OracleMysql);
    build_mysql_restore_command_with_flavor(
        tool,
        cfg,
        secrets,
        database,
        tunnel_port,
        format,
        opts,
        default_flavor,
        temp_dir,
    )
}

/// Builds an interactive CLI [`CommandSpec`] (`psql`, `mysql`/`mariadb`, `sqlite3`, `duckdb`)
/// wired to `cfg`'s active database, TLS settings, credentials, and optional SSH tunnel port.
pub fn build_interactive_cli_command(
    tool: &ToolInfo,
    cfg: &ConnectionConfig,
    secrets: &ResolvedSecrets,
    database: &str,
    tunnel_port: Option<u16>,
    temp_dir: &mut TempSecretDir,
) -> Result<CommandSpec, String> {
    let dialect = interactive_cli_dialect(cfg.engine)
        .as_supported()
        .ok_or_else(|| {
            trf!("Interactive CLI terminal is not supported for {engine}", engine = format!("{:?}", cfg.engine))
        })?;
    let mut ctx = CliCommandContext {
        tool,
        cfg,
        secrets,
        database,
        tunnel_port,
        temp_dir,
    };
    dialect.build_cli_command(&mut ctx)
}

/// Resolves the target TCP port for opening a tunnel ahead of an interactive CLI session.
pub fn interactive_cli_remote_port(cfg: &ConnectionConfig) -> Option<u16> {
    interactive_cli_dialect(cfg.engine)
        .as_supported()
        .and_then(|d| d.remote_port(cfg))
}

pub(super) fn clickhouse_native_port(cfg: &ConnectionConfig) -> u16 {
    if let Some(EngineOptions::ClickHouse {
        native_port: Some(port),
    }) = cfg.engine_options
    {
        return port;
    }
    if cfg.tls.enabled { 9440 } else { 9000 }
}

fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c => out.push(c),
        }
    }
    out
}

pub(super) fn append_clickhouse_connection(
    cfg: &ConnectionConfig,
    secrets: &ResolvedSecrets,
    database: &str,
    tunnel_port: Option<u16>,
    temp_dir: &mut TempSecretDir,
    args: &mut Vec<String>,
) -> Result<(), String> {
    let (host, port) = match tunnel_port {
        Some(lp) => ("127.0.0.1", lp),
        None => (
            cfg.host
                .as_deref()
                .map(str::trim)
                .filter(|h| !h.is_empty())
                .unwrap_or("127.0.0.1"),
            clickhouse_native_port(cfg),
        ),
    };
    args.push("--host".to_string());
    args.push(host.to_string());
    args.push("--port".to_string());
    args.push(port.to_string());
    if cfg.tls.enabled {
        args.push("--secure".to_string());
    }
    if let Some(user) = cfg
        .username
        .as_deref()
        .map(str::trim)
        .filter(|u| !u.is_empty())
    {
        args.push("--user".to_string());
        args.push(user.to_string());
    }
    let db = database.trim();
    if !db.is_empty() {
        args.push("--database".to_string());
        args.push(db.to_string());
    }
    if cfg.access_mode == AccessMode::ReadOnly {
        args.push("--readonly=1".to_string());
    }

    let mut ssl_client_xml = String::new();
    if cfg.tls.enabled {
        match (&cfg.tls.client_cert_path, &secrets.tls_client_key_pem) {
            (Some(cert), Some(key_pem)) => {
                let key_path = temp_dir.write_secret_file(
                    &format!("clickhouse-client-{}.key", uuid::Uuid::new_v4()),
                    key_pem.as_bytes(),
                )?;
                ssl_client_xml.push_str(&format!(
                    "<certificateFile>{}</certificateFile>",
                    xml_escape(&cert.display().to_string())
                ));
                ssl_client_xml.push_str(&format!(
                    "<privateKeyFile>{}</privateKeyFile>",
                    xml_escape(&key_path.display().to_string())
                ));
            }
            (Some(_), None) => {
                return Err(
                    tr("TLS client certificate is configured, but no client key is stored").into(),
                );
            }
            (None, Some(_)) => {
                return Err(
                    tr("TLS client key is stored, but no client certificate path is configured").into(),
                );
            }
            (None, None) => {}
        }

        if cfg.tls.danger_accept_invalid_certs {
            ssl_client_xml.push_str(
                "<verificationMode>none</verificationMode>\
                 <invalidCertificateHandler><name>AcceptCertificateHandler</name></invalidCertificateHandler>",
            );
        } else if let Some(ca) = &cfg.tls.ca_cert_path {
            ssl_client_xml.push_str(&format!(
                "<loadDefaultCAFile>false</loadDefaultCAFile>\
                 <caConfig>{}</caConfig>\
                 <verificationMode>{}</verificationMode>",
                xml_escape(&ca.display().to_string()),
                if tunnel_port.is_some() {
                    "relaxed"
                } else {
                    "strict"
                }
            ));
        } else if tunnel_port.is_some() {
            ssl_client_xml.push_str("<verificationMode>relaxed</verificationMode>");
        }
    }

    let password_xml = secrets
        .password
        .as_ref()
        .map(|pw| format!("<password>{}</password>", xml_escape(pw)))
        .unwrap_or_default();

    if !password_xml.is_empty() || !ssl_client_xml.is_empty() {
        let ssl_section = if ssl_client_xml.is_empty() {
            String::new()
        } else {
            format!("<openSSL><client>{ssl_client_xml}</client></openSSL>")
        };
        let xml = format!("<config>{password_xml}{ssl_section}</config>\n");
        let cfg_path = temp_dir.write_secret_file(
            &format!("clickhouse-client-{}.xml", uuid::Uuid::new_v4()),
            xml.as_bytes(),
        )?;
        args.push(format!("--config-file={}", cfg_path.display()));
    }

    Ok(())
}

fn validate_cli_value<'a>(field: &str, value: &'a str) -> Result<&'a str, String> {
    let trimmed = value.trim();
    if trimmed.chars().any(char::is_control) {
        return Err(trf!("{field} contains disallowed control characters", field = field));
    }
    Ok(trimmed)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn append_trino_presto_connection(
    cfg: &ConnectionConfig,
    secrets: &ResolvedSecrets,
    database: &str,
    tunnel_port: Option<u16>,
    password_env_var: &str,
    args: &mut Vec<String>,
    env: &mut Vec<(String, String)>,
) -> Result<(), String> {
    let spec = cfg.engine.spec();
    let (raw_host, port) = match tunnel_port {
        Some(lp) => ("127.0.0.1", lp),
        None => (
            cfg.host
                .as_deref()
                .map(str::trim)
                .filter(|h| !h.is_empty())
                .or(spec.default_host)
                .unwrap_or("127.0.0.1"),
            cfg.port
                .or_else(|| default_port(cfg.engine))
                .unwrap_or(8080),
        ),
    };
    let host = validate_cli_value(tr("Host"), raw_host)?;
    if host
        .chars()
        .any(|c| c.is_whitespace() || matches!(c, '/' | '@' | '?' | '#'))
    {
        return Err(tr("Host contains disallowed whitespace or URL delimiter characters").into());
    }
    let scheme = if cfg.tls.enabled { "https" } else { "http" };
    let host_fmt = if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]")
    } else {
        host.to_string()
    };
    args.push(format!("--server={scheme}://{host_fmt}:{port}"));

    let raw_user = cfg
        .username
        .as_deref()
        .map(str::trim)
        .filter(|u| !u.is_empty())
        .unwrap_or("manta");
    let user = validate_cli_value(tr("Username"), raw_user)?;
    args.push(format!("--user={user}"));

    let (opt_catalog, opt_schema, auth_mode) = match &cfg.engine_options {
        Some(EngineOptions::TrinoPresto {
            catalog,
            schema,
            auth_mode,
        }) => (
            catalog.as_deref().map(str::trim).filter(|s| !s.is_empty()),
            schema.as_deref().map(str::trim).filter(|s| !s.is_empty()),
            *auth_mode,
        ),
        _ => (None, None, HttpAuthMode::None),
    };

    let catalog = if !database.trim().is_empty() {
        Some(database.trim())
    } else {
        opt_catalog.or_else(|| {
            cfg.default_database
                .as_deref()
                .map(str::trim)
                .filter(|d| !d.is_empty())
        })
    };
    if let Some(cat) = catalog {
        let cat = validate_cli_value(tr("Catalog"), cat)?;
        args.push(format!("--catalog={cat}"));
    }

    if let Some(sc) = opt_schema {
        let sc = validate_cli_value(tr("Schema"), sc)?;
        args.push(format!("--schema={sc}"));
    }

    if cfg.tls.enabled && cfg.tls.danger_accept_invalid_certs {
        args.push("--insecure".to_string());
    }

    if auth_mode != HttpAuthMode::BearerToken
        && let Some(pw) = secrets.password.as_deref().filter(|p| !p.is_empty())
    {
        args.push("--password".to_string());
        env.push((password_env_var.to_string(), pw.to_string()));
    }

    Ok(())
}

fn validate_cli_token<'a>(field: &str, value: &'a str) -> Result<&'a str, String> {
    let trimmed = validate_cli_value(field, value)?;
    if trimmed.chars().any(char::is_whitespace) {
        return Err(trf!("{field} contains disallowed whitespace characters", field = field));
    }
    Ok(trimmed)
}

/// Whether `tool` compares the server's certificate with a host name. `redis-cli` does since 8.12.
/// Before that, and in `valkey-cli`, any certificate of a trusted CA passes.
fn redis_cli_checks_host_name(tool: &ToolInfo) -> bool {
    tool.version_line
        .as_deref()
        .and_then(|line| line.strip_prefix("redis-cli "))
        .is_some_and(|version| parse_version_tuple(version) >= vec![8, 12])
}

/// Connects like `RedisDriver`. Every option takes the argument after it, whatever it looks like.
#[allow(clippy::too_many_arguments)]
pub(super) fn append_redis_connection(
    tool: &ToolInfo,
    cfg: &ConnectionConfig,
    secrets: &ResolvedSecrets,
    database: &str,
    tunnel_port: Option<u16>,
    temp_dir: &mut TempSecretDir,
    args: &mut Vec<String>,
    env: &mut Vec<(String, String)>,
) -> Result<(), String> {
    // Go to the node that serves a key.
    match cfg.kv_topology() {
        KvTopology::Cluster => args.push("-c".into()),
        KvTopology::Standalone | KvTopology::Sentinel => {}
    }
    let mut option = |name: &str, value: String| args.extend([name.to_string(), value]);
    let host = cfg
        .host
        .as_deref()
        .map(str::trim)
        .filter(|h| !h.is_empty())
        .unwrap_or("127.0.0.1")
        .trim_start_matches('[')
        .trim_end_matches(']');
    let (dial_host, port) = match tunnel_port {
        Some(local) => ("127.0.0.1", local),
        None => (host, cfg.port.unwrap_or(6379)),
    };
    let db = if database.trim().is_empty() {
        cfg.default_database.as_deref().unwrap_or("")
    } else {
        database
    };
    option("-h", dial_host.to_string());
    option("-p", port.to_string());
    option("-n", manta_drivers::redis::parse_db_index(db)?.to_string());

    if let Some(pw) = secrets.password.as_deref().filter(|p| !p.is_empty()) {
        env.push(("REDISCLI_AUTH".to_string(), pw.to_string()));
        let user = cfg.username.as_deref().map(str::trim);
        if let Some(user) = user.filter(|u| !u.is_empty()) {
            option("--user", user.to_string());
        }
    }

    if !cfg.tls.enabled {
        return Ok(());
    }
    // TLS server names cannot be IP addresses.
    if host.parse::<std::net::IpAddr>().is_err() {
        option("--sni", host.to_string());
    }
    if !cfg.tls.danger_accept_invalid_certs {
        if !redis_cli_checks_host_name(tool) {
            return Err(trf!("{tool} checks the server's certificate but not its host name, so it could send the password to another server. Install `redis-cli` 8.12 or later to use the CLI tab with this TLS connection.", tool = tool.version_line.as_deref().unwrap_or(tr("This CLI"))));
        }
        // A build that cannot check the name refuses this option.
        option("--tls-expected-peer-name", host.to_string());
        if let Some(ca) = &cfg.tls.ca_cert_path {
            option("--cacert", ca.display().to_string());
        }
    }
    match (&cfg.tls.client_cert_path, &secrets.tls_client_key_pem) {
        (Some(cert), Some(key_pem)) => {
            let key_path = temp_dir.write_secret_file("redis-client.key", key_pem.as_bytes())?;
            option("--cert", cert.display().to_string());
            option("--key", key_path.display().to_string());
        }
        (Some(_), None) => {
            return Err(tr("TLS client certificate is configured, but no client key is stored").into());
        }
        (None, Some(_)) => {
            return Err(
                tr("TLS client key is stored, but no client certificate path is configured").into(),
            );
        }
        (None, None) => {}
    }
    args.push("--tls".to_string());
    if cfg.tls.danger_accept_invalid_certs {
        args.push("--insecure".to_string());
    }
    Ok(())
}

pub(super) fn append_snowflake_cli_connection(
    cfg: &ConnectionConfig,
    secrets: &ResolvedSecrets,
    database: &str,
    args: &mut Vec<String>,
    env: &mut Vec<(String, String)>,
) -> Result<(), String> {
    use manta_core::connection::SnowflakeAuthMode;

    let Some(EngineOptions::Snowflake {
        account,
        warehouse,
        role,
        schema,
        auth_mode,
        ..
    }) = &cfg.engine_options
    else {
        return Err(tr("Snowflake connection options are missing").into());
    };
    let account = validate_cli_token(tr("Account"), account)?;
    if account.is_empty() {
        return Err(tr("Snowflake account is required").into());
    }
    args.push("sql".to_string());
    args.push("--temporary-connection".to_string());
    args.push(format!("--account={account}"));

    if let Some(user) = cfg
        .username
        .as_deref()
        .map(str::trim)
        .filter(|u| !u.is_empty())
    {
        let user = validate_cli_token(tr("Username"), user)?;
        args.push(format!("--user={user}"));
    }
    if let Some(wh) = warehouse
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let wh = validate_cli_token(tr("Warehouse"), wh)?;
        args.push(format!("--warehouse={wh}"));
    }
    if let Some(r) = role.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        let r = validate_cli_token(tr("Role"), r)?;
        args.push(format!("--role={r}"));
    }
    let db = if !database.trim().is_empty() {
        Some(database.trim())
    } else {
        cfg.default_database
            .as_deref()
            .map(str::trim)
            .filter(|d| !d.is_empty())
    };
    if let Some(db) = db {
        let db = validate_cli_token(tr("Database"), db)?;
        args.push(format!("--database={db}"));
    }
    if let Some(sc) = schema.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        let sc = validate_cli_token(tr("Schema"), sc)?;
        args.push(format!("--schema={sc}"));
    }
    match auth_mode {
        SnowflakeAuthMode::Pat => {
            if let Some(tok) = secrets.access_token.as_deref().filter(|t| !t.is_empty()) {
                env.push(("SNOWFLAKE_TOKEN".to_string(), tok.to_string()));
            }
        }
        SnowflakeAuthMode::Password => {
            if let Some(pw) = secrets.password.as_deref().filter(|p| !p.is_empty()) {
                env.push(("SNOWFLAKE_PASSWORD".to_string(), pw.to_string()));
            }
        }
        SnowflakeAuthMode::KeyPair
        | SnowflakeAuthMode::BrowserSso
        | SnowflakeAuthMode::OAuthPkce => {
            if let Some(pw) = secrets.password.as_deref().filter(|p| !p.is_empty()) {
                env.push(("SNOWFLAKE_PASSWORD".to_string(), pw.to_string()));
            } else if let Some(tok) = secrets.access_token.as_deref().filter(|t| !t.is_empty()) {
                env.push(("SNOWFLAKE_TOKEN".to_string(), tok.to_string()));
            }
        }
    }
    Ok(())
}

pub(super) fn append_bigquery_cli_connection(
    cfg: &ConnectionConfig,
    args: &mut Vec<String>,
) -> Result<(), String> {
    let Some(EngineOptions::BigQuery {
        project_id,
        location,
        ..
    }) = &cfg.engine_options
    else {
        return Err(tr("BigQuery connection options are missing").into());
    };
    let proj = validate_cli_token(tr("Project ID"), project_id)?;
    if proj.is_empty() {
        return Err(tr("BigQuery project ID is required").into());
    }
    args.push("shell".to_string());
    args.push(format!("--project_id={proj}"));
    if let Some(loc) = location
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let loc = validate_cli_token(tr("Location"), loc)?;
        args.push(format!("--location={loc}"));
    }
    Ok(())
}

pub(super) fn append_databricks_cli_connection(
    cfg: &ConnectionConfig,
    secrets: &ResolvedSecrets,
    database: &str,
    args: &mut Vec<String>,
    env: &mut Vec<(String, String)>,
) -> Result<(), String> {
    let Some(EngineOptions::Databricks {
        workspace_host,
        http_path,
        catalog,
        schema,
        ..
    }) = &cfg.engine_options
    else {
        return Err(tr("Databricks connection options are missing").into());
    };
    let trimmed_host = workspace_host.trim();
    let without_scheme = if trimmed_host
        .get(..7)
        .is_some_and(|p| p.eq_ignore_ascii_case("http://"))
    {
        return Err(tr("Databricks workspace host must use https:// (http:// is not allowed)").into());
    } else if trimmed_host
        .get(..8)
        .is_some_and(|p| p.eq_ignore_ascii_case("https://"))
    {
        &trimmed_host[8..]
    } else {
        trimmed_host
    };
    let raw_host = without_scheme.trim_end_matches('/');
    let host = validate_cli_token(tr("Workspace host"), raw_host)?;
    if host.is_empty() || host.chars().any(|c| matches!(c, '/' | '@' | '?' | '#')) {
        return Err(tr("Databricks workspace host is invalid").into());
    }
    let host_fmt = if host.parse::<std::net::Ipv6Addr>().is_ok() {
        format!("[{host}]")
    } else {
        host.to_string()
    };
    args.push("psql".to_string());
    args.push(format!("--host=https://{host_fmt}"));

    let warehouse_id = http_path
        .trim()
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .filter(|s| !s.is_empty());
    if let Some(wh) = warehouse_id {
        let wh = validate_cli_token(tr("Warehouse ID"), wh)?;
        args.push(format!("--warehouse-id={wh}"));
    }

    let cat = if !database.trim().is_empty() {
        Some(database.trim())
    } else {
        catalog
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
    };
    if let Some(cat) = cat {
        let cat = validate_cli_token(tr("Catalog"), cat)?;
        args.push(format!("--catalog={cat}"));
    }
    if let Some(sc) = schema.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        let sc = validate_cli_token(tr("Schema"), sc)?;
        args.push(format!("--schema={sc}"));
    }

    let token = secrets
        .access_token
        .as_deref()
        .filter(|t| !t.is_empty())
        .or_else(|| secrets.oauth_access_token.as_deref().filter(|t| !t.is_empty()));
    if let Some(tok) = token {
        env.push(("DATABRICKS_TOKEN".to_string(), tok.to_string()));
    }
    Ok(())
}

pub(super) fn append_mysql_connection(
    cfg: &ConnectionConfig,
    secrets: &ResolvedSecrets,
    tunnel_port: Option<u16>,
    flavor: MysqlFlavor,
    temp_dir: &mut TempSecretDir,
    args: &mut Vec<String>,
) -> Result<(), String> {
    // `--defaults-extra-file` or `--no-defaults` MUST be the very first CLI argument!
    if let Some(pw) = &secrets.password {
        let cnf = format!("[client]\npassword={}\n", escape_mysql_option_value(pw));
        let cnf_path = temp_dir.write_secret_file("my.cnf", cnf.as_bytes())?;
        args.push(format!("--defaults-extra-file={}", cnf_path.display()));
    } else {
        args.push("--no-defaults".to_string());
    }

    let spec = cfg.engine.spec();
    let (host, port) = match tunnel_port {
        Some(lp) => ("127.0.0.1", lp),
        None => (
            cfg.host
                .as_deref()
                .map(str::trim)
                .filter(|h| !h.is_empty())
                .or(spec.default_host)
                .unwrap_or("localhost"),
            cfg.port
                .or_else(|| default_port(cfg.engine))
                .unwrap_or(3306),
        ),
    };
    let user = cfg
        .username
        .as_deref()
        .map(str::trim)
        .filter(|u| !u.is_empty())
        .unwrap_or("root");

    args.push("--protocol=TCP".to_string());
    args.push("-h".to_string());
    args.push(host.to_string());
    args.push("-P".to_string());
    args.push(port.to_string());
    args.push("-u".to_string());
    args.push(user.to_string());

    if !cfg.tls.enabled {
        match flavor {
            MysqlFlavor::OracleMysql => args.push("--ssl-mode=DISABLED".to_string()),
            MysqlFlavor::MariaDb => args.push("--skip-ssl".to_string()),
        }
    } else if cfg.tls.danger_accept_invalid_certs {
        // Omit `--ssl-ca` so invalid/self-signed server certs are accepted.
        match flavor {
            MysqlFlavor::OracleMysql => args.push("--ssl-mode=REQUIRED".to_string()),
            MysqlFlavor::MariaDb => {
                args.push("--ssl".to_string());
                args.push("--skip-ssl-verify-server-cert".to_string());
            }
        }
    } else if let Some(ca) = &cfg.tls.ca_cert_path {
        args.push(format!("--ssl-ca={}", ca.display()));
        match flavor {
            MysqlFlavor::OracleMysql => {
                let mode = if tunnel_port.is_some() {
                    "--ssl-mode=VERIFY_CA"
                } else {
                    "--ssl-mode=VERIFY_IDENTITY"
                };
                args.push(mode.to_string());
            }
            MysqlFlavor::MariaDb => {
                args.push("--ssl".to_string());
                if tunnel_port.is_some() {
                    args.push("--skip-ssl-verify-server-cert".to_string());
                } else {
                    args.push("--ssl-verify-server-cert".to_string());
                }
            }
        }
    } else {
        match flavor {
            MysqlFlavor::OracleMysql => args.push("--ssl-mode=REQUIRED".to_string()),
            MysqlFlavor::MariaDb => {
                args.push("--ssl".to_string());
                args.push("--skip-ssl-verify-server-cert".to_string());
            }
        }
    }

    if cfg.tls.enabled {
        match (&cfg.tls.client_cert_path, &secrets.tls_client_key_pem) {
            (Some(cert), Some(key_pem)) => {
                let key_path = temp_dir.write_secret_file("mysql-client.key", key_pem.as_bytes())?;
                args.push(format!("--ssl-cert={}", cert.display()));
                args.push(format!("--ssl-key={}", key_path.display()));
            }
            (Some(_), None) => {
                return Err(
                    tr("TLS client certificate is configured, but no client key is stored").into(),
                );
            }
            (None, Some(_)) => {
                return Err(
                    tr("TLS client key is stored, but no client certificate path is configured").into(),
                );
            }
            (None, None) => {}
        }
    }
    Ok(())
}

/// Builds a MongoDB connection URI (`mongodb://` or `mongodb+srv://`) honoring SSH tunnel,
/// multi-host seedlist, credentials (percent-encoded), auth source, replica set, read preference,
/// and TLS/mTLS settings.
fn build_mongo_uri(
    cfg: &ConnectionConfig,
    secrets: &ResolvedSecrets,
    database: &str,
    include_db_in_path: bool,
    tunnel_port: Option<u16>,
    temp_dir: &mut TempSecretDir,
) -> Result<String, String> {
    let (use_srv, additional_hosts, auth_source, replica_set, read_preference) =
        match &cfg.engine_options {
            Some(EngineOptions::MongoDb {
                use_srv,
                additional_hosts,
                auth_source,
                replica_set,
                read_preference,
            }) => (
                *use_srv,
                additional_hosts.as_slice(),
                auth_source.as_deref(),
                replica_set.as_deref(),
                read_preference.as_deref(),
            ),
            _ => (false, &[][..], None, None, None),
        };

    if use_srv && tunnel_port.is_some() {
        return Err(
            tr("Cannot use mongodb+srv:// through an SSH/SOCKS/command tunnel; use a direct seed host instead")
                .into(),
        );
    }

    let scheme = if use_srv { "mongodb+srv" } else { "mongodb" };
    let mut uri = format!("{scheme}://");

    let user = cfg
        .username
        .as_deref()
        .map(str::trim)
        .filter(|u| !u.is_empty());
    let password = secrets.password.as_deref().filter(|p| !p.is_empty());
    if let Some(u) = user {
        uri.push_str(&utf8_percent_encode(u, NON_ALPHANUMERIC).to_string());
        if let Some(pw) = password {
            uri.push(':');
            uri.push_str(&utf8_percent_encode(pw, NON_ALPHANUMERIC).to_string());
        }
        uri.push('@');
    }

    let spec = cfg.engine.spec();
    if let Some(lp) = tunnel_port {
        uri.push_str(&format!("127.0.0.1:{lp}"));
    } else {
        let raw_host = cfg
            .host
            .as_deref()
            .map(str::trim)
            .filter(|h| !h.is_empty())
            .or(spec.default_host)
            .unwrap_or("127.0.0.1");
        let host = validate_cli_value(tr("Host"), raw_host)?;
        if host
            .chars()
            .any(|c| c.is_whitespace() || matches!(c, '/' | '@' | '?' | '#'))
        {
            return Err(tr("Host contains disallowed whitespace or URL delimiter characters").into());
        }
        if use_srv {
            uri.push_str(host);
        } else {
            let port = cfg
                .port
                .or_else(|| default_port(cfg.engine))
                .unwrap_or(27017);
            let host_fmt = if host.contains(':') && !host.starts_with('[') {
                format!("[{host}]")
            } else {
                host.to_string()
            };
            uri.push_str(&format!("{host_fmt}:{port}"));
            for extra in additional_hosts {
                let extra = extra.trim();
                if !extra.is_empty() {
                    let extra = validate_cli_value(tr("Additional host"), extra)?;
                    if extra
                        .chars()
                        .any(|c| c.is_whitespace() || matches!(c, '/' | '@' | '?' | '#' | ','))
                    {
                        return Err(
                            tr("Additional host contains disallowed whitespace or URL delimiter characters")
                                .into(),
                        );
                    }
                    uri.push(',');
                    uri.push_str(extra);
                }
            }
        }
    }

    uri.push('/');
    let mut appended_db: Option<&str> = None;
    if include_db_in_path {
        let resolved_db = if !database.trim().is_empty() {
            database.trim()
        } else {
            cfg.default_database
                .as_deref()
                .map(str::trim)
                .filter(|d| !d.is_empty())
                .or(spec.implicit_default_database)
                .unwrap_or("")
        };
        if !resolved_db.is_empty() {
            uri.push_str(&utf8_percent_encode(resolved_db, NON_ALPHANUMERIC).to_string());
            appended_db = Some(resolved_db);
        }
    }

    let mut params: Vec<(&str, String)> = Vec::new();
    if let Some(auth_src) = auth_source.map(str::trim).filter(|s| !s.is_empty()) {
        params.push((
            "authSource",
            utf8_percent_encode(auth_src, NON_ALPHANUMERIC).to_string(),
        ));
    } else if user.is_some() && !use_srv && appended_db.is_some_and(|db| db != "admin") {
        params.push(("authSource", "admin".to_string()));
    }
    if tunnel_port.is_some() {
        params.push(("directConnection", "true".to_string()));
    } else if let Some(rs) = replica_set.map(str::trim).filter(|s| !s.is_empty()) {
        params.push((
            "replicaSet",
            utf8_percent_encode(rs, NON_ALPHANUMERIC).to_string(),
        ));
    }
    if let Some(rp) = read_preference.map(str::trim).filter(|s| !s.is_empty()) {
        params.push((
            "readPreference",
            utf8_percent_encode(rp, NON_ALPHANUMERIC).to_string(),
        ));
    }
    if cfg.tls.enabled {
        params.push(("tls", "true".to_string()));
        if cfg.tls.danger_accept_invalid_certs {
            params.push(("tlsAllowInvalidCertificates", "true".to_string()));
            params.push(("tlsAllowInvalidHostnames", "true".to_string()));
        } else if tunnel_port.is_some() {
            params.push(("tlsAllowInvalidHostnames", "true".to_string()));
        }
        if let Some(ca) = &cfg.tls.ca_cert_path {
            params.push((
                "tlsCAFile",
                utf8_percent_encode(&ca.display().to_string(), NON_ALPHANUMERIC).to_string(),
            ));
        }
        match (&cfg.tls.client_cert_path, &secrets.tls_client_key_pem) {
            (Some(cert_path), Some(key_pem)) => {
                let cert_pem = std::fs::read_to_string(cert_path).map_err(|e| {
                    trf!("Cannot read TLS client certificate {path}: {err}", path = cert_path.display(), err = e)
                })?;
                let combined = format!("{}\n{}\n", cert_pem.trim_end(), key_pem.trim_end());
                let pem_path = temp_dir.write_secret_file(
                    &format!("mongo-client-{}.pem", uuid::Uuid::new_v4()),
                    combined.as_bytes(),
                )?;
                params.push((
                    "tlsCertificateKeyFile",
                    utf8_percent_encode(&pem_path.display().to_string(), NON_ALPHANUMERIC)
                        .to_string(),
                ));
            }
            (Some(_), None) => {
                return Err(
                    tr("TLS client certificate is configured, but no client key is stored").into(),
                );
            }
            (None, Some(_)) => {
                return Err(
                    tr("TLS client key is stored, but no client certificate path is configured").into(),
                );
            }
            (None, None) => {}
        }
    } else if use_srv {
        params.push(("tls", "false".to_string()));
    }

    if !params.is_empty() {
        uri.push('?');
        for (i, (k, v)) in params.iter().enumerate() {
            if i > 0 {
                uri.push('&');
            }
            uri.push_str(k);
            uri.push('=');
            uri.push_str(v);
        }
    }

    Ok(uri)
}

/// Writes a private `0600` `mongo-tools-*.yml` file inside `temp_dir` with a strictly
/// YAML/JSON-escaped double-quoted `uri: "..."` entry so credentials never appear in `argv`.
fn write_mongo_tools_config(uri: &str, temp_dir: &mut TempSecretDir) -> Result<PathBuf, String> {
    let quoted_uri =
        serde_json::to_string(uri).map_err(|e| trf!("Failed to encode MongoDB URI: {err}", err = e))?;
    let yml = format!("uri: {quoted_uri}\n");
    temp_dir.write_secret_file(
        &format!("mongo-tools-{}.yml", uuid::Uuid::new_v4()),
        yml.as_bytes(),
    )
}

/// Builds the [`CommandSpec`] for a MongoDB `mongodump` backup streaming an archive to stdout.
pub(super) fn build_mongo_dump_command(
    tool: &ToolInfo,
    cfg: &ConnectionConfig,
    secrets: &ResolvedSecrets,
    database: &str,
    tunnel_port: Option<u16>,
    opts: &BackupOptions,
    temp_dir: &mut TempSecretDir,
) -> Result<CommandSpec, String> {
    if !matches!(
        opts.format,
        BackupFormat::MongoArchive | BackupFormat::MongoArchiveGzip
    ) {
        return Err(trf!("{format} format is not supported for MongoDB", format = opts.format.label()));
    }
    let db = validate_cli_value(tr("Database"), database)?;
    if db.is_empty() {
        return Err(tr("Target database name is required").into());
    }

    let uri = build_mongo_uri(cfg, secrets, db, false, tunnel_port, temp_dir)?;
    let cfg_path = write_mongo_tools_config(&uri, temp_dir)?;

    let mut args = vec![
        format!("--config={}", cfg_path.display()),
        format!("--db={db}"),
        "--archive".to_string(),
    ];
    if opts.format == BackupFormat::MongoArchiveGzip {
        args.push("--gzip".to_string());
    }

    let selected: Vec<&str> = opts
        .tables
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect();
    if selected.len() == 1 {
        let coll = validate_cli_value(tr("Collection"), selected[0])?;
        args.push(format!("--collection={coll}"));
    } else if selected.len() > 1 {
        for excl in &opts.exclude_tables {
            let trimmed = excl.trim();
            if !trimmed.is_empty() {
                let excl_coll = validate_cli_value(tr("Excluded collection"), trimmed)?;
                args.push(format!("--excludeCollection={excl_coll}"));
            }
        }
    }

    Ok(CommandSpec {
        program: tool.path.clone(),
        args,
        env_additions: Vec::new(),
        env_removals: default_env_removals(),
    })
}

/// Builds the [`CommandSpec`] for a MongoDB `mongorestore` reading an archive from stdin,
/// with automatic cross-DB namespace remapping (`--nsInclude` / `--nsFrom` / `--nsTo`).
#[allow(clippy::too_many_arguments)]
pub(super) fn build_mongo_restore_command(
    tool: &ToolInfo,
    cfg: &ConnectionConfig,
    secrets: &ResolvedSecrets,
    database: &str,
    tunnel_port: Option<u16>,
    format: RestoreFormat,
    opts: &RestoreOptions,
    source_databases: &[String],
    temp_dir: &mut TempSecretDir,
) -> Result<CommandSpec, String> {
    if !matches!(
        format,
        RestoreFormat::MongoArchive | RestoreFormat::MongoArchiveGzip
    ) {
        return Err(trf!("{format} cannot be restored into MongoDB", format = format.label()));
    }
    let target_db = validate_cli_value(tr("Database"), database)?;
    if target_db.is_empty() {
        return Err(tr("Target database name is required").into());
    }

    let explicit_src = opts
        .source_database
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if source_databases.len() > 1 && explicit_src.is_none() {
        return Err(
            tr("Archive contains multiple databases; select a source database to restore").into(),
        );
    }
    let effective_src = explicit_src.or_else(|| {
        (source_databases.len() == 1).then(|| source_databases[0].as_str())
    });

    let uri = build_mongo_uri(cfg, secrets, target_db, false, tunnel_port, temp_dir)?;
    let cfg_path = write_mongo_tools_config(&uri, temp_dir)?;

    let mut args = vec![
        format!("--config={}", cfg_path.display()),
        "--archive".to_string(),
    ];
    if format == RestoreFormat::MongoArchiveGzip {
        args.push("--gzip".to_string());
    }
    if opts.clean_before_restore {
        args.push("--drop".to_string());
    }
    if opts.stop_on_error {
        args.push("--stopOnError".to_string());
    }
    if let Some(src) = effective_src {
        let src = validate_cli_value(tr("Source database"), src)?;
        args.push(format!("--nsInclude={src}.*"));
        if src != target_db {
            args.push(format!("--nsFrom={src}.*"));
            args.push(format!("--nsTo={target_db}.*"));
        }
    }

    Ok(CommandSpec {
        program: tool.path.clone(),
        args,
        env_additions: Vec::new(),
        env_removals: default_env_removals(),
    })
}

/// Builds the [`CommandSpec`] for an interactive `mongosh` shell session with zero secrets in
/// `argv` (delivers `MANTA_MONGO_URI` via environment + ephemeral `0600` bootstrap `connect.js`).
pub(super) fn build_mongosh_command(
    tool: &ToolInfo,
    cfg: &ConnectionConfig,
    secrets: &ResolvedSecrets,
    database: &str,
    tunnel_port: Option<u16>,
    temp_dir: &mut TempSecretDir,
) -> Result<CommandSpec, String> {
    let uri = build_mongo_uri(cfg, secrets, database, true, tunnel_port, temp_dir)?;
    let bootstrap_js = "\
const __u = process.env.MANTA_MONGO_URI;\n\
delete process.env.MANTA_MONGO_URI;\n\
db = connect(__u);\n";
    let js_path = temp_dir.write_secret_file(
        &format!("connect-{}.js", uuid::Uuid::new_v4()),
        bootstrap_js.as_bytes(),
    )?;

    Ok(CommandSpec {
        program: tool.path.clone(),
        args: vec![
            "--nodb".to_string(),
            "--shell".to_string(),
            "--file".to_string(),
            js_path.display().to_string(),
        ],
        env_additions: vec![("MANTA_MONGO_URI".to_string(), uri)],
        env_removals: default_env_removals(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use manta_core::connection::{AccessMode, EnvTag, TlsConfig};

    fn dummy_tool(name: &str, flavor: Option<MysqlFlavor>) -> ToolInfo {
        ToolInfo {
            path: PathBuf::from(format!("/usr/bin/{name}")),
            version_line: None,
            mysql_flavor: flavor,
        }
    }

    #[test]
    fn pg_restore_single_transaction_follows_its_own_option() {
        let base = tempfile::tempdir().unwrap();
        let mut tmp = TempSecretDir::new(base.path()).unwrap();
        let cfg = ConnectionConfig::new("pg", EngineKind::Postgres, EnvTag::Local);
        let build = |tool: &str, format, single_transaction, tmp: &mut TempSecretDir| {
            let opts = RestoreOptions {
                stop_on_error: true,
                single_transaction,
                ..Default::default()
            };
            build_pg_restore_command(
                &dummy_tool(tool, None),
                &cfg,
                &ResolvedSecrets::default(),
                "app",
                None,
                format,
                Path::new("/tmp/in.dump"),
                &opts,
                tmp,
            )
            .unwrap()
            .args
        };
        let single = "--single-transaction".to_string();
        let stdin_file = "--file=-".to_string();
        assert!(RestoreOptions::default().single_transaction);

        let archive = build("pg_restore", RestoreFormat::PgArchive, true, &mut tmp);
        assert!(archive.contains(&single) && archive.contains(&"--exit-on-error".into()));
        let sql = build("psql", RestoreFormat::SqlPlain, true, &mut tmp);
        assert!(sql.contains(&single) && sql.contains(&stdin_file));

        // Off: stop-on-error stays, single transaction goes.
        let archive = build("pg_restore", RestoreFormat::PgArchive, false, &mut tmp);
        assert!(!archive.contains(&single) && archive.contains(&"--exit-on-error".into()));
        let sql = build("psql", RestoreFormat::SqlGzip, false, &mut tmp);
        assert!(!sql.contains(&single) && !sql.contains(&stdin_file));
        assert!(sql.contains(&"ON_ERROR_STOP=1".into()));
    }

    #[test]
    fn pg_dump_uses_pghostaddr_under_ssh_keeps_password_in_env_and_quotes_tables() {
        let base = tempfile::tempdir().unwrap();
        let mut tmp = TempSecretDir::new(base.path()).unwrap();

        let mut cfg = ConnectionConfig::new("pg", EngineKind::Postgres, EnvTag::Prod);
        cfg.host = Some("db.prod.example".into());
        cfg.port = Some(5432);
        cfg.username = Some("app".into());
        cfg.tls = TlsConfig {
            enabled: true,
            ca_cert_path: Some(PathBuf::from("/certs/ca.pem")),
            client_cert_path: Some(PathBuf::from("/certs/client.pem")),
            client_key_secret_ref: None,
            danger_accept_invalid_certs: false,
        };
        let secrets = ResolvedSecrets {
            password: Some("top-secret-pw".into()),
            tls_client_key_pem: Some("KEY-PEM".into()),
            ..Default::default()
        };
        let mut opts = BackupOptions::default_for(EngineKind::Postgres);
        opts.format = BackupFormat::PgCustom;
        opts.add_drop = true;
        opts.tables = vec!["MySchema.MyTable".into()];

        let spec = build_pg_dump_command(
            &dummy_tool("pg_dump", None),
            &cfg,
            &secrets,
            "-weird-db",
            Some(43210),
            &opts,
            &mut tmp,
        )
        .unwrap();

        // Password must NEVER appear in args or Debug output.
        assert!(!spec.args.iter().any(|a| a.contains("top-secret-pw")));
        assert!(!format!("{spec:?}").contains("top-secret-pw"));

        assert!(spec.args.contains(&"-h".to_string()));
        assert!(spec.args.contains(&"db.prod.example".to_string()));
        assert!(spec.args.contains(&"43210".to_string()));
        assert!(spec.args.contains(&"--dbname=-weird-db".to_string()));
        assert!(spec.args.contains(&"-Fc".to_string()));
        assert!(spec.args.contains(&"\"MySchema\".\"MyTable\"".to_string()));

        assert!(spec.env_additions.contains(&("PGHOSTADDR".into(), "127.0.0.1".into())));
        assert!(spec.env_additions.contains(&("PGSSLMODE".into(), "verify-full".into())));
        assert!(spec.env_additions.contains(&("PGPASSWORD".into(), "top-secret-pw".into())));
        assert!(spec.env_additions.iter().any(|(k, _)| k == "PGSSLKEY"));
    }

    #[test]
    fn pg_danger_accept_invalid_certs_omits_pgsslrootcert() {
        let base = tempfile::tempdir().unwrap();
        let mut tmp = TempSecretDir::new(base.path()).unwrap();
        let mut cfg = ConnectionConfig::new("pg", EngineKind::Postgres, EnvTag::Local);
        cfg.tls.enabled = true;
        cfg.tls.ca_cert_path = Some(PathBuf::from("/certs/ca.pem"));
        cfg.tls.danger_accept_invalid_certs = true;

        let spec = build_pg_dump_command(
            &dummy_tool("pg_dump", None),
            &cfg,
            &ResolvedSecrets::default(),
            "app",
            None,
            &BackupOptions::default_for(EngineKind::Postgres),
            &mut tmp,
        )
        .unwrap();

        assert!(spec.env_additions.contains(&("PGSSLMODE".into(), "require".into())));
        assert!(!spec.env_additions.iter().any(|(k, _)| k == "PGSSLROOTCERT"));
    }

    #[test]
    fn mysql_dump_puts_defaults_extra_file_first_and_respects_flavor_ssl() {
        let base = tempfile::tempdir().unwrap();
        let mut tmp = TempSecretDir::new(base.path()).unwrap();
        let mut cfg = ConnectionConfig::new("my", EngineKind::MySql, EnvTag::Local);
        cfg.host = Some("mysql.internal".into());
        cfg.tls.enabled = true;
        cfg.tls.ca_cert_path = Some(PathBuf::from("/certs/ca.pem"));

        let secrets = ResolvedSecrets {
            password: Some("p\"w\\#;x\n".into()),
            ..Default::default()
        };
        let opts = BackupOptions::default_for(EngineKind::MySql);
        let spec = build_mysql_dump_command(
            &dummy_tool("mysqldump", Some(MysqlFlavor::OracleMysql)),
            &cfg,
            &secrets,
            "shop",
            None,
            &opts,
            &mut tmp,
        )
        .unwrap();

        assert!(spec.args[0].starts_with("--defaults-extra-file="));
        assert!(!spec.args.iter().any(|a| a.contains("p\"w")));
        assert!(spec.args.contains(&"--ssl-mode=VERIFY_IDENTITY".to_string()));
        assert!(spec.args.contains(&"--column-statistics=0".to_string()));
        assert!(spec.args.contains(&"--set-gtid-purged=OFF".to_string()));
        assert!(spec.args.contains(&"--".to_string()));

        let cnf_path = spec.args[0].strip_prefix("--defaults-extra-file=").unwrap();
        let cnf_text = std::fs::read_to_string(cnf_path).unwrap();
        assert_eq!(cnf_text, "[client]\npassword=\"p\\\"w\\\\#;x\\n\"\n");

        // MariaDB without password uses `--no-defaults` at argv[0] and MariaDB SSL flags.
        let mut maria_cfg = ConnectionConfig::new("ma", EngineKind::MariaDb, EnvTag::Local);
        maria_cfg.tls.enabled = false;
        let maria_spec = build_mysql_dump_command(
            &dummy_tool("mariadb-dump", Some(MysqlFlavor::MariaDb)),
            &maria_cfg,
            &ResolvedSecrets::default(),
            "shop",
            None,
            &opts,
            &mut tmp,
        )
        .unwrap();
        assert_eq!(maria_spec.args[0], "--no-defaults");
        assert!(maria_spec.args.contains(&"--skip-ssl".to_string()));
        assert!(!maria_spec.args.contains(&"--column-statistics=0".to_string()));
    }

    #[test]
    fn versioned_child_bins_sorts_numerically_descending() {
        let dir = tempfile::tempdir().unwrap();
        for ver in ["9", "16", "17", "14"] {
            std::fs::create_dir_all(dir.path().join(format!("postgresql@{ver}/bin"))).unwrap();
        }
        let bins = versioned_child_bins(dir.path(), "postgresql@");
        let names: Vec<String> = bins
            .iter()
            .map(|p| p.parent().unwrap().file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec!["postgresql@17", "postgresql@16", "postgresql@14", "postgresql@9"]);
    }

    #[test]
    fn regression_mysql_data_only_skips_triggers_ambient_env_scrubbed_and_mtls_mismatch_errors() {
        let base = tempfile::tempdir().unwrap();
        let mut tmp = TempSecretDir::new(base.path()).unwrap();

        let mut cfg = ConnectionConfig::new("my", EngineKind::MySql, EnvTag::Local);
        let mut opts = BackupOptions::default_for(EngineKind::MySql);
        opts.include_schema = false;
        opts.include_data = true;
        let spec = build_mysql_dump_command(
            &dummy_tool("mysqldump", Some(MysqlFlavor::OracleMysql)),
            &cfg,
            &ResolvedSecrets::default(),
            "shop",
            None,
            &opts,
            &mut tmp,
        )
        .unwrap();
        assert!(spec.args.contains(&"--skip-triggers".to_string()));
        assert!(spec.args.contains(&"--no-create-info".to_string()));
        assert!(spec.env_removals.contains(&"PGSSLROOTCERT".to_string()));
        assert!(spec.env_removals.contains(&"MYSQL_PWD".to_string()));

        // mTLS client cert without stored key must error cleanly.
        cfg.tls.enabled = true;
        cfg.tls.client_cert_path = Some(PathBuf::from("/certs/c.pem"));
        let err = build_mysql_dump_command(
            &dummy_tool("mysqldump", Some(MysqlFlavor::OracleMysql)),
            &cfg,
            &ResolvedSecrets::default(),
            "shop",
            None,
            &opts,
            &mut tmp,
        )
        .unwrap_err();
        assert!(err.contains("client key"), "{err}");
    }

    #[test]
    fn interactive_cli_commands_respect_tunnel_tls_and_read_only() {
        let base = tempfile::tempdir().unwrap();
        let mut tmp = TempSecretDir::new(base.path()).unwrap();

        // PostgreSQL over SSH tunnel in ReadOnly mode.
        let mut pg = ConnectionConfig::new("prod-pg", EngineKind::Postgres, EnvTag::Prod);
        pg.host = Some("db.internal".into());
        pg.port = Some(5432);
        pg.username = Some("reader".into());
        pg.access_mode = AccessMode::ReadOnly;
        pg.tls.enabled = true;
        let pg_spec = build_interactive_cli_command(
            &dummy_tool("psql", None),
            &pg,
            &ResolvedSecrets {
                password: Some("s3cr3t".into()),
                ..Default::default()
            },
            "analytics",
            Some(41234),
            &mut tmp,
        )
        .unwrap();
        assert!(pg_spec.args.contains(&"-h".into()));
        assert!(pg_spec.args.contains(&"db.internal".into()));
        assert!(pg_spec.args.contains(&"41234".into()));
        assert!(pg_spec.args.contains(&"--dbname=analytics".into()));
        assert!(
            pg_spec
                .env_additions
                .contains(&("PGHOSTADDR".into(), "127.0.0.1".into()))
        );
        assert!(
            pg_spec
                .env_additions
                .contains(&("PGOPTIONS".into(), "-c default_transaction_read_only=on".into()))
        );

        // MySQL over SSH tunnel writes temp my.cnf and routes to 127.0.0.1:<tunnel_port>.
        let mut my = ConnectionConfig::new("my", EngineKind::MySql, EnvTag::Staging);
        my.username = Some("app".into());
        let my_spec = build_interactive_cli_command(
            &dummy_tool("mysql", Some(MysqlFlavor::OracleMysql)),
            &my,
            &ResolvedSecrets {
                password: Some("pw".into()),
                ..Default::default()
            },
            "shop",
            Some(43306),
            &mut tmp,
        )
        .unwrap();
        assert!(my_spec.args[0].starts_with("--defaults-extra-file="));
        assert!(my_spec.args.windows(2).any(|w| w == ["-h", "127.0.0.1"]));
        assert!(my_spec.args.windows(2).any(|w| w == ["-P", "43306"]));
        assert!(my_spec.args.contains(&"--database=shop".into()));

        // SQLite ReadOnly adds -readonly and blocks SQLCipher key.
        let mut sq = ConnectionConfig::new("sq", EngineKind::Sqlite, EnvTag::Local);
        sq.file_path = Some(PathBuf::from("/tmp/app.db"));
        sq.access_mode = AccessMode::ReadOnly;
        let sq_spec = build_interactive_cli_command(
            &dummy_tool("sqlite3", None),
            &sq,
            &ResolvedSecrets::default(),
            "main",
            None,
            &mut tmp,
        )
        .unwrap();
        assert_eq!(sq_spec.args, ["-readonly", "/tmp/app.db"]);
        assert!(
            build_interactive_cli_command(
                &dummy_tool("sqlite3", None),
                &sq,
                &ResolvedSecrets {
                    sqlcipher_key: Some("k".into()),
                    ..Default::default()
                },
                "main",
                None,
                &mut tmp,
            )
            .is_err()
        );

        // DuckDB ReadOnly passes -readonly + file path.
        let mut dk = ConnectionConfig::new("dk", EngineKind::DuckDb, EnvTag::Local);
        dk.file_path = Some(PathBuf::from("/tmp/ware.duckdb"));
        dk.access_mode = AccessMode::ReadOnly;
        let dk_spec = build_interactive_cli_command(
            &dummy_tool("duckdb", None),
            &dk,
            &ResolvedSecrets::default(),
            "main",
            None,
            &mut tmp,
        )
        .unwrap();
        assert_eq!(dk_spec.args, ["-readonly", "/tmp/ware.duckdb"]);
    }

    #[test]
    fn wave3_cloud_cli_commands_redact_secrets_and_reject_unsafe_values() {
        use manta_core::connection::{BigQueryAuthMode, DatabricksAuthMode, SnowflakeAuthMode};
        let base = tempfile::tempdir().unwrap();
        let mut tmp = TempSecretDir::new(base.path()).unwrap();

        // Snowflake (`snow`)
        let mut sf = ConnectionConfig::new("sf", EngineKind::Snowflake, EnvTag::Prod);
        sf.username = Some("ALICE".into());
        sf.engine_options = Some(EngineOptions::Snowflake {
            account: "myorg-myacct".into(),
            warehouse: Some("COMPUTE_WH".into()),
            role: Some("ANALYST".into()),
            schema: Some("PUBLIC".into()),
            auth_mode: SnowflakeAuthMode::Password,
            oauth_client_id: None,
            oauth_redirect_port: None,
            oauth_scope: None,
        });
        let sf_spec = build_interactive_cli_command(
            &dummy_tool("snow", None),
            &sf,
            &ResolvedSecrets {
                password: Some("sf-secret-pw".into()),
                ..Default::default()
            },
            "ANALYTICS",
            None,
            &mut tmp,
        )
        .unwrap();
        assert_eq!(
            sf_spec.args,
            [
                "sql",
                "--temporary-connection",
                "--account=myorg-myacct",
                "--user=ALICE",
                "--warehouse=COMPUTE_WH",
                "--role=ANALYST",
                "--database=ANALYTICS",
                "--schema=PUBLIC",
            ]
        );
        assert!(sf_spec.args.iter().all(|a| !a.contains("sf-secret-pw")));
        assert!(
            sf_spec
                .env_additions
                .contains(&("SNOWFLAKE_PASSWORD".into(), "sf-secret-pw".into()))
        );
        assert!(sf_spec.env_removals.contains(&"SNOWFLAKE_PASSWORD".into()));
        assert!(!format!("{sf_spec:?}").contains("sf-secret-pw"));

        // Reject whitespace/control chars in Snowflake account.
        let mut sf_bad = sf.clone();
        sf_bad.engine_options = Some(EngineOptions::Snowflake {
            account: "bad account".into(),
            warehouse: None,
            role: None,
            schema: None,
            auth_mode: SnowflakeAuthMode::Password,
            oauth_client_id: None,
            oauth_redirect_port: None,
            oauth_scope: None,
        });
        assert!(
            build_interactive_cli_command(
                &dummy_tool("snow", None),
                &sf_bad,
                &ResolvedSecrets::default(),
                "ANALYTICS",
                None,
                &mut tmp,
            )
            .is_err()
        );

        // BigQuery (`bq`)
        let mut bq = ConnectionConfig::new("bq", EngineKind::BigQuery, EnvTag::Prod);
        bq.engine_options = Some(EngineOptions::BigQuery {
            project_id: "my-gcp-proj".into(),
            location: Some("US".into()),
            auth_mode: BigQueryAuthMode::GoogleAdc,
            service_account_path: None,
            oauth_client_id: None,
            max_bytes_billed: None,
        });
        let bq_spec = build_interactive_cli_command(
            &dummy_tool("bq", None),
            &bq,
            &ResolvedSecrets::default(),
            "analytics",
            None,
            &mut tmp,
        )
        .unwrap();
        assert_eq!(bq_spec.args, ["shell", "--project_id=my-gcp-proj", "--location=US"]);

        // Databricks (`databricks`)
        let mut db = ConnectionConfig::new("db", EngineKind::Databricks, EnvTag::Prod);
        db.engine_options = Some(EngineOptions::Databricks {
            workspace_host: "https://adb-123.azuredatabricks.net/".into(),
            http_path: "/sql/1.0/warehouses/wh999".into(),
            catalog: Some("main".into()),
            schema: Some("default".into()),
            auth_mode: DatabricksAuthMode::Pat,
            oauth_client_id: None,
            oauth_redirect_port: None,
        });
        let db_spec = build_interactive_cli_command(
            &dummy_tool("databricks", None),
            &db,
            &ResolvedSecrets {
                access_token: Some("dapi-secret-tok".into()),
                ..Default::default()
            },
            "analytics",
            None,
            &mut tmp,
        )
        .unwrap();
        assert_eq!(
            db_spec.args,
            [
                "psql",
                "--host=https://adb-123.azuredatabricks.net",
                "--warehouse-id=wh999",
                "--catalog=analytics",
                "--schema=default",
            ]
        );
        assert!(db_spec.args.iter().all(|a| !a.contains("dapi-secret-tok")));
        assert!(
            db_spec
                .env_additions
                .contains(&("DATABRICKS_TOKEN".into(), "dapi-secret-tok".into()))
        );
        assert!(db_spec.env_removals.contains(&"DATABRICKS_TOKEN".into()));
        assert!(!format!("{db_spec:?}").contains("dapi-secret-tok"));

        // Databricks trailing slash in http_path + case-insensitive HTTPS:// + IPv6 bracketing.
        let mut db_slash = db.clone();
        db_slash.engine_options = Some(EngineOptions::Databricks {
            workspace_host: "HTTPS://adb-123.azuredatabricks.net/".into(),
            http_path: "/sql/1.0/warehouses/wh999/".into(),
            catalog: Some("main".into()),
            schema: None,
            auth_mode: DatabricksAuthMode::Pat,
            oauth_client_id: None,
            oauth_redirect_port: None,
        });
        let db_slash_spec = build_interactive_cli_command(
            &dummy_tool("databricks", None),
            &db_slash,
            &ResolvedSecrets::default(),
            "analytics",
            None,
            &mut tmp,
        )
        .unwrap();
        assert!(
            db_slash_spec
                .args
                .contains(&"--host=https://adb-123.azuredatabricks.net".into())
        );
        assert!(db_slash_spec.args.contains(&"--warehouse-id=wh999".into()));

        let mut db_ipv6 = db.clone();
        db_ipv6.engine_options = Some(EngineOptions::Databricks {
            workspace_host: "::1".into(),
            http_path: "/sql/1.0/warehouses/wh999".into(),
            catalog: None,
            schema: None,
            auth_mode: DatabricksAuthMode::Pat,
            oauth_client_id: None,
            oauth_redirect_port: None,
        });
        let db_ipv6_spec = build_interactive_cli_command(
            &dummy_tool("databricks", None),
            &db_ipv6,
            &ResolvedSecrets::default(),
            "",
            None,
            &mut tmp,
        )
        .unwrap();
        assert!(db_ipv6_spec.args.contains(&"--host=https://[::1]".into()));

        // Reject insecure http:// (case-insensitive) and invalid URL delimiters.
        for bad_host in [
            "http://adb-123.azuredatabricks.net",
            "HTTP://adb-123.azuredatabricks.net",
            "adb-123.azuredatabricks.net/extra",
            "user@adb-123.azuredatabricks.net",
            "adb-123.azuredatabricks.net?foo=bar",
            "adb-123.azuredatabricks.net#frag",
            "adb 123.azuredatabricks.net",
            "adb-123\n.azuredatabricks.net",
        ] {
            let mut db_bad = db.clone();
            db_bad.engine_options = Some(EngineOptions::Databricks {
                workspace_host: bad_host.into(),
                http_path: "/sql/1.0/warehouses/wh999".into(),
                catalog: None,
                schema: None,
                auth_mode: DatabricksAuthMode::Pat,
                oauth_client_id: None,
                oauth_redirect_port: None,
            });
            assert!(
                build_interactive_cli_command(
                    &dummy_tool("databricks", None),
                    &db_bad,
                    &ResolvedSecrets::default(),
                    "",
                    None,
                    &mut tmp,
                )
                .is_err(),
                "expected error for workspace_host={bad_host:?}"
            );
        }

        // Snowflake PAT forwards SNOWFLAKE_TOKEN in env only (redacted in Debug).
        let mut sf_pat = sf.clone();
        sf_pat.engine_options = Some(EngineOptions::Snowflake {
            account: "myorg-myacct".into(),
            warehouse: Some("COMPUTE_WH".into()),
            role: None,
            schema: None,
            auth_mode: SnowflakeAuthMode::Pat,
            oauth_client_id: None,
            oauth_redirect_port: None,
            oauth_scope: None,
        });
        let sf_pat_spec = build_interactive_cli_command(
            &dummy_tool("snow", None),
            &sf_pat,
            &ResolvedSecrets {
                access_token: Some("sf-pat-secret-tok".into()),
                password: Some("stale-pw-must-not-win".into()),
                ..Default::default()
            },
            "ANALYTICS",
            None,
            &mut tmp,
        )
        .unwrap();
        assert!(sf_pat_spec.args.iter().all(|a| !a.contains("sf-pat-secret-tok")));
        assert!(
            sf_pat_spec
                .env_additions
                .contains(&("SNOWFLAKE_TOKEN".into(), "sf-pat-secret-tok".into()))
        );
        assert!(
            sf_pat_spec
                .env_additions
                .iter()
                .all(|(k, _)| k != "SNOWFLAKE_PASSWORD")
        );
        assert!(sf_pat_spec.env_removals.contains(&"SNOWFLAKE_TOKEN".into()));
        assert!(!format!("{sf_pat_spec:?}").contains("sf-pat-secret-tok"));

        // Athena has no interactive CLI.
        let at = ConnectionConfig::new("at", EngineKind::Athena, EnvTag::Prod);
        assert!(
            build_interactive_cli_command(
                &dummy_tool("athena", None),
                &at,
                &ResolvedSecrets::default(),
                "default",
                None,
                &mut tmp,
            )
            .is_err()
        );
    }

    #[test]
    fn a_cli_that_can_check_the_name_of_the_server_is_taken_first() {
        let tool = |line: &str| ToolInfo {
            path: line.split(' ').next().unwrap().into(),
            version_line: Some(line.into()),
            mysql_flavor: None,
        };
        let pick = |cfg: &ConnectionConfig, redis: Option<&str>| {
            let detect = |kind| match kind {
                ToolKind::RedisCli => redis.map(tool),
                _ => Some(tool("valkey-cli 8.1.13")),
            };
            let found = pick_interactive_cli(cfg, ToolKind::ValkeyCli, detect).unwrap();
            found.path.display().to_string()
        };
        let new = Some("redis-cli 8.12.0");
        let mut cfg = ConnectionConfig::new("c", EngineKind::Valkey, EnvTag::Local);
        assert_eq!(pick(&cfg, new), "valkey-cli");
        cfg.tls.enabled = true;
        assert_eq!(pick(&cfg, new), "redis-cli");
        assert_eq!(pick(&cfg, Some("redis-cli 8.0.0")), "valkey-cli");
        assert_eq!(pick(&cfg, None), "valkey-cli");
        cfg.tls.danger_accept_invalid_certs = true;
        assert_eq!(pick(&cfg, new), "valkey-cli");
    }

    #[test]
    fn a_cli_does_not_start_on_a_connection_that_changed_meanwhile() {
        let refusal = |built: &ConnectionConfig, change: &dyn Fn(&mut ConnectionConfig)| {
            let mut now = built.clone();
            change(&mut now);
            interactive_cli_launch_refusal(built, Some(&now))
        };
        let read_only = |c: &mut ConnectionConfig| c.access_mode = AccessMode::ReadOnly;
        for engine in [EngineKind::Postgres, EngineKind::ClickHouse, EngineKind::Redis] {
            let built = ConnectionConfig::new("c", engine, EnvTag::Local);
            assert_eq!(refusal(&built, &|_| {}), None);
            assert_eq!(refusal(&built, &|c| c.name = "other".into()), None);
            assert!(refusal(&built, &read_only).unwrap().to_lowercase().contains("read-only"));
            assert!(refusal(&built, &|c| c.host = Some("other".into())).unwrap().contains("changed"));
            assert!(interactive_cli_launch_refusal(&built, None).unwrap().contains("deleted"));
        }
        let built = ConnectionConfig::new("c", EngineKind::ClickHouse, EnvTag::Local);
        let port = |c: &mut ConnectionConfig| {
            c.engine_options = Some(EngineOptions::ClickHouse { native_port: Some(9001) })
        };
        assert!(refusal(&built, &port).unwrap().contains("changed"));

        let mut redis = ConnectionConfig::new("c", EngineKind::Redis, EnvTag::Local);
        let options = |json: &str| {
            let options: EngineOptions = serde_json::from_str(json).unwrap();
            move |c: &mut ConnectionConfig| c.engine_options = Some(options.clone())
        };
        let nodes = options(r#"{"kind":"redis","extra_nodes":["h2"]}"#);
        assert!(refusal(&redis, &nodes).unwrap().contains("changed"));
        assert_eq!(refusal(&redis, &options(r#"{"kind":"redis","key_separator":"/"}"#)), None);
        let sentinel = r#"{"kind":"redis","topology":"sentinel","sentinel_master":"m"}"#;
        assert!(refusal(&redis, &options(sentinel)).unwrap().contains("changed"));
        options(sentinel)(&mut redis);
        assert_eq!(refusal(&redis, &|_| {}), None);
        options(r#"{"kind":"redis","topology":"cluster"}"#)(&mut redis);
        assert_eq!(refusal(&redis, &|_| {}), None);
        assert!(refusal(&redis, &options(sentinel)).unwrap().contains("changed"));

        // Built as Read-Only: a CLI with its own read-only mode starts, `redis-cli` does not.
        let [mut postgres, mut redis] = [EngineKind::Postgres, EngineKind::Redis]
            .map(|engine| ConnectionConfig::new("c", engine, EnvTag::Local));
        read_only(&mut postgres);
        read_only(&mut redis);
        assert_eq!(refusal(&postgres, &|_| {}), None);
        assert_eq!(refusal(&postgres, &|c| c.access_mode = AccessMode::ApprovalRequired), None);
        assert!(refusal(&redis, &|_| {}).unwrap().contains("no read-only mode"));
    }
}
