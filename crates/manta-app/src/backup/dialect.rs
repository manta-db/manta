//! Domain dialect traits and exhaustive 3-state registration for database Backup/Restore and
//! interactive external CLI terminals.

use crate::i18n::tr;
use std::path::Path;

use manta_core::connection::{AccessMode, ConnectionConfig, EngineKind, ResolvedSecrets};
use manta_core::engine_spec::DialectSupport;

use super::duckdb::is_duckdb_magic;
use super::is_mongo_archive_magic;
use super::temp_secrets::TempSecretDir;
use super::tools::{
    CommandSpec, MysqlFlavor, ToolInfo, ToolKind, append_bigquery_cli_connection,
    append_clickhouse_connection, append_databricks_cli_connection, append_mysql_connection,
    append_pg_connection_with_user, append_redis_connection, append_snowflake_cli_connection,
    append_trino_presto_connection, build_mongo_dump_command, build_mongo_restore_command,
    build_mongosh_command, build_mysql_dump_command_with_flavor,
    build_mysql_restore_command_with_flavor, build_pg_dump_command, build_pg_restore_command,
    clickhouse_native_port, default_env_removals,
};
use crate::form::default_port;
use crate::keyvalue::backup::{GZIP_MAGIC, NOT_A_BACKUP};
use super::{BackupFormat, BackupOptions, RestoreFileProbe, RestoreFormat, RestoreOptions};

const SQLITE_MAGIC: &[u8; 16] = b"SQLite format 3\0";

/// Strategy used by an engine's [`BackupDialect`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackupStrategy {
    ExternalCli,
    BuiltInSqlite,
    BuiltInDuckDb,
    BuiltInKeyValue,
}

impl BackupStrategy {
    /// True for built-in in-process backup/restore strategies (no external CLI required).
    pub fn is_built_in(self) -> bool {
        matches!(self, Self::BuiltInSqlite | Self::BuiltInDuckDb | Self::BuiltInKeyValue)
    }
}

/// Parameters passed to [`InteractiveCliDialect::build_cli_command`].
pub struct CliCommandContext<'a> {
    pub tool: &'a ToolInfo,
    pub cfg: &'a ConnectionConfig,
    pub secrets: &'a ResolvedSecrets,
    pub database: &'a str,
    pub tunnel_port: Option<u16>,
    pub temp_dir: &'a mut TempSecretDir,
}

/// Engine-specific external interactive CLI terminal definition (`psql`, `mysql`/`mariadb`,
/// `sqlite3`, `duckdb`).
pub trait InteractiveCliDialect: Send + Sync {
    fn cli_tool(&self) -> ToolKind;
    fn display_name(&self) -> &'static str;
    fn install_hint(&self) -> &'static str;
    fn build_cli_command(&self, ctx: &mut CliCommandContext<'_>) -> Result<CommandSpec, String>;

    /// MySQL/MariaDB client flavor hint when probing or choosing binary order.
    fn mysql_flavor(&self) -> Option<MysqlFlavor> {
        None
    }

    /// Why this CLI cannot open a Read-Only connection, if its tool has no read-only mode.
    fn read_only_refusal(&self) -> Option<&'static str> {
        None
    }

    /// Target remote TCP port when opening an SSH/SOCKS5/command tunnel for this CLI.
    fn remote_port(&self, cfg: &ConnectionConfig) -> Option<u16> {
        cfg.port.or_else(|| default_port(cfg.engine))
    }
}

/// Parameters passed to [`BackupDialect::build_backup_command`].
pub struct BackupCommandContext<'a> {
    pub tool: &'a ToolInfo,
    pub cfg: &'a ConnectionConfig,
    pub secrets: &'a ResolvedSecrets,
    pub database: &'a str,
    pub tunnel_port: Option<u16>,
    pub opts: &'a BackupOptions,
    pub temp_dir: &'a mut TempSecretDir,
}

/// Parameters passed to [`BackupDialect::build_restore_command`].
pub struct RestoreCommandContext<'a> {
    pub tool: &'a ToolInfo,
    pub cfg: &'a ConnectionConfig,
    pub secrets: &'a ResolvedSecrets,
    pub database: &'a str,
    pub tunnel_port: Option<u16>,
    pub format: RestoreFormat,
    pub input_path: &'a Path,
    pub opts: &'a RestoreOptions,
    pub source_databases: &'a [String],
    pub temp_dir: &'a mut TempSecretDir,
}

/// Engine-specific backup/restore strategy, tool resolution, file probing, and CLI commands.
pub trait BackupDialect: Send + Sync {
    fn strategy(&self) -> BackupStrategy;
    fn backup_tool(&self) -> Option<ToolKind>;
    fn restore_tools(&self, probe: Option<&RestoreFileProbe>) -> &'static [ToolKind];
    fn supported_backup_formats(&self) -> &'static [BackupFormat];
    fn default_backup_format(&self) -> BackupFormat;
    fn probe_restore_file(&self, header: &[u8], path: &Path) -> Result<RestoreFormat, String>;
    fn build_backup_command(&self, ctx: &mut BackupCommandContext<'_>) -> Result<CommandSpec, String>;
    fn build_restore_command(
        &self,
        ctx: &mut RestoreCommandContext<'_>,
    ) -> Result<CommandSpec, String>;

    fn built_in_engine_label(&self) -> Option<&'static str> {
        None
    }

    fn supports_backup_single_transaction(&self) -> bool {
        false
    }

    fn supports_backup_routines(&self) -> bool {
        false
    }

    /// What the user should know about the backup before it starts.
    fn backup_note(&self) -> Option<&'static str> {
        None
    }

    /// True when the backup dialog should display SQL-specific dump switches (`Include schema`,
    /// `Include data`, `Add DROP statements`). False for document archives like `mongodump`.
    fn supports_sql_dump_options(&self) -> bool {
        true
    }

    fn restore_clean_label(&self, _format: RestoreFormat) -> Option<&'static str> {
        None
    }

    /// What the user should know when that switch is on.
    fn restore_clean_note(&self) -> Option<&'static str> {
        None
    }

    /// Whether a restore can replace or skip what exists.
    fn supports_restore_replace(&self) -> bool {
        false
    }

    fn supports_restore_stop_on_error(&self, format: RestoreFormat) -> bool {
        !matches!(format, RestoreFormat::SqliteFile | RestoreFormat::DuckDbFile)
    }

    fn supports_restore_single_transaction(&self, _format: RestoreFormat) -> bool {
        false
    }

    fn mysql_flavor(&self) -> Option<MysqlFlavor> {
        None
    }
}

// ------------------------------------------------------------------ Interactive CLI dialects

pub struct PostgresCli {
    default_user: &'static str,
    supports_read_only_tx_guc: bool,
}
pub struct MysqlCli {
    flavor: MysqlFlavor,
}
pub struct SqliteCli;
pub struct DuckDbCli;
pub struct ClickHouseCli;
pub struct TrinoCli {
    tool: ToolKind,
    password_env_var: &'static str,
}
pub struct SnowCli;
pub struct BigQueryCli;
pub struct DatabricksCli;
pub struct MongoCli;
pub struct RedisCli {
    tool: ToolKind,
}

pub static POSTGRES_CLI: PostgresCli = PostgresCli {
    default_user: "postgres",
    supports_read_only_tx_guc: true,
};
pub static REDSHIFT_CLI: PostgresCli = PostgresCli {
    default_user: "postgres",
    supports_read_only_tx_guc: false,
};
pub static QUESTDB_CLI: PostgresCli = PostgresCli {
    default_user: "admin",
    supports_read_only_tx_guc: false,
};
pub static MYSQL_CLI: MysqlCli = MysqlCli {
    flavor: MysqlFlavor::OracleMysql,
};
pub static MARIADB_CLI: MysqlCli = MysqlCli {
    flavor: MysqlFlavor::MariaDb,
};
pub static SQLITE_CLI: SqliteCli = SqliteCli;
pub static DUCKDB_CLI: DuckDbCli = DuckDbCli;
pub static CLICKHOUSE_CLI: ClickHouseCli = ClickHouseCli;
pub static TRINO_CLI: TrinoCli = TrinoCli {
    tool: ToolKind::TrinoCli,
    password_env_var: "TRINO_PASSWORD",
};
pub static PRESTO_CLI: TrinoCli = TrinoCli {
    tool: ToolKind::PrestoCli,
    password_env_var: "PRESTO_PASSWORD",
};
pub static SNOW_CLI: SnowCli = SnowCli;
pub static BIGQUERY_CLI: BigQueryCli = BigQueryCli;
pub static DATABRICKS_CLI: DatabricksCli = DatabricksCli;
pub static MONGO_CLI: MongoCli = MongoCli;
pub static REDIS_CLI: RedisCli = RedisCli {
    tool: ToolKind::RedisCli,
};
pub static VALKEY_CLI: RedisCli = RedisCli {
    tool: ToolKind::ValkeyCli,
};
pub static KEYDB_CLI: RedisCli = RedisCli {
    tool: ToolKind::KeyDbCli,
};

impl InteractiveCliDialect for PostgresCli {
    fn cli_tool(&self) -> ToolKind {
        ToolKind::Psql
    }

    fn display_name(&self) -> &'static str {
        ToolKind::Psql.display_name_for(false)
    }

    fn install_hint(&self) -> &'static str {
        ToolKind::Psql.install_hint_for(false)
    }

    fn build_cli_command(&self, ctx: &mut CliCommandContext<'_>) -> Result<CommandSpec, String> {
        let mut args = Vec::new();
        let mut env = Vec::new();
        append_pg_connection_with_user(
            ctx.cfg,
            ctx.secrets,
            ctx.database,
            ctx.tunnel_port,
            self.default_user,
            ctx.temp_dir,
            &mut args,
            &mut env,
        )?;
        if self.supports_read_only_tx_guc && ctx.cfg.access_mode == AccessMode::ReadOnly {
            env.push((
                "PGOPTIONS".to_string(),
                "-c default_transaction_read_only=on".to_string(),
            ));
        }
        Ok(CommandSpec {
            program: ctx.tool.path.clone(),
            args,
            env_additions: env,
            env_removals: default_env_removals(),
        })
    }
}

impl InteractiveCliDialect for MysqlCli {
    fn cli_tool(&self) -> ToolKind {
        ToolKind::MysqlClient
    }

    fn display_name(&self) -> &'static str {
        ToolKind::MysqlClient.display_name_for(self.flavor == MysqlFlavor::MariaDb)
    }

    fn install_hint(&self) -> &'static str {
        ToolKind::MysqlClient.install_hint_for(self.flavor == MysqlFlavor::MariaDb)
    }

    fn mysql_flavor(&self) -> Option<MysqlFlavor> {
        Some(self.flavor)
    }

    fn build_cli_command(&self, ctx: &mut CliCommandContext<'_>) -> Result<CommandSpec, String> {
        let mut args = Vec::new();
        let flavor = ctx.tool.mysql_flavor.unwrap_or(self.flavor);
        append_mysql_connection(
            ctx.cfg,
            ctx.secrets,
            ctx.tunnel_port,
            flavor,
            ctx.temp_dir,
            &mut args,
        )?;
        args.push("--default-character-set=utf8mb4".to_string());
        let db = if ctx.database.trim().is_empty() {
            ctx.cfg
                .default_database
                .as_deref()
                .map(str::trim)
                .filter(|d| !d.is_empty())
                .or(ctx.cfg.engine.spec().implicit_default_database)
        } else {
            Some(ctx.database.trim())
        };
        if let Some(db) = db {
            args.push(format!("--database={db}"));
        }
        Ok(CommandSpec {
            program: ctx.tool.path.clone(),
            args,
            env_additions: Vec::new(),
            env_removals: default_env_removals(),
        })
    }
}

impl InteractiveCliDialect for SqliteCli {
    fn cli_tool(&self) -> ToolKind {
        ToolKind::Sqlite3
    }

    fn display_name(&self) -> &'static str {
        ToolKind::Sqlite3.display_name_for(false)
    }

    fn install_hint(&self) -> &'static str {
        ToolKind::Sqlite3.install_hint_for(false)
    }

    fn build_cli_command(&self, ctx: &mut CliCommandContext<'_>) -> Result<CommandSpec, String> {
        if ctx.secrets.sqlcipher_key.is_some() {
            return Err(
                tr("Encrypted SQLCipher databases cannot be opened directly in standard `sqlite3`")
                    .into(),
            );
        }
        let path = ctx
            .cfg
            .file_path
            .as_ref()
            .ok_or_else(|| tr("SQLite connection has no database file path").to_string())?;
        let mut args = Vec::new();
        if ctx.cfg.access_mode == AccessMode::ReadOnly {
            args.push("-readonly".to_string());
        }
        args.push(path.display().to_string());
        Ok(CommandSpec {
            program: ctx.tool.path.clone(),
            args,
            env_additions: Vec::new(),
            env_removals: default_env_removals(),
        })
    }
}

impl InteractiveCliDialect for DuckDbCli {
    fn cli_tool(&self) -> ToolKind {
        ToolKind::DuckDbCli
    }

    fn display_name(&self) -> &'static str {
        ToolKind::DuckDbCli.display_name_for(false)
    }

    fn install_hint(&self) -> &'static str {
        ToolKind::DuckDbCli.install_hint_for(false)
    }

    fn build_cli_command(&self, ctx: &mut CliCommandContext<'_>) -> Result<CommandSpec, String> {
        let mut args = Vec::new();
        if let Some(path) = &ctx.cfg.file_path {
            if ctx.cfg.access_mode == AccessMode::ReadOnly {
                args.push("-readonly".to_string());
            }
            args.push(path.display().to_string());
        }
        Ok(CommandSpec {
            program: ctx.tool.path.clone(),
            args,
            env_additions: Vec::new(),
            env_removals: default_env_removals(),
        })
    }
}

impl InteractiveCliDialect for ClickHouseCli {
    fn cli_tool(&self) -> ToolKind {
        ToolKind::ClickHouseClient
    }

    fn display_name(&self) -> &'static str {
        ToolKind::ClickHouseClient.display_name_for(false)
    }

    fn install_hint(&self) -> &'static str {
        ToolKind::ClickHouseClient.install_hint_for(false)
    }

    fn remote_port(&self, cfg: &ConnectionConfig) -> Option<u16> {
        Some(clickhouse_native_port(cfg))
    }

    fn build_cli_command(&self, ctx: &mut CliCommandContext<'_>) -> Result<CommandSpec, String> {
        let mut args = Vec::new();
        append_clickhouse_connection(
            ctx.cfg,
            ctx.secrets,
            ctx.database,
            ctx.tunnel_port,
            ctx.temp_dir,
            &mut args,
        )?;
        Ok(CommandSpec {
            program: ctx.tool.path.clone(),
            args,
            env_additions: Vec::new(),
            env_removals: default_env_removals(),
        })
    }
}

impl InteractiveCliDialect for TrinoCli {
    fn cli_tool(&self) -> ToolKind {
        self.tool
    }

    fn display_name(&self) -> &'static str {
        self.tool.display_name_for(false)
    }

    fn install_hint(&self) -> &'static str {
        self.tool.install_hint_for(false)
    }

    fn build_cli_command(&self, ctx: &mut CliCommandContext<'_>) -> Result<CommandSpec, String> {
        let mut args = Vec::new();
        let mut env = Vec::new();
        append_trino_presto_connection(
            ctx.cfg,
            ctx.secrets,
            ctx.database,
            ctx.tunnel_port,
            self.password_env_var,
            &mut args,
            &mut env,
        )?;
        Ok(CommandSpec {
            program: ctx.tool.path.clone(),
            args,
            env_additions: env,
            env_removals: default_env_removals(),
        })
    }
}

impl InteractiveCliDialect for SnowCli {
    fn cli_tool(&self) -> ToolKind {
        ToolKind::SnowCli
    }

    fn display_name(&self) -> &'static str {
        ToolKind::SnowCli.display_name_for(false)
    }

    fn install_hint(&self) -> &'static str {
        ToolKind::SnowCli.install_hint_for(false)
    }

    fn remote_port(&self, _cfg: &ConnectionConfig) -> Option<u16> {
        None
    }

    fn build_cli_command(&self, ctx: &mut CliCommandContext<'_>) -> Result<CommandSpec, String> {
        let mut args = Vec::new();
        let mut env = Vec::new();
        append_snowflake_cli_connection(ctx.cfg, ctx.secrets, ctx.database, &mut args, &mut env)?;
        Ok(CommandSpec {
            program: ctx.tool.path.clone(),
            args,
            env_additions: env,
            env_removals: default_env_removals(),
        })
    }
}

impl InteractiveCliDialect for BigQueryCli {
    fn cli_tool(&self) -> ToolKind {
        ToolKind::BigQueryCli
    }

    fn display_name(&self) -> &'static str {
        ToolKind::BigQueryCli.display_name_for(false)
    }

    fn install_hint(&self) -> &'static str {
        ToolKind::BigQueryCli.install_hint_for(false)
    }

    fn remote_port(&self, _cfg: &ConnectionConfig) -> Option<u16> {
        None
    }

    fn build_cli_command(&self, ctx: &mut CliCommandContext<'_>) -> Result<CommandSpec, String> {
        let mut args = Vec::new();
        append_bigquery_cli_connection(ctx.cfg, &mut args)?;
        Ok(CommandSpec {
            program: ctx.tool.path.clone(),
            args,
            env_additions: Vec::new(),
            env_removals: default_env_removals(),
        })
    }
}

impl InteractiveCliDialect for DatabricksCli {
    fn cli_tool(&self) -> ToolKind {
        ToolKind::DatabricksCli
    }

    fn display_name(&self) -> &'static str {
        ToolKind::DatabricksCli.display_name_for(false)
    }

    fn install_hint(&self) -> &'static str {
        ToolKind::DatabricksCli.install_hint_for(false)
    }

    fn remote_port(&self, _cfg: &ConnectionConfig) -> Option<u16> {
        None
    }

    fn build_cli_command(&self, ctx: &mut CliCommandContext<'_>) -> Result<CommandSpec, String> {
        let mut args = Vec::new();
        let mut env = Vec::new();
        append_databricks_cli_connection(ctx.cfg, ctx.secrets, ctx.database, &mut args, &mut env)?;
        Ok(CommandSpec {
            program: ctx.tool.path.clone(),
            args,
            env_additions: env,
            env_removals: default_env_removals(),
        })
    }
}

impl InteractiveCliDialect for MongoCli {
    fn cli_tool(&self) -> ToolKind {
        ToolKind::Mongosh
    }

    fn display_name(&self) -> &'static str {
        ToolKind::Mongosh.display_name_for(false)
    }

    fn install_hint(&self) -> &'static str {
        ToolKind::Mongosh.install_hint_for(false)
    }

    fn build_cli_command(&self, ctx: &mut CliCommandContext<'_>) -> Result<CommandSpec, String> {
        build_mongosh_command(
            ctx.tool,
            ctx.cfg,
            ctx.secrets,
            ctx.database,
            ctx.tunnel_port,
            ctx.temp_dir,
        )
    }
}

impl InteractiveCliDialect for RedisCli {
    fn cli_tool(&self) -> ToolKind {
        self.tool
    }

    fn display_name(&self) -> &'static str {
        self.tool.display_name_for(false)
    }

    fn install_hint(&self) -> &'static str {
        self.tool.install_hint_for(false)
    }

    fn read_only_refusal(&self) -> Option<&'static str> {
        Some(tr("This CLI has no read-only mode, so it is not available on a Read-Only connection."))
    }

    fn build_cli_command(&self, ctx: &mut CliCommandContext<'_>) -> Result<CommandSpec, String> {
        if ctx.cfg.access_mode == AccessMode::ReadOnly
            && let Some(reason) = self.read_only_refusal()
        {
            return Err(reason.into());
        }
        let mut args = Vec::new();
        let mut env = Vec::new();
        append_redis_connection(
            ctx.tool,
            ctx.cfg,
            ctx.secrets,
            ctx.database,
            ctx.tunnel_port,
            ctx.temp_dir,
            &mut args,
            &mut env,
        )?;
        Ok(CommandSpec {
            program: ctx.tool.path.clone(),
            args,
            env_additions: env,
            env_removals: default_env_removals(),
        })
    }
}

// ------------------------------------------------------------------ Backup & Restore dialects

pub struct PostgresBackup;
pub struct MysqlBackup {
    flavor: MysqlFlavor,
}
pub struct SqliteBackup;
pub struct DuckDbBackup;
pub struct MongoBackup;
pub struct KeyValueBackup;

pub static POSTGRES_BACKUP: PostgresBackup = PostgresBackup;
pub static MYSQL_BACKUP: MysqlBackup = MysqlBackup {
    flavor: MysqlFlavor::OracleMysql,
};
pub static MARIADB_BACKUP: MysqlBackup = MysqlBackup {
    flavor: MysqlFlavor::MariaDb,
};
pub static SQLITE_BACKUP: SqliteBackup = SqliteBackup;
pub static DUCKDB_BACKUP: DuckDbBackup = DuckDbBackup;
pub static MONGO_BACKUP: MongoBackup = MongoBackup;
pub static KEY_VALUE_BACKUP: KeyValueBackup = KeyValueBackup;

const PG_BACKUP_FORMATS: &[BackupFormat] = &[
    BackupFormat::SqlPlain,
    BackupFormat::SqlGzip,
    BackupFormat::PgCustom,
];
const PG_RESTORE_ALL_TOOLS: &[ToolKind] = &[ToolKind::Psql, ToolKind::PgRestore];
const PG_RESTORE_ARCHIVE_TOOL: &[ToolKind] = &[ToolKind::PgRestore];
const PG_RESTORE_SQL_TOOL: &[ToolKind] = &[ToolKind::Psql];

const MYSQL_BACKUP_FORMATS: &[BackupFormat] = &[BackupFormat::SqlPlain, BackupFormat::SqlGzip];
const MYSQL_RESTORE_TOOLS: &[ToolKind] = &[ToolKind::MysqlClient];

const SQLITE_BACKUP_FORMATS: &[BackupFormat] = &[
    BackupFormat::SqliteFile,
    BackupFormat::SqlPlain,
    BackupFormat::SqlGzip,
];
const DUCKDB_BACKUP_FORMATS: &[BackupFormat] = &[BackupFormat::DuckDbFile];
const MONGO_BACKUP_FORMATS: &[BackupFormat] = &[
    BackupFormat::MongoArchiveGzip,
    BackupFormat::MongoArchive,
];
const KEY_VALUE_BACKUP_FORMATS: &[BackupFormat] = &[BackupFormat::KeyValueDump];
const MONGO_RESTORE_TOOLS: &[ToolKind] = &[ToolKind::MongoRestore];

#[derive(Clone, Copy)]
struct ProbeAccepts {
    pg_archive: bool,
    sqlite_file: bool,
    duckdb_file: bool,
    sql_scripts: bool,
}

impl ProbeAccepts {
    const PG: Self = Self {
        pg_archive: true,
        sqlite_file: false,
        duckdb_file: false,
        sql_scripts: true,
    };
    const SQL: Self = Self {
        pg_archive: false,
        sqlite_file: false,
        duckdb_file: false,
        sql_scripts: true,
    };
    const SQLITE: Self = Self {
        pg_archive: false,
        sqlite_file: true,
        duckdb_file: false,
        sql_scripts: true,
    };
    const DUCKDB: Self = Self {
        pg_archive: false,
        sqlite_file: false,
        duckdb_file: true,
        sql_scripts: false,
    };
}

fn probe_restore_header(
    header: &[u8],
    path: &Path,
    accepts: ProbeAccepts,
) -> Result<RestoreFormat, String> {
    let lower_name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    if lower_name.ends_with(".tar.gz") || lower_name.ends_with(".tgz") {
        return Err(
            tr("Gzipped tarballs (.tar.gz / .tgz) are not supported; extract first or use .sql.gz / .dump")
                .into(),
        );
    }

    // 1. PostgreSQL custom archive (`PGDMP`) or POSIX `ustar` tar archive.
    let is_pgdmp = header.len() >= 5 && &header[..5] == b"PGDMP";
    let is_tar = header.len() >= 262 && &header[257..262] == b"ustar";
    if is_pgdmp || is_tar {
        if !accepts.pg_archive {
            return Err(tr("PostgreSQL archive files can only be restored into PostgreSQL").into());
        }
        return Ok(RestoreFormat::PgArchive);
    }

    // 2. SQLite binary database file (`SQLite format 3\0`).
    if header.len() >= 16 && &header[..16] == SQLITE_MAGIC {
        if !accepts.sqlite_file {
            return Err(tr("SQLite database files can only be restored into SQLite").into());
        }
        return Ok(RestoreFormat::SqliteFile);
    }

    // 3. DuckDB binary database file (`DUCK` magic at bytes 8..12).
    // For non-DuckDB targets, only flag as DuckDB when the file looks binary or has a DuckDB
    // extension so a plain SQL script mentioning "DUCK" at offset 8 isn't misclassified.
    let is_duck_ext = lower_name.ends_with(".duckdb") || lower_name.ends_with(".ddb");
    if is_duckdb_magic(header) {
        if accepts.duckdb_file {
            return Ok(RestoreFormat::DuckDbFile);
        }
        if header.contains(&0) || is_duck_ext {
            return Err(tr("DuckDB database files can only be restored into DuckDB").into());
        }
    }

    // 3b. MongoDB archive magic header.
    if is_mongo_archive_magic(header) {
        return Err(tr("MongoDB archive files can only be restored into MongoDB").into());
    }

    if !accepts.sql_scripts {
        return Err(
            tr("File does not have a valid DuckDB database header (expected DUCK magic at bytes 8..12)")
                .into(),
        );
    }

    // 4. Gzip-compressed SQL script (`\x1f\x8b`).
    if header.len() >= 2 && header[0] == 0x1f && header[1] == 0x8b {
        return Ok(RestoreFormat::SqlGzip);
    }

    // 5. Guard against incompatible extensions or binary files being treated as plain SQL.
    if lower_name.ends_with(".dump") || lower_name.ends_with(".backup") || lower_name.ends_with(".tar") {
        return Err(tr("File does not have a valid PostgreSQL archive header").into());
    }
    if lower_name.ends_with(".db") || lower_name.ends_with(".sqlite") || lower_name.ends_with(".sqlite3") {
        return Err(tr("File does not have a valid SQLite 3 database header").into());
    }
    if is_duck_ext {
        return Err(tr("File does not have a valid DuckDB database header").into());
    }
    if header.contains(&0) {
        return Err(tr("File appears to be binary and is not a recognized backup archive").into());
    }

    Ok(RestoreFormat::SqlPlain)
}

impl BackupDialect for PostgresBackup {
    fn strategy(&self) -> BackupStrategy {
        BackupStrategy::ExternalCli
    }

    fn backup_tool(&self) -> Option<ToolKind> {
        Some(ToolKind::PgDump)
    }

    fn restore_tools(&self, probe: Option<&RestoreFileProbe>) -> &'static [ToolKind] {
        match probe {
            Some(p) if p.format == RestoreFormat::PgArchive => PG_RESTORE_ARCHIVE_TOOL,
            Some(_) => PG_RESTORE_SQL_TOOL,
            None => PG_RESTORE_ALL_TOOLS,
        }
    }

    fn supported_backup_formats(&self) -> &'static [BackupFormat] {
        PG_BACKUP_FORMATS
    }

    fn default_backup_format(&self) -> BackupFormat {
        BackupFormat::SqlGzip
    }

    fn probe_restore_file(&self, header: &[u8], path: &Path) -> Result<RestoreFormat, String> {
        probe_restore_header(header, path, ProbeAccepts::PG)
    }

    fn build_backup_command(&self, ctx: &mut BackupCommandContext<'_>) -> Result<CommandSpec, String> {
        build_pg_dump_command(
            ctx.tool,
            ctx.cfg,
            ctx.secrets,
            ctx.database,
            ctx.tunnel_port,
            ctx.opts,
            ctx.temp_dir,
        )
    }

    fn build_restore_command(
        &self,
        ctx: &mut RestoreCommandContext<'_>,
    ) -> Result<CommandSpec, String> {
        build_pg_restore_command(
            ctx.tool,
            ctx.cfg,
            ctx.secrets,
            ctx.database,
            ctx.tunnel_port,
            ctx.format,
            ctx.input_path,
            ctx.opts,
            ctx.temp_dir,
        )
    }

    fn restore_clean_label(&self, format: RestoreFormat) -> Option<&'static str> {
        (format == RestoreFormat::PgArchive)
            .then_some(tr("Clean existing objects before restore (--clean --if-exists)"))
    }

    fn supports_restore_single_transaction(&self, format: RestoreFormat) -> bool {
        !matches!(format, RestoreFormat::SqliteFile | RestoreFormat::DuckDbFile)
    }
}

impl BackupDialect for MysqlBackup {
    fn strategy(&self) -> BackupStrategy {
        BackupStrategy::ExternalCli
    }

    fn backup_tool(&self) -> Option<ToolKind> {
        Some(ToolKind::MysqlDump)
    }

    fn restore_tools(&self, _probe: Option<&RestoreFileProbe>) -> &'static [ToolKind] {
        MYSQL_RESTORE_TOOLS
    }

    fn supported_backup_formats(&self) -> &'static [BackupFormat] {
        MYSQL_BACKUP_FORMATS
    }

    fn default_backup_format(&self) -> BackupFormat {
        BackupFormat::SqlGzip
    }

    fn probe_restore_file(&self, header: &[u8], path: &Path) -> Result<RestoreFormat, String> {
        probe_restore_header(header, path, ProbeAccepts::SQL)
    }

    fn build_backup_command(&self, ctx: &mut BackupCommandContext<'_>) -> Result<CommandSpec, String> {
        build_mysql_dump_command_with_flavor(
            ctx.tool,
            ctx.cfg,
            ctx.secrets,
            ctx.database,
            ctx.tunnel_port,
            ctx.opts,
            self.flavor,
            ctx.temp_dir,
        )
    }

    fn build_restore_command(
        &self,
        ctx: &mut RestoreCommandContext<'_>,
    ) -> Result<CommandSpec, String> {
        build_mysql_restore_command_with_flavor(
            ctx.tool,
            ctx.cfg,
            ctx.secrets,
            ctx.database,
            ctx.tunnel_port,
            ctx.format,
            ctx.opts,
            self.flavor,
            ctx.temp_dir,
        )
    }

    fn supports_backup_single_transaction(&self) -> bool {
        true
    }

    fn supports_backup_routines(&self) -> bool {
        true
    }

    fn mysql_flavor(&self) -> Option<MysqlFlavor> {
        Some(self.flavor)
    }
}

impl BackupDialect for SqliteBackup {
    fn strategy(&self) -> BackupStrategy {
        BackupStrategy::BuiltInSqlite
    }

    fn backup_tool(&self) -> Option<ToolKind> {
        None
    }

    fn restore_tools(&self, _probe: Option<&RestoreFileProbe>) -> &'static [ToolKind] {
        &[]
    }

    fn supported_backup_formats(&self) -> &'static [BackupFormat] {
        SQLITE_BACKUP_FORMATS
    }

    fn default_backup_format(&self) -> BackupFormat {
        BackupFormat::SqliteFile
    }

    fn probe_restore_file(&self, header: &[u8], path: &Path) -> Result<RestoreFormat, String> {
        probe_restore_header(header, path, ProbeAccepts::SQLITE)
    }

    fn build_backup_command(&self, _ctx: &mut BackupCommandContext<'_>) -> Result<CommandSpec, String> {
        Err("SQLite uses built-in backup rather than external CLI commands".into())
    }

    fn build_restore_command(
        &self,
        _ctx: &mut RestoreCommandContext<'_>,
    ) -> Result<CommandSpec, String> {
        Err("SQLite uses built-in restore rather than external CLI commands".into())
    }

    fn built_in_engine_label(&self) -> Option<&'static str> {
        Some(tr("SQLite native engine (built-in — no external CLI required)"))
    }

    fn restore_clean_label(&self, format: RestoreFormat) -> Option<&'static str> {
        matches!(format, RestoreFormat::SqlPlain | RestoreFormat::SqlGzip)
            .then_some(tr("Start from a clean empty database (replaces all tables)"))
    }
}

impl BackupDialect for DuckDbBackup {
    fn strategy(&self) -> BackupStrategy {
        BackupStrategy::BuiltInDuckDb
    }

    fn backup_tool(&self) -> Option<ToolKind> {
        None
    }

    fn restore_tools(&self, _probe: Option<&RestoreFileProbe>) -> &'static [ToolKind] {
        &[]
    }

    fn supported_backup_formats(&self) -> &'static [BackupFormat] {
        DUCKDB_BACKUP_FORMATS
    }

    fn default_backup_format(&self) -> BackupFormat {
        BackupFormat::DuckDbFile
    }

    fn probe_restore_file(&self, header: &[u8], path: &Path) -> Result<RestoreFormat, String> {
        probe_restore_header(header, path, ProbeAccepts::DUCKDB)
    }

    fn build_backup_command(&self, _ctx: &mut BackupCommandContext<'_>) -> Result<CommandSpec, String> {
        Err("DuckDB uses built-in backup rather than external CLI commands".into())
    }

    fn build_restore_command(
        &self,
        _ctx: &mut RestoreCommandContext<'_>,
    ) -> Result<CommandSpec, String> {
        Err("DuckDB uses built-in restore rather than external CLI commands".into())
    }

    fn built_in_engine_label(&self) -> Option<&'static str> {
        Some(tr("DuckDB native engine (built-in — no external CLI required)"))
    }

    fn supports_restore_stop_on_error(&self, _format: RestoreFormat) -> bool {
        false
    }
}

impl BackupDialect for MongoBackup {
    fn strategy(&self) -> BackupStrategy {
        BackupStrategy::ExternalCli
    }

    fn backup_tool(&self) -> Option<ToolKind> {
        Some(ToolKind::MongoDump)
    }

    fn restore_tools(&self, _probe: Option<&RestoreFileProbe>) -> &'static [ToolKind] {
        MONGO_RESTORE_TOOLS
    }

    fn supported_backup_formats(&self) -> &'static [BackupFormat] {
        MONGO_BACKUP_FORMATS
    }

    fn default_backup_format(&self) -> BackupFormat {
        BackupFormat::MongoArchiveGzip
    }

    fn probe_restore_file(&self, header: &[u8], path: &Path) -> Result<RestoreFormat, String> {
        let lower_name = path
            .file_name()
            .map(|n| n.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();
        if lower_name.ends_with(".tar.gz") || lower_name.ends_with(".tgz") {
            return Err(
                tr("Gzipped tarballs (.tar.gz / .tgz) are not supported; use a mongodump .archive or .archive.gz file")
                    .into(),
            );
        }
        if (header.len() >= 5 && &header[..5] == b"PGDMP")
            || (header.len() >= 262 && &header[257..262] == b"ustar")
        {
            return Err(tr("PostgreSQL archive files cannot be restored into MongoDB").into());
        }
        if header.len() >= 16 && &header[..16] == SQLITE_MAGIC {
            return Err(tr("SQLite database files cannot be restored into MongoDB").into());
        }
        if is_duckdb_magic(header) {
            return Err(tr("DuckDB database files cannot be restored into MongoDB").into());
        }
        if header.len() >= 2 && header[0] == 0x1f && header[1] == 0x8b {
            return Ok(RestoreFormat::MongoArchiveGzip);
        }
        if is_mongo_archive_magic(header) {
            return Ok(RestoreFormat::MongoArchive);
        }
        Err(
            tr("File does not have a valid MongoDB archive header (expected .archive or .archive.gz)")
                .into(),
        )
    }

    fn build_backup_command(&self, ctx: &mut BackupCommandContext<'_>) -> Result<CommandSpec, String> {
        build_mongo_dump_command(
            ctx.tool,
            ctx.cfg,
            ctx.secrets,
            ctx.database,
            ctx.tunnel_port,
            ctx.opts,
            ctx.temp_dir,
        )
    }

    fn build_restore_command(
        &self,
        ctx: &mut RestoreCommandContext<'_>,
    ) -> Result<CommandSpec, String> {
        build_mongo_restore_command(
            ctx.tool,
            ctx.cfg,
            ctx.secrets,
            ctx.database,
            ctx.tunnel_port,
            ctx.format,
            ctx.opts,
            ctx.source_databases,
            ctx.temp_dir,
        )
    }

    fn supports_sql_dump_options(&self) -> bool {
        false
    }

    fn restore_clean_label(&self, _format: RestoreFormat) -> Option<&'static str> {
        Some(tr("Drop existing collections before restore (--drop)"))
    }
}

impl BackupDialect for KeyValueBackup {
    fn strategy(&self) -> BackupStrategy {
        BackupStrategy::BuiltInKeyValue
    }

    fn backup_tool(&self) -> Option<ToolKind> {
        None
    }

    fn restore_tools(&self, _probe: Option<&RestoreFileProbe>) -> &'static [ToolKind] {
        &[]
    }

    fn supported_backup_formats(&self) -> &'static [BackupFormat] {
        KEY_VALUE_BACKUP_FORMATS
    }

    fn default_backup_format(&self) -> BackupFormat {
        BackupFormat::KeyValueDump
    }

    fn probe_restore_file(&self, header: &[u8], path: &Path) -> Result<RestoreFormat, String> {
        if header.starts_with(&GZIP_MAGIC) {
            return Ok(RestoreFormat::KeyValueDump);
        }
        // Names the engine that a binary file belongs to.
        probe_restore_header(header, path, ProbeAccepts::SQL)?;
        Err(tr(NOT_A_BACKUP).into())
    }

    fn build_backup_command(&self, _ctx: &mut BackupCommandContext<'_>) -> Result<CommandSpec, String> {
        Err("Key-value databases use built-in backup rather than external CLI commands".into())
    }

    fn build_restore_command(
        &self,
        _ctx: &mut RestoreCommandContext<'_>,
    ) -> Result<CommandSpec, String> {
        Err("Key-value databases use built-in restore rather than external CLI commands".into())
    }

    fn built_in_engine_label(&self) -> Option<&'static str> {
        Some(tr("Built-in backup of all keys (no external CLI required)"))
    }

    fn backup_note(&self) -> Option<&'static str> {
        Some(tr("Keys that change during the backup may be saved at different moments."))
    }

    fn restore_clean_label(&self, _format: RestoreFormat) -> Option<&'static str> {
        Some(tr("Delete all keys of this database before the restore"))
    }

    fn restore_clean_note(&self) -> Option<&'static str> {
        Some(
            tr("Manta first asks the server whether it can read the file. After that, all keys are \
             deleted. They are gone even if the restore fails later."),
        )
    }

    fn supports_restore_replace(&self) -> bool {
        true
    }

    fn supports_restore_stop_on_error(&self, _format: RestoreFormat) -> bool {
        false
    }
}

/// Resolves the [`BackupDialect`] implementation or explicit gap state for `engine`.
pub fn backup_dialect(engine: EngineKind) -> DialectSupport<dyn BackupDialect> {
    match engine {
        EngineKind::Postgres => DialectSupport::Supported(&POSTGRES_BACKUP),
        EngineKind::MySql => DialectSupport::Supported(&MYSQL_BACKUP),
        EngineKind::MariaDb => DialectSupport::Supported(&MARIADB_BACKUP),
        EngineKind::Sqlite => DialectSupport::Supported(&SQLITE_BACKUP),
        EngineKind::DuckDb => DialectSupport::Supported(&DUCKDB_BACKUP),
        EngineKind::MsSql => DialectSupport::Todo("SQL Server sqlcmd/bacpac backup & restore"),
        EngineKind::ClickHouse => DialectSupport::NotApplicable(
            "Distributed ClickHouse uses server-side BACKUP ... TO S3/Disk or host-side clickhouse-backup rather than client-side local dumps",
        ),
        EngineKind::Redshift => DialectSupport::NotApplicable(
            "Amazon Redshift uses AWS-managed cluster snapshots and S3 UNLOAD/COPY rather than client-side pg_dump/pg_restore",
        ),
        EngineKind::Doris | EngineKind::StarRocks => DialectSupport::NotApplicable(
            "Distributed OLAP clusters use server-side BACKUP SNAPSHOT to object storage rather than client-side local dumps",
        ),
        EngineKind::QuestDb => DialectSupport::NotApplicable(
            "QuestDB uses server-managed filesystem checkpoints (/chkpt) rather than client-side SQL dumps",
        ),
        EngineKind::Trino | EngineKind::Presto => DialectSupport::NotApplicable(
            "Trino and Presto are stateless federated query engines over external storage and do not support client-side local dumps",
        ),
        EngineKind::Druid => DialectSupport::NotApplicable(
            "Apache Druid stores immutable segments in deep storage and does not support client-side SQL dumps",
        ),
        EngineKind::Pinot => DialectSupport::NotApplicable(
            "Apache Pinot stores immutable segments in deep storage and controller configs rather than client-side SQL dumps",
        ),
        EngineKind::Snowflake => DialectSupport::NotApplicable(
            "Snowflake uses cloud-managed Time Travel, Fail-safe, and COPY INTO stages rather than client-side local dumps",
        ),
        EngineKind::BigQuery => DialectSupport::NotApplicable(
            "Google BigQuery uses cloud-managed snapshots, Time Travel, and EXPORT DATA to GCS rather than client-side local dumps",
        ),
        EngineKind::Databricks => DialectSupport::NotApplicable(
            "Databricks Delta Lake and Unity Catalog manage cloud storage and Time Travel rather than client-side local dumps",
        ),
        EngineKind::Athena => DialectSupport::NotApplicable(
            "Amazon Athena is a serverless query engine over S3 and owns no local storage for client-side dumps",
        ),
        EngineKind::MongoDb => DialectSupport::Supported(&MONGO_BACKUP),
        EngineKind::Redis | EngineKind::Valkey | EngineKind::KeyDb | EngineKind::Dragonfly => {
            DialectSupport::Supported(&KEY_VALUE_BACKUP)
        }
    }
}

/// Resolves the [`InteractiveCliDialect`] implementation or explicit gap state for `engine`.
pub fn interactive_cli_dialect(engine: EngineKind) -> DialectSupport<dyn InteractiveCliDialect> {
    match engine {
        EngineKind::Postgres => DialectSupport::Supported(&POSTGRES_CLI),
        EngineKind::MySql => DialectSupport::Supported(&MYSQL_CLI),
        EngineKind::MariaDb => DialectSupport::Supported(&MARIADB_CLI),
        EngineKind::Sqlite => DialectSupport::Supported(&SQLITE_CLI),
        EngineKind::DuckDb => DialectSupport::Supported(&DUCKDB_CLI),
        EngineKind::MsSql => DialectSupport::Todo("SQL Server sqlcmd interactive CLI"),
        EngineKind::ClickHouse => DialectSupport::Supported(&CLICKHOUSE_CLI),
        EngineKind::Redshift => DialectSupport::Supported(&REDSHIFT_CLI),
        EngineKind::QuestDb => DialectSupport::Supported(&QUESTDB_CLI),
        EngineKind::Doris | EngineKind::StarRocks => DialectSupport::Supported(&MYSQL_CLI),
        EngineKind::Trino => DialectSupport::Supported(&TRINO_CLI),
        EngineKind::Presto => DialectSupport::Supported(&PRESTO_CLI),
        EngineKind::Druid => DialectSupport::NotApplicable(
            "Apache Druid is queried via HTTP SQL API and does not ship a standard interactive SQL CLI",
        ),
        EngineKind::Pinot => DialectSupport::NotApplicable(
            "Apache Pinot is queried via broker HTTP SQL API and does not ship a standard interactive SQL CLI",
        ),
        EngineKind::Snowflake => DialectSupport::Supported(&SNOW_CLI),
        EngineKind::BigQuery => DialectSupport::Supported(&BIGQUERY_CLI),
        EngineKind::Databricks => DialectSupport::Supported(&DATABRICKS_CLI),
        EngineKind::Athena => DialectSupport::NotApplicable(
            "Amazon Athena is queried via AWS API and does not ship an interactive SQL shell CLI",
        ),
        EngineKind::MongoDb => DialectSupport::Supported(&MONGO_CLI),
        // Dragonfly has no client of its own.
        EngineKind::Redis | EngineKind::Dragonfly => DialectSupport::Supported(&REDIS_CLI),
        EngineKind::Valkey => DialectSupport::Supported(&VALKEY_CLI),
        EngineKind::KeyDb => DialectSupport::Supported(&KEYDB_CLI),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn backup_dialect_three_state_registration_and_tools() {
        let pg = backup_dialect(EngineKind::Postgres)
            .as_supported()
            .expect("Postgres backup supported");
        assert_eq!(pg.strategy(), BackupStrategy::ExternalCli);
        assert_eq!(pg.backup_tool(), Some(ToolKind::PgDump));
        assert_eq!(
            pg.restore_tools(None),
            &[ToolKind::Psql, ToolKind::PgRestore]
        );
        let pg_archive_probe = RestoreFileProbe {
            path: PathBuf::from("a.dump"),
            format: RestoreFormat::PgArchive,
            file_size: 100,
            source_databases: Vec::new(),
        };
        assert_eq!(
            pg.restore_tools(Some(&pg_archive_probe)),
            &[ToolKind::PgRestore]
        );
        let sql_script_probe = RestoreFileProbe {
            path: PathBuf::from("a.sql"),
            format: RestoreFormat::SqlPlain,
            file_size: 100,
            source_databases: Vec::new(),
        };
        assert_eq!(
            pg.restore_tools(Some(&sql_script_probe)),
            &[ToolKind::Psql]
        );

        let my = backup_dialect(EngineKind::MySql)
            .as_supported()
            .expect("MySql backup supported");
        assert_eq!(my.strategy(), BackupStrategy::ExternalCli);
        assert_eq!(my.backup_tool(), Some(ToolKind::MysqlDump));
        assert_eq!(my.restore_tools(None), &[ToolKind::MysqlClient]);
        assert_eq!(my.mysql_flavor(), Some(MysqlFlavor::OracleMysql));

        let maria = backup_dialect(EngineKind::MariaDb)
            .as_supported()
            .expect("MariaDb backup supported");
        assert_eq!(maria.strategy(), BackupStrategy::ExternalCli);
        assert_eq!(maria.backup_tool(), Some(ToolKind::MysqlDump));
        assert_eq!(maria.restore_tools(None), &[ToolKind::MysqlClient]);
        assert_eq!(maria.mysql_flavor(), Some(MysqlFlavor::MariaDb));

        let sqlite = backup_dialect(EngineKind::Sqlite)
            .as_supported()
            .expect("Sqlite backup supported");
        assert_eq!(sqlite.strategy(), BackupStrategy::BuiltInSqlite);
        assert_eq!(sqlite.backup_tool(), None);
        assert!(sqlite.restore_tools(None).is_empty());

        let duckdb = backup_dialect(EngineKind::DuckDb)
            .as_supported()
            .expect("DuckDb backup supported");
        assert_eq!(duckdb.strategy(), BackupStrategy::BuiltInDuckDb);
        assert_eq!(duckdb.backup_tool(), None);
        assert!(duckdb.restore_tools(None).is_empty());
        assert_eq!(duckdb.supported_backup_formats(), &[BackupFormat::DuckDbFile]);
        assert_eq!(duckdb.default_backup_format(), BackupFormat::DuckDbFile);
        assert!(duckdb.built_in_engine_label().is_some());
        assert!(!duckdb.supports_restore_stop_on_error(RestoreFormat::DuckDbFile));
        assert!(!duckdb.supports_restore_stop_on_error(RestoreFormat::SqlPlain));

        let mut duck_header = [0u8; 24];
        duck_header[8..12].copy_from_slice(b"DUCK");
        assert_eq!(
            duckdb.probe_restore_file(&duck_header, Path::new("snap.duckdb")),
            Ok(RestoreFormat::DuckDbFile)
        );
        assert!(duckdb.probe_restore_file(b"SELECT 1;\n", Path::new("snap.sql")).is_err());
        assert!(duckdb.probe_restore_file(b"NOT A DUCKDB FILE", Path::new("bad.duckdb")).is_err());

        for engine in [
            EngineKind::ClickHouse,
            EngineKind::Redshift,
            EngineKind::Doris,
            EngineKind::StarRocks,
            EngineKind::QuestDb,
            EngineKind::Trino,
            EngineKind::Presto,
            EngineKind::Druid,
            EngineKind::Pinot,
            EngineKind::Snowflake,
            EngineKind::BigQuery,
            EngineKind::Databricks,
            EngineKind::Athena,
        ] {
            assert!(
                matches!(backup_dialect(engine), DialectSupport::NotApplicable(_)),
                "{engine:?} backup should be NotApplicable"
            );
        }

        let rs = interactive_cli_dialect(EngineKind::Redshift)
            .as_supported()
            .expect("Redshift CLI supported");
        assert_eq!(rs.cli_tool(), ToolKind::Psql);
        assert_eq!(rs.display_name(), "psql");

        let qd = interactive_cli_dialect(EngineKind::QuestDb)
            .as_supported()
            .expect("QuestDb CLI supported");
        assert_eq!(qd.cli_tool(), ToolKind::Psql);
        assert_eq!(qd.display_name(), "psql");

        for engine in [EngineKind::Doris, EngineKind::StarRocks] {
            let olap = interactive_cli_dialect(engine)
                .as_supported()
                .unwrap_or_else(|| panic!("{engine:?} CLI should be Supported"));
            assert_eq!(olap.cli_tool(), ToolKind::MysqlClient);
            assert_eq!(olap.display_name(), "mysql");
            assert_eq!(olap.mysql_flavor(), Some(MysqlFlavor::OracleMysql));
        }

        let trino = interactive_cli_dialect(EngineKind::Trino)
            .as_supported()
            .expect("Trino CLI supported");
        assert_eq!(trino.cli_tool(), ToolKind::TrinoCli);
        assert_eq!(trino.display_name(), "trino");

        let presto = interactive_cli_dialect(EngineKind::Presto)
            .as_supported()
            .expect("Presto CLI supported");
        assert_eq!(presto.cli_tool(), ToolKind::PrestoCli);
        assert_eq!(presto.display_name(), "presto");

        let snow = interactive_cli_dialect(EngineKind::Snowflake)
            .as_supported()
            .expect("Snowflake CLI supported");
        assert_eq!(snow.cli_tool(), ToolKind::SnowCli);
        assert_eq!(snow.display_name(), "snow");

        let bq = interactive_cli_dialect(EngineKind::BigQuery)
            .as_supported()
            .expect("BigQuery CLI supported");
        assert_eq!(bq.cli_tool(), ToolKind::BigQueryCli);
        assert_eq!(bq.display_name(), "bq");

        let db = interactive_cli_dialect(EngineKind::Databricks)
            .as_supported()
            .expect("Databricks CLI supported");
        assert_eq!(db.cli_tool(), ToolKind::DatabricksCli);
        assert_eq!(db.display_name(), "databricks");

        for engine in [EngineKind::Druid, EngineKind::Pinot, EngineKind::Athena] {
            assert!(
                matches!(
                    interactive_cli_dialect(engine),
                    DialectSupport::NotApplicable(_)
                ),
                "{engine:?} interactive CLI should be NotApplicable"
            );
        }

        assert!(matches!(backup_dialect(EngineKind::MsSql), DialectSupport::Todo(_)));

        for &engine in EngineKind::ALL {
            assert_eq!(
                backup_dialect(engine).is_supported(),
                engine.spec().features.supports_backup_restore,
                "{engine:?} backup_restore parity mismatch"
            );
        }
    }

    #[test]
    fn key_value_backup_has_no_sql_options_and_names_wrong_files() {
        let kv = backup_dialect(EngineKind::Redis).as_supported().unwrap();
        assert_eq!(kv.strategy(), BackupStrategy::BuiltInKeyValue);
        assert_eq!(kv.backup_tool(), None);
        assert!(kv.default_backup_format().is_single_file_snapshot());
        let format = RestoreFormat::KeyValueDump;
        assert!(!kv.supports_restore_stop_on_error(format));
        assert!(!kv.supports_restore_single_transaction(format));
        assert!(kv.restore_clean_label(format).is_some() && kv.supports_restore_replace());

        let probe = |header: &[u8], name: &str| kv.probe_restore_file(header, Path::new(name));
        assert_eq!(probe(&[0x1f, 0x8b, 8], "db0.mkv.gz"), Ok(format));
        for (header, name, says) in [
            (&b"SELECT 1;"[..], "a.sql", "key-value backup"),
            (b"PGDMP\x01", "a.dump", "PostgreSQL"),
            (SQLITE_MAGIC, "a.db", "SQLite"),
            (&0x8199_e26d_u32.to_le_bytes(), "a.archive", "MongoDB"),
        ] {
            let error = probe(header, name).unwrap_err();
            assert!(error.contains(says), "{error}");
        }
    }

    #[test]
    fn interactive_cli_dialect_three_state_registration_and_tools() {
        let pg = interactive_cli_dialect(EngineKind::Postgres)
            .as_supported()
            .expect("Postgres CLI supported");
        assert_eq!(pg.cli_tool(), ToolKind::Psql);
        assert_eq!(pg.display_name(), "psql");

        let my = interactive_cli_dialect(EngineKind::MySql)
            .as_supported()
            .expect("MySql CLI supported");
        assert_eq!(my.cli_tool(), ToolKind::MysqlClient);
        assert_eq!(my.display_name(), "mysql");
        assert_eq!(my.mysql_flavor(), Some(MysqlFlavor::OracleMysql));

        let maria = interactive_cli_dialect(EngineKind::MariaDb)
            .as_supported()
            .expect("MariaDb CLI supported");
        assert_eq!(maria.cli_tool(), ToolKind::MysqlClient);
        assert_eq!(maria.display_name(), "mariadb / mysql");
        assert_eq!(maria.mysql_flavor(), Some(MysqlFlavor::MariaDb));

        let sqlite = interactive_cli_dialect(EngineKind::Sqlite)
            .as_supported()
            .expect("Sqlite CLI supported");
        assert_eq!(sqlite.cli_tool(), ToolKind::Sqlite3);
        assert_eq!(sqlite.display_name(), "sqlite3");

        let duckdb = interactive_cli_dialect(EngineKind::DuckDb)
            .as_supported()
            .expect("DuckDb CLI supported");
        assert_eq!(duckdb.cli_tool(), ToolKind::DuckDbCli);
        assert_eq!(duckdb.display_name(), "duckdb");

        let ch = interactive_cli_dialect(EngineKind::ClickHouse)
            .as_supported()
            .expect("ClickHouse CLI supported");
        assert_eq!(ch.cli_tool(), ToolKind::ClickHouseClient);
        assert_eq!(ch.display_name(), "clickhouse-client");

        let rs = interactive_cli_dialect(EngineKind::Redshift)
            .as_supported()
            .expect("Redshift CLI supported");
        assert_eq!(rs.cli_tool(), ToolKind::Psql);
        assert_eq!(rs.display_name(), "psql");

        let qd = interactive_cli_dialect(EngineKind::QuestDb)
            .as_supported()
            .expect("QuestDb CLI supported");
        assert_eq!(qd.cli_tool(), ToolKind::Psql);
        assert_eq!(qd.display_name(), "psql");

        for engine in [EngineKind::Doris, EngineKind::StarRocks] {
            let olap = interactive_cli_dialect(engine)
                .as_supported()
                .unwrap_or_else(|| panic!("{engine:?} CLI should be Supported"));
            assert_eq!(olap.cli_tool(), ToolKind::MysqlClient);
            assert_eq!(olap.display_name(), "mysql");
            assert_eq!(olap.mysql_flavor(), Some(MysqlFlavor::OracleMysql));
        }

        let trino = interactive_cli_dialect(EngineKind::Trino)
            .as_supported()
            .expect("Trino CLI supported");
        assert_eq!(trino.cli_tool(), ToolKind::TrinoCli);
        assert_eq!(trino.display_name(), "trino");

        let presto = interactive_cli_dialect(EngineKind::Presto)
            .as_supported()
            .expect("Presto CLI supported");
        assert_eq!(presto.cli_tool(), ToolKind::PrestoCli);
        assert_eq!(presto.display_name(), "presto");

        let snow = interactive_cli_dialect(EngineKind::Snowflake)
            .as_supported()
            .expect("Snowflake CLI supported");
        assert_eq!(snow.cli_tool(), ToolKind::SnowCli);
        assert_eq!(snow.display_name(), "snow");

        let bq = interactive_cli_dialect(EngineKind::BigQuery)
            .as_supported()
            .expect("BigQuery CLI supported");
        assert_eq!(bq.cli_tool(), ToolKind::BigQueryCli);
        assert_eq!(bq.display_name(), "bq");

        let db = interactive_cli_dialect(EngineKind::Databricks)
            .as_supported()
            .expect("Databricks CLI supported");
        assert_eq!(db.cli_tool(), ToolKind::DatabricksCli);
        assert_eq!(db.display_name(), "databricks");

        for engine in [EngineKind::Druid, EngineKind::Pinot, EngineKind::Athena] {
            assert!(
                matches!(
                    interactive_cli_dialect(engine),
                    DialectSupport::NotApplicable(_)
                ),
                "{engine:?} interactive CLI should be NotApplicable"
            );
        }

        assert!(matches!(
            interactive_cli_dialect(EngineKind::MsSql),
            DialectSupport::Todo(_)
        ));

        for &engine in EngineKind::ALL {
            assert_eq!(
                interactive_cli_dialect(engine).is_supported(),
                engine.spec().features.supports_interactive_cli,
                "{engine:?} interactive_cli parity mismatch"
            );
        }
    }

    #[test]
    fn mariadb_prefers_mariadb_binaries_over_mysql() {
        assert_eq!(
            ToolKind::MysqlDump.binary_names_for(true),
            &["mariadb-dump", "mysqldump"]
        );
        assert_eq!(
            ToolKind::MysqlDump.binary_names_for(false),
            &["mysqldump", "mariadb-dump"]
        );
        assert_eq!(
            ToolKind::MysqlClient.binary_names_for(true),
            &["mariadb", "mysql"]
        );
        assert_eq!(
            ToolKind::MysqlClient.binary_names_for(false),
            &["mysql", "mariadb"]
        );
        assert_eq!(
            ToolKind::MysqlDump.display_name(EngineKind::MariaDb),
            "mariadb-dump / mysqldump"
        );
        assert_eq!(ToolKind::MysqlDump.display_name(EngineKind::MySql), "mysqldump");
    }

    #[test]
    fn dialect_formats_ui_flags_and_commands_match_engine_capabilities() {
        use manta_core::connection::EnvTag;

        let pg = backup_dialect(EngineKind::Postgres).as_supported().unwrap();
        assert_eq!(
            pg.supported_backup_formats(),
            &[
                BackupFormat::SqlPlain,
                BackupFormat::SqlGzip,
                BackupFormat::PgCustom
            ]
        );
        assert_eq!(pg.default_backup_format(), BackupFormat::SqlGzip);
        assert!(!pg.supports_backup_single_transaction());
        assert!(!pg.supports_backup_routines());
        assert!(pg.restore_clean_label(RestoreFormat::PgArchive).is_some());
        assert!(pg.restore_clean_label(RestoreFormat::SqlPlain).is_none());
        assert!(pg.supports_restore_single_transaction(RestoreFormat::SqlPlain));
        assert!(pg.supports_restore_stop_on_error(RestoreFormat::SqlPlain));

        let my = backup_dialect(EngineKind::MySql).as_supported().unwrap();
        let maria = backup_dialect(EngineKind::MariaDb).as_supported().unwrap();
        assert!(my.supports_backup_single_transaction() && my.supports_backup_routines());
        assert!(maria.supports_backup_single_transaction() && maria.supports_backup_routines());
        assert!(!my.supports_restore_single_transaction(RestoreFormat::SqlPlain));

        let sq = backup_dialect(EngineKind::Sqlite).as_supported().unwrap();
        assert_eq!(
            sq.supported_backup_formats(),
            &[
                BackupFormat::SqliteFile,
                BackupFormat::SqlPlain,
                BackupFormat::SqlGzip
            ]
        );
        assert_eq!(sq.default_backup_format(), BackupFormat::SqliteFile);
        assert!(sq.built_in_engine_label().is_some());
        assert!(sq.restore_clean_label(RestoreFormat::SqlGzip).is_some());
        assert!(sq.restore_clean_label(RestoreFormat::SqliteFile).is_none());
        assert!(!sq.supports_restore_stop_on_error(RestoreFormat::SqliteFile));
        assert!(sq.supports_restore_stop_on_error(RestoreFormat::SqlPlain));

        // Dialect command building directly through traits.
        let base = tempfile::tempdir().unwrap();
        let mut tmp = TempSecretDir::new(base.path()).unwrap();
        let dummy_maria = ToolInfo {
            path: PathBuf::from("/usr/bin/mariadb-dump"),
            version_line: None,
            mysql_flavor: None,
        };
        let mut maria_cfg = ConnectionConfig::new("ma", EngineKind::MariaDb, EnvTag::Local);
        maria_cfg.tls.enabled = false;
        let opts = BackupOptions::default_for(EngineKind::MariaDb);
        let mut bctx = BackupCommandContext {
            tool: &dummy_maria,
            cfg: &maria_cfg,
            secrets: &ResolvedSecrets::default(),
            database: "shop",
            tunnel_port: None,
            opts: &opts,
            temp_dir: &mut tmp,
        };
        let spec = maria.build_backup_command(&mut bctx).unwrap();
        assert!(spec.args.contains(&"--skip-ssl".to_string()));

        let maria_cli = interactive_cli_dialect(EngineKind::MariaDb)
            .as_supported()
            .unwrap();
        let mut cctx = CliCommandContext {
            tool: &ToolInfo {
                path: PathBuf::from("/usr/bin/mariadb"),
                version_line: None,
                mysql_flavor: None,
            },
            cfg: &maria_cfg,
            secrets: &ResolvedSecrets::default(),
            database: "shop",
            tunnel_port: None,
            temp_dir: &mut tmp,
        };
        let cli_spec = maria_cli.build_cli_command(&mut cctx).unwrap();
        assert!(cli_spec.args.contains(&"--skip-ssl".to_string()));
        assert!(cli_spec.args.contains(&"--database=shop".to_string()));

        let sql_file = base.path().join("x.sql");
        std::fs::write(&sql_file, b"SELECT 1;\n").unwrap();
        assert!(crate::backup::probe_restore_file(&sql_file, EngineKind::DuckDb).is_err());
    }

    #[test]
    fn clickhouse_cli_uses_native_port_default_and_override() {
        use manta_core::connection::{EngineOptions, EnvTag};

        assert!(matches!(
            backup_dialect(EngineKind::ClickHouse),
            DialectSupport::NotApplicable(_)
        ));

        let cli = interactive_cli_dialect(EngineKind::ClickHouse)
            .as_supported()
            .expect("ClickHouse interactive CLI should be Supported");
        assert_eq!(cli.display_name(), "clickhouse-client");

        let base = tempfile::tempdir().unwrap();
        let mut tmp = TempSecretDir::new(base.path()).unwrap();
        let tool = ToolInfo {
            path: PathBuf::from("/usr/bin/clickhouse-client"),
            version_line: None,
            mysql_flavor: None,
        };

        // Default HTTP 8123 -> native port 9000 (plain, no --secure).
        let mut ch_plain = ConnectionConfig::new("ch-plain", EngineKind::ClickHouse, EnvTag::Local);
        ch_plain.host = Some("ch.internal".into());
        ch_plain.port = Some(8123);
        ch_plain.username = Some("default".into());
        let plain_spec = cli
            .build_cli_command(&mut CliCommandContext {
                tool: &tool,
                cfg: &ch_plain,
                secrets: &ResolvedSecrets::default(),
                database: "analytics",
                tunnel_port: None,
                temp_dir: &mut tmp,
            })
            .unwrap();
        assert!(plain_spec.args.windows(2).any(|w| w == ["--port", "9000"]));
        assert!(!plain_spec.args.contains(&"--secure".to_string()));
        assert!(plain_spec.args.windows(2).any(|w| w == ["--host", "ch.internal"]));
        assert!(plain_spec.args.windows(2).any(|w| w == ["--database", "analytics"]));

        // TLS 8443 -> native port 9440 + --secure.
        let mut ch_tls = ConnectionConfig::new("ch-tls", EngineKind::ClickHouse, EnvTag::Prod);
        ch_tls.host = Some("ch.prod.internal".into());
        ch_tls.port = Some(8443);
        ch_tls.tls.enabled = true;
        let tls_spec = cli
            .build_cli_command(&mut CliCommandContext {
                tool: &tool,
                cfg: &ch_tls,
                secrets: &ResolvedSecrets {
                    password: Some("s3cr3t&pw<1>".into()),
                    ..Default::default()
                },
                database: "default",
                tunnel_port: None,
                temp_dir: &mut tmp,
            })
            .unwrap();
        assert!(tls_spec.args.windows(2).any(|w| w == ["--port", "9440"]));
        assert!(tls_spec.args.contains(&"--secure".to_string()));
        assert!(!tls_spec.args.iter().any(|a| a.contains("s3cr3t")));
        assert!(!format!("{tls_spec:?}").contains("s3cr3t"));

        // Explicit native_port: Some(19000) -> --port 19000.
        let mut ch_custom = ch_tls.clone();
        ch_custom.engine_options = Some(EngineOptions::ClickHouse {
            native_port: Some(19000),
        });
        assert_eq!(
            crate::backup::tools::interactive_cli_remote_port(&ch_plain),
            Some(9000)
        );
        assert_eq!(
            crate::backup::tools::interactive_cli_remote_port(&ch_tls),
            Some(9440)
        );
        assert_eq!(
            crate::backup::tools::interactive_cli_remote_port(&ch_custom),
            Some(19000)
        );
        let custom_spec = cli
            .build_cli_command(&mut CliCommandContext {
                tool: &tool,
                cfg: &ch_custom,
                secrets: &ResolvedSecrets::default(),
                database: "default",
                tunnel_port: None,
                temp_dir: &mut tmp,
            })
            .unwrap();
        assert!(custom_spec.args.windows(2).any(|w| w == ["--port", "19000"]));
        assert!(custom_spec.args.contains(&"--secure".to_string()));

        // Tunnel port overrides host/port to 127.0.0.1:<tunnel_port>, and ReadOnly adds --readonly=1.
        let mut ch_ro = ch_tls.clone();
        ch_ro.access_mode = AccessMode::ReadOnly;
        ch_ro.tls.ca_cert_path = Some(PathBuf::from("/certs/ca.pem"));
        let tunneled_spec = cli
            .build_cli_command(&mut CliCommandContext {
                tool: &tool,
                cfg: &ch_ro,
                secrets: &ResolvedSecrets {
                    password: Some("pw&<1>\"'".into()),
                    ..Default::default()
                },
                database: "analytics",
                tunnel_port: Some(49000),
                temp_dir: &mut tmp,
            })
            .unwrap();
        assert!(tunneled_spec.args.windows(2).any(|w| w == ["--host", "127.0.0.1"]));
        assert!(tunneled_spec.args.windows(2).any(|w| w == ["--port", "49000"]));
        assert!(tunneled_spec.args.contains(&"--readonly=1".to_string()));
        let cfg_arg = tunneled_spec
            .args
            .iter()
            .find(|a| a.starts_with("--config-file="))
            .expect("XML config file passed for password/TLS");
        let xml_path = cfg_arg.strip_prefix("--config-file=").unwrap();
        let xml_body = std::fs::read_to_string(xml_path).unwrap();
        assert!(xml_body.contains("<password>pw&amp;&lt;1&gt;&quot;&apos;</password>"));
        assert!(xml_body.contains("<caConfig>/certs/ca.pem</caConfig>"));
        assert!(xml_body.contains("<verificationMode>relaxed</verificationMode>"));
    }

    #[test]
    fn wave1_interactive_cli_uses_spec_defaults_and_read_only_guards() {
        use manta_core::connection::EnvTag;

        let base = tempfile::tempdir().unwrap();
        let mut tmp = TempSecretDir::new(base.path()).unwrap();
        let psql_tool = ToolInfo {
            path: PathBuf::from("/usr/bin/psql"),
            version_line: None,
            mysql_flavor: None,
        };
        let mysql_tool = ToolInfo {
            path: PathBuf::from("/usr/bin/mysql"),
            version_line: None,
            mysql_flavor: Some(MysqlFlavor::OracleMysql),
        };

        // Redshift defaults: port 5439, database dev, ReadOnly must NOT send PGOPTIONS default_transaction_read_only.
        let mut rs = ConnectionConfig::new("rs", EngineKind::Redshift, EnvTag::Prod);
        rs.host = Some("rs.us-east-1.redshift.amazonaws.com".into());
        rs.access_mode = AccessMode::ReadOnly;
        let rs_spec = interactive_cli_dialect(EngineKind::Redshift)
            .as_supported()
            .unwrap()
            .build_cli_command(&mut CliCommandContext {
                tool: &psql_tool,
                cfg: &rs,
                secrets: &ResolvedSecrets::default(),
                database: "",
                tunnel_port: None,
                temp_dir: &mut tmp,
            })
            .unwrap();
        assert!(rs_spec.args.windows(2).any(|w| w == ["-p", "5439"]));
        assert!(rs_spec.args.contains(&"--dbname=dev".to_string()));
        assert!(
            !rs_spec
                .env_additions
                .iter()
                .any(|(k, v)| k == "PGOPTIONS" && v.contains("default_transaction_read_only"))
        );
        assert_eq!(
            crate::backup::tools::interactive_cli_remote_port(&rs),
            Some(5439)
        );

        // QuestDB defaults: host 127.0.0.1, port 8812, user admin, db qdb, no PGOPTIONS.
        let mut qd = ConnectionConfig::new("qd", EngineKind::QuestDb, EnvTag::Local);
        qd.access_mode = AccessMode::ReadOnly;
        let qd_spec = interactive_cli_dialect(EngineKind::QuestDb)
            .as_supported()
            .unwrap()
            .build_cli_command(&mut CliCommandContext {
                tool: &psql_tool,
                cfg: &qd,
                secrets: &ResolvedSecrets::default(),
                database: "",
                tunnel_port: None,
                temp_dir: &mut tmp,
            })
            .unwrap();
        assert!(qd_spec.args.windows(2).any(|w| w == ["-h", "127.0.0.1"]));
        assert!(qd_spec.args.windows(2).any(|w| w == ["-p", "8812"]));
        assert!(qd_spec.args.windows(2).any(|w| w == ["-U", "admin"]));
        assert!(qd_spec.args.contains(&"--dbname=qdb".to_string()));
        assert!(!qd_spec.env_additions.iter().any(|(k, _)| k == "PGOPTIONS"));
        assert_eq!(
            crate::backup::tools::interactive_cli_remote_port(&qd),
            Some(8812)
        );

        // Doris & StarRocks defaults: host 127.0.0.1, port 9030, user root.
        for engine in [EngineKind::Doris, EngineKind::StarRocks] {
            let mut cfg = ConnectionConfig::new("olap", engine, EnvTag::Local);
            cfg.tls.enabled = false;
            let spec = interactive_cli_dialect(engine)
                .as_supported()
                .unwrap()
                .build_cli_command(&mut CliCommandContext {
                    tool: &mysql_tool,
                    cfg: &cfg,
                    secrets: &ResolvedSecrets::default(),
                    database: "analytics",
                    tunnel_port: None,
                    temp_dir: &mut tmp,
                })
                .unwrap();
            assert!(spec.args.windows(2).any(|w| w == ["-h", "127.0.0.1"]));
            assert!(spec.args.windows(2).any(|w| w == ["-P", "9030"]));
            assert!(spec.args.windows(2).any(|w| w == ["-u", "root"]));
            assert!(spec.args.contains(&"--database=analytics".to_string()));
            assert_eq!(
                crate::backup::tools::interactive_cli_remote_port(&cfg),
                Some(9030)
            );
        }
    }

    #[test]
    fn wave2_trino_and_presto_cli_build_safe_args_and_env_without_secret_leaks() {
        use manta_core::connection::{EngineOptions, EnvTag, HttpAuthMode};

        let base = tempfile::tempdir().unwrap();
        let mut tmp = TempSecretDir::new(base.path()).unwrap();

        for (engine, bin, env_var) in [
            (EngineKind::Trino, "trino", "TRINO_PASSWORD"),
            (EngineKind::Presto, "presto", "PRESTO_PASSWORD"),
        ] {
            let cli = interactive_cli_dialect(engine).as_supported().unwrap();
            let tool = ToolInfo {
                path: PathBuf::from(format!("/usr/bin/{bin}")),
                version_line: None,
                mysql_flavor: None,
            };

            let mut cfg = ConnectionConfig::new("olap", engine, EnvTag::Prod);
            cfg.host = Some("coord.internal".into());
            cfg.port = Some(8443);
            cfg.username = Some("-weird-user".into());
            cfg.tls.enabled = true;
            cfg.tls.danger_accept_invalid_certs = true;
            cfg.engine_options = Some(EngineOptions::TrinoPresto {
                catalog: Some("hive".into()),
                schema: Some("analytics".into()),
                auth_mode: HttpAuthMode::Basic,
            });
            let secrets = ResolvedSecrets {
                password: Some("top-secret-trino-pw".into()),
                ..Default::default()
            };

            let spec = cli
                .build_cli_command(&mut CliCommandContext {
                    tool: &tool,
                    cfg: &cfg,
                    secrets: &secrets,
                    database: "",
                    tunnel_port: None,
                    temp_dir: &mut tmp,
                })
                .unwrap();

            assert!(spec.args.contains(&"--server=https://coord.internal:8443".into()));
            assert!(spec.args.contains(&"--user=-weird-user".into()));
            assert!(spec.args.contains(&"--catalog=hive".into()));
            assert!(spec.args.contains(&"--schema=analytics".into()));
            assert!(spec.args.contains(&"--insecure".into()));
            assert!(spec.args.contains(&"--password".into()));
            assert!(!spec.args.iter().any(|a| a.contains("top-secret-trino-pw")));
            assert!(!format!("{spec:?}").contains("top-secret-trino-pw"));
            assert!(
                spec.env_additions
                    .contains(&(env_var.into(), "top-secret-trino-pw".into()))
            );
            assert!(spec.env_removals.contains(&"TRINO_PASSWORD".into()));
            assert!(spec.env_removals.contains(&"PRESTO_PASSWORD".into()));

            // Tunnel overrides host/port to 127.0.0.1:<tunnel_port> and active database overrides catalog.
            let tunneled = cli
                .build_cli_command(&mut CliCommandContext {
                    tool: &tool,
                    cfg: &cfg,
                    secrets: &ResolvedSecrets::default(),
                    database: "iceberg",
                    tunnel_port: Some(48080),
                    temp_dir: &mut tmp,
                })
                .unwrap();
            assert!(tunneled.args.contains(&"--server=https://127.0.0.1:48080".into()));
            assert!(tunneled.args.contains(&"--catalog=iceberg".into()));
            assert!(!tunneled.args.contains(&"--password".into()));
            assert!(tunneled.env_additions.is_empty());

            // Control characters in fields are rejected cleanly.
            let mut bad = cfg.clone();
            bad.username = Some("bad\nuser".into());
            assert!(
                cli.build_cli_command(&mut CliCommandContext {
                    tool: &tool,
                    cfg: &bad,
                    secrets: &ResolvedSecrets::default(),
                    database: "hive",
                    tunnel_port: None,
                    temp_dir: &mut tmp,
                })
                .is_err()
            );

            // Whitespace and URL delimiters in host are rejected cleanly.
            for bad_host in ["host name", "host/path", "user@host", "host?q=1", "host#frag"] {
                let mut bad_h = cfg.clone();
                bad_h.host = Some(bad_host.into());
                assert!(
                    cli.build_cli_command(&mut CliCommandContext {
                        tool: &tool,
                        cfg: &bad_h,
                        secrets: &ResolvedSecrets::default(),
                        database: "hive",
                        tunnel_port: None,
                        temp_dir: &mut tmp,
                    })
                    .is_err(),
                    "malformed host {bad_host:?} must be rejected"
                );
            }

            // IPv6 host is bracketed cleanly in `--server=`.
            let mut ipv6 = ConnectionConfig::new("olap-v6", engine, EnvTag::Local);
            ipv6.host = Some("::1".into());
            ipv6.port = Some(8080);
            ipv6.tls.enabled = false;
            let ipv6_spec = cli
                .build_cli_command(&mut CliCommandContext {
                    tool: &tool,
                    cfg: &ipv6,
                    secrets: &ResolvedSecrets::default(),
                    database: "",
                    tunnel_port: None,
                    temp_dir: &mut tmp,
                })
                .unwrap();
            assert!(ipv6_spec.args.contains(&"--server=http://[::1]:8080".into()));

            // BearerToken auth mode must NOT pass `--password` or password env var.
            let mut bearer_cfg = cfg.clone();
            bearer_cfg.engine_options = Some(EngineOptions::TrinoPresto {
                catalog: Some("hive".into()),
                schema: None,
                auth_mode: HttpAuthMode::BearerToken,
            });
            let bearer_spec = cli
                .build_cli_command(&mut CliCommandContext {
                    tool: &tool,
                    cfg: &bearer_cfg,
                    secrets: &ResolvedSecrets {
                        password: Some("stale-basic-pw".into()),
                        access_token: Some("jwt-token".into()),
                        ..Default::default()
                    },
                    database: "",
                    tunnel_port: None,
                    temp_dir: &mut tmp,
                })
                .unwrap();
            assert!(!bearer_spec.args.contains(&"--password".into()));
            assert!(bearer_spec.env_additions.is_empty());
            assert!(!bearer_spec.args.iter().any(|a| a.contains("jwt-token")));
            assert!(!bearer_spec.args.iter().any(|a| a.contains("stale-basic-pw")));
        }
    }

    fn synthetic_bson_doc(fields: &[(&str, &str)]) -> Vec<u8> {
        let mut body = Vec::new();
        for (k, v) in fields {
            body.push(0x02); // UTF-8 string
            body.extend_from_slice(k.as_bytes());
            body.push(0x00);
            let str_len = (v.len() + 1) as i32;
            body.extend_from_slice(&str_len.to_le_bytes());
            body.extend_from_slice(v.as_bytes());
            body.push(0x00);
        }
        let total_len = (4 + body.len() + 1) as i32;
        let mut doc = Vec::with_capacity(total_len as usize);
        doc.extend_from_slice(&total_len.to_le_bytes());
        doc.extend_from_slice(&body);
        doc.push(0x00);
        doc
    }

    fn synthetic_mongo_archive_header(dbs: &[&str]) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&0x6de2_9981u32.to_le_bytes());
        // Archive prelude header doc (no "db" field)
        out.extend_from_slice(&synthetic_bson_doc(&[("version", "0.1")]));
        // Collection metadata docs
        for (idx, db) in dbs.iter().enumerate() {
            let coll = format!("coll_{idx}");
            out.extend_from_slice(&synthetic_bson_doc(&[("db", db), ("collection", &coll)]));
        }
        // Terminator 0xFFFFFFFF
        out.extend_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
        out
    }

    #[test]
    fn mongo_backup_and_cli_never_put_secrets_in_args_and_escape_yaml() {
        use manta_core::connection::{EngineOptions, EnvTag};

        let secret = "p@ss: \"#word'\nline2";
        let base = tempfile::tempdir().unwrap();
        let mut tmp = TempSecretDir::new(base.path()).unwrap();

        let mut cfg = ConnectionConfig::new("mongo", EngineKind::MongoDb, EnvTag::Prod);
        cfg.host = Some("db1.internal".into());
        cfg.port = Some(27017);
        cfg.username = Some("admin:user".into());
        cfg.tls.enabled = true;
        cfg.engine_options = Some(EngineOptions::MongoDb {
            use_srv: false,
            additional_hosts: vec!["db2.internal:27017".into()],
            auth_source: Some("admin".into()),
            replica_set: Some("rs0".into()),
            read_preference: Some("secondaryPreferred".into()),
        });
        let secrets = ResolvedSecrets {
            password: Some(secret.into()),
            ..Default::default()
        };

        let backup = backup_dialect(EngineKind::MongoDb)
            .as_supported()
            .expect("MongoDb backup should be Supported");
        assert_eq!(backup.backup_tool(), Some(ToolKind::MongoDump));
        assert_eq!(backup.default_backup_format(), BackupFormat::MongoArchiveGzip);

        let mut opts = BackupOptions::default_for(EngineKind::MongoDb);
        opts.tables = vec!["users".into(), "orders".into()];
        opts.exclude_tables = vec!["logs".into()];

        let dump_tool = ToolInfo {
            path: PathBuf::from("/usr/bin/mongodump"),
            version_line: None,
            mysql_flavor: None,
        };
        let spec = backup
            .build_backup_command(&mut BackupCommandContext {
                tool: &dump_tool,
                cfg: &cfg,
                secrets: &secrets,
                database: "prod",
                tunnel_port: None,
                opts: &opts,
                temp_dir: &mut tmp,
            })
            .unwrap();

        assert!(!spec.args.iter().any(|a| a.contains("p@ss") || a.contains("word")));
        assert!(!format!("{spec:?}").contains("p@ss"));
        let cfg_arg = spec
            .args
            .iter()
            .find(|a| a.starts_with("--config="))
            .expect("mongodump must pass --config=<yml>");
        assert!(spec.args.iter().any(|a| a == "--db=prod"));
        assert!(spec.args.iter().any(|a| a == "--archive"));
        assert!(spec.args.iter().any(|a| a == "--gzip"));
        assert!(spec.args.iter().any(|a| a == "--excludeCollection=logs"));

        let yml_path = cfg_arg.strip_prefix("--config=").unwrap();
        let yml_contents = std::fs::read_to_string(yml_path).unwrap();
        assert!(yml_contents.starts_with("uri: \""), "{yml_contents}");
        assert_eq!(yml_contents.lines().count(), 1, "{yml_contents}");
        assert!(yml_contents.contains("db1.internal:27017,db2.internal:27017"));
        assert!(yml_contents.contains("authSource=admin"));
        assert!(yml_contents.contains("replicaSet=rs0"));
        assert!(yml_contents.contains("readPreference=secondaryPreferred"));
        assert!(yml_contents.contains("tls=true"));
        assert!(!yml_contents.contains("directConnection=true"));

        // Tunneled backup/CLI must target 127.0.0.1:<lp>, omit replicaSet, and set directConnection=true
        let tunneled_spec = backup
            .build_backup_command(&mut BackupCommandContext {
                tool: &dump_tool,
                cfg: &cfg,
                secrets: &secrets,
                database: "prod",
                tunnel_port: Some(47017),
                opts: &opts,
                temp_dir: &mut tmp,
            })
            .unwrap();
        let tunneled_yml_path = tunneled_spec
            .args
            .iter()
            .find_map(|a| a.strip_prefix("--config="))
            .unwrap();
        let tunneled_yml = std::fs::read_to_string(tunneled_yml_path).unwrap();
        assert!(tunneled_yml.contains("127.0.0.1:47017"), "{tunneled_yml}");
        assert!(tunneled_yml.contains("directConnection=true"), "{tunneled_yml}");
        assert!(!tunneled_yml.contains("replicaSet="), "{tunneled_yml}");

        // Single collection uses --collection=<c>
        let mut single_opts = BackupOptions::default_for(EngineKind::MongoDb);
        single_opts.format = BackupFormat::MongoArchive;
        single_opts.tables = vec!["users".into()];
        let single_spec = backup
            .build_backup_command(&mut BackupCommandContext {
                tool: &dump_tool,
                cfg: &cfg,
                secrets: &secrets,
                database: "prod",
                tunnel_port: None,
                opts: &single_opts,
                temp_dir: &mut tmp,
            })
            .unwrap();
        assert!(single_spec.args.iter().any(|a| a == "--collection=users"));
        assert!(!single_spec.args.iter().any(|a| a == "--gzip"));

        // Interactive CLI (`mongosh`): zero secrets in args, MANTA_MONGO_URI in env + connect.js
        let cli_dialect = interactive_cli_dialect(EngineKind::MongoDb)
            .as_supported()
            .expect("MongoDb interactive CLI should be Supported");
        assert_eq!(cli_dialect.cli_tool(), ToolKind::Mongosh);
        let mongosh_tool = ToolInfo {
            path: PathBuf::from("/usr/bin/mongosh"),
            version_line: None,
            mysql_flavor: None,
        };
        let cli = cli_dialect
            .build_cli_command(&mut CliCommandContext {
                tool: &mongosh_tool,
                cfg: &cfg,
                secrets: &secrets,
                database: "prod",
                tunnel_port: None,
                temp_dir: &mut tmp,
            })
            .unwrap();
        assert!(!cli.args.iter().any(|a| a.contains("p@ss") || a.contains("word")));
        assert!(!format!("{cli:?}").contains("p@ss"));
        assert!(cli.args.contains(&"--nodb".to_string()));
        assert!(cli.args.contains(&"--shell".to_string()));
        assert!(cli.env_additions.iter().any(|(k, _)| k == "MANTA_MONGO_URI"));
        let file_idx = cli
            .args
            .iter()
            .position(|a| a == "--file")
            .expect("mongosh must pass --file <connect.js>");
        let js_contents = std::fs::read_to_string(&cli.args[file_idx + 1]).unwrap();
        assert!(js_contents.contains("delete process.env.MANTA_MONGO_URI"));
        assert!(js_contents.contains("db = connect("));
    }

    #[test]
    fn mongo_archive_probe_extracts_source_dbs_and_remaps_namespaces() {
        use manta_core::connection::EnvTag;

        let archive_bytes = synthetic_mongo_archive_header(&["prod", "prod"]);
        let dbs = crate::backup::parse_mongo_archive_source_dbs(&mut &archive_bytes[..]).unwrap();
        assert_eq!(dbs, vec!["prod"]);

        let base = tempfile::tempdir().unwrap();
        let mut tmp = TempSecretDir::new(base.path()).unwrap();
        let mut cfg = ConnectionConfig::new("mongo", EngineKind::MongoDb, EnvTag::Local);
        cfg.host = Some("127.0.0.1".into());
        cfg.tls.enabled = false;
        let restore_tool = ToolInfo {
            path: PathBuf::from("/usr/bin/mongorestore"),
            version_line: None,
            mysql_flavor: None,
        };
        let backup = backup_dialect(EngineKind::MongoDb).as_supported().unwrap();

        let opts = RestoreOptions {
            clean_before_restore: true,
            stop_on_error: true,
            single_transaction: false,
            source_database: Some("prod".into()),
            replace_existing: false,
            custom_tool_path: None,
        };
        let source_dbs = vec!["prod".to_string()];
        let spec = backup
            .build_restore_command(&mut RestoreCommandContext {
                tool: &restore_tool,
                cfg: &cfg,
                secrets: &ResolvedSecrets::default(),
                database: "staging",
                tunnel_port: None,
                format: RestoreFormat::MongoArchiveGzip,
                input_path: Path::new("/tmp/prod.archive.gz"),
                opts: &opts,
                source_databases: &source_dbs,
                temp_dir: &mut tmp,
            })
            .unwrap();
        assert!(spec.args.contains(&"--archive".to_string()));
        assert!(spec.args.contains(&"--gzip".to_string()));
        assert!(spec.args.contains(&"--nsInclude=prod.*".to_string()));
        assert!(spec.args.contains(&"--nsFrom=prod.*".to_string()));
        assert!(spec.args.contains(&"--nsTo=staging.*".to_string()));
        assert!(spec.args.contains(&"--drop".to_string()));
        assert!(spec.args.contains(&"--stopOnError".to_string()));

        // Multi-DB archive without explicit source_database must be rejected!
        let multi_dbs = vec!["analytics".to_string(), "prod".to_string()];
        let ambiguous_opts = RestoreOptions {
            source_database: None,
            ..Default::default()
        };
        let err = backup
            .build_restore_command(&mut RestoreCommandContext {
                tool: &restore_tool,
                cfg: &cfg,
                secrets: &ResolvedSecrets::default(),
                database: "staging",
                tunnel_port: None,
                format: RestoreFormat::MongoArchiveGzip,
                input_path: Path::new("/tmp/multi.archive.gz"),
                opts: &ambiguous_opts,
                source_databases: &multi_dbs,
                temp_dir: &mut tmp,
            })
            .unwrap_err();
        assert!(err.contains("multiple databases"), "{err}");
    }

    #[test]
    fn mongo_uri_rejects_delimiters_in_additional_hosts_and_sets_default_auth_source_for_mongosh() {
        use manta_core::connection::{EngineOptions, EnvTag};

        let base = tempfile::tempdir().unwrap();
        let mut tmp = TempSecretDir::new(base.path()).unwrap();
        let backup = backup_dialect(EngineKind::MongoDb).as_supported().unwrap();
        let cli_dialect = interactive_cli_dialect(EngineKind::MongoDb)
            .as_supported()
            .unwrap();
        let dump_tool = ToolInfo {
            path: PathBuf::from("/usr/bin/mongodump"),
            version_line: None,
            mysql_flavor: None,
        };
        let mongosh_tool = ToolInfo {
            path: PathBuf::from("/usr/bin/mongosh"),
            version_line: None,
            mysql_flavor: None,
        };
        let opts = BackupOptions::default_for(EngineKind::MongoDb);

        // Reject whitespace and URL delimiter injection in additional_hosts
        for bad_host in [
            "db2.internal:27017/evil",
            "user@db2.internal:27017",
            "db2.internal:27017?tls=false",
            "db2.internal:27017#frag",
            "db2.internal:27017,db3.internal:27017",
            "db2 bad:27017",
        ] {
            let mut cfg = ConnectionConfig::new("mongo", EngineKind::MongoDb, EnvTag::Local);
            cfg.host = Some("db1.internal".into());
            cfg.engine_options = Some(EngineOptions::MongoDb {
                use_srv: false,
                additional_hosts: vec![bad_host.into()],
                auth_source: None,
                replica_set: None,
                read_preference: None,
            });
            let err = backup
                .build_backup_command(&mut BackupCommandContext {
                    tool: &dump_tool,
                    cfg: &cfg,
                    secrets: &ResolvedSecrets::default(),
                    database: "app",
                    tunnel_port: None,
                    opts: &opts,
                    temp_dir: &mut tmp,
                })
                .unwrap_err();
            assert!(
                err.contains("Additional host"),
                "expected rejection for `{bad_host}`, got: {err}"
            );
        }

        // Reject control chars in --collection and --excludeCollection
        let mut base_cfg = ConnectionConfig::new("mongo", EngineKind::MongoDb, EnvTag::Local);
        base_cfg.host = Some("db1.internal".into());
        let mut bad_coll_opts = BackupOptions::default_for(EngineKind::MongoDb);
        bad_coll_opts.tables = vec!["users\n--evil".into()];
        assert!(
            backup
                .build_backup_command(&mut BackupCommandContext {
                    tool: &dump_tool,
                    cfg: &base_cfg,
                    secrets: &ResolvedSecrets::default(),
                    database: "app",
                    tunnel_port: None,
                    opts: &bad_coll_opts,
                    temp_dir: &mut tmp,
                })
                .is_err()
        );
        let mut bad_excl_opts = BackupOptions::default_for(EngineKind::MongoDb);
        bad_excl_opts.tables = vec!["users".into(), "orders".into()];
        bad_excl_opts.exclude_tables = vec!["logs\x00bad".into()];
        assert!(
            backup
                .build_backup_command(&mut BackupCommandContext {
                    tool: &dump_tool,
                    cfg: &base_cfg,
                    secrets: &ResolvedSecrets::default(),
                    database: "app",
                    tunnel_port: None,
                    opts: &bad_excl_opts,
                    temp_dir: &mut tmp,
                })
                .is_err()
        );

        // mongosh URI emits authSource=admin when user is set, auth_source is empty, !use_srv, and db != "admin"
        let mut cli_cfg = ConnectionConfig::new("mongo", EngineKind::MongoDb, EnvTag::Local);
        cli_cfg.host = Some("db1.internal".into());
        cli_cfg.port = Some(27017);
        cli_cfg.username = Some("alice".into());
        cli_cfg.engine_options = Some(EngineOptions::MongoDb {
            use_srv: false,
            additional_hosts: Vec::new(),
            auth_source: None,
            replica_set: None,
            read_preference: None,
        });
        let cli = cli_dialect
            .build_cli_command(&mut CliCommandContext {
                tool: &mongosh_tool,
                cfg: &cli_cfg,
                secrets: &ResolvedSecrets {
                    password: Some("secret123".into()),
                    ..Default::default()
                },
                database: "app",
                tunnel_port: None,
                temp_dir: &mut tmp,
            })
            .unwrap();
        let uri = cli
            .env_additions
            .iter()
            .find_map(|(k, v)| (k == "MANTA_MONGO_URI").then_some(v.as_str()))
            .expect("MANTA_MONGO_URI present");
        assert!(
            uri.contains("/app?authSource=admin") || uri.contains("authSource=admin"),
            "expected authSource=admin in mongosh URI: {uri}"
        );

        // SRV with empty auth_source must NOT force authSource=admin (preserve DNS TXT authSource)
        let mut srv_cfg = cli_cfg.clone();
        srv_cfg.engine_options = Some(EngineOptions::MongoDb {
            use_srv: true,
            additional_hosts: Vec::new(),
            auth_source: None,
            replica_set: None,
            read_preference: None,
        });
        let srv_cli = cli_dialect
            .build_cli_command(&mut CliCommandContext {
                tool: &mongosh_tool,
                cfg: &srv_cfg,
                secrets: &ResolvedSecrets {
                    password: Some("secret123".into()),
                    ..Default::default()
                },
                database: "app",
                tunnel_port: None,
                temp_dir: &mut tmp,
            })
            .unwrap();
        let srv_uri = srv_cli
            .env_additions
            .iter()
            .find_map(|(k, v)| (k == "MANTA_MONGO_URI").then_some(v.as_str()))
            .expect("MANTA_MONGO_URI present");
        assert!(
            !srv_uri.contains("authSource="),
            "SRV URI should not force authSource=admin: {srv_uri}"
        );
    }

    fn redis_cli(
        version: &str,
        cfg: &ConnectionConfig,
        secrets: &ResolvedSecrets,
        database: &str,
        tunnel_port: Option<u16>,
        temp_dir: &mut TempSecretDir,
    ) -> Result<CommandSpec, String> {
        let tool = ToolInfo {
            path: PathBuf::from("/usr/bin/redis-cli"),
            version_line: Some(version.into()),
            mysql_flavor: None,
        };
        let cli = interactive_cli_dialect(EngineKind::Redis).as_supported().unwrap();
        cli.build_cli_command(&mut CliCommandContext {
            tool: &tool,
            cfg,
            secrets,
            database,
            tunnel_port,
            temp_dir,
        })
    }

    /// The command without TLS, a tunnel or an open database.
    fn plain_redis_cli(cfg: &ConnectionConfig, password: Option<&str>) -> Result<CommandSpec, String> {
        let base = tempfile::tempdir().unwrap();
        let secrets = ResolvedSecrets {
            password: password.map(Into::into),
            ..Default::default()
        };
        let mut tmp = TempSecretDir::new(base.path()).unwrap();
        redis_cli("redis-cli 6.2.24", cfg, &secrets, "", None, &mut tmp)
    }

    fn redis_cfg() -> ConnectionConfig {
        use manta_core::connection::EnvTag;
        ConnectionConfig::new("kv", EngineKind::Redis, EnvTag::Local)
    }

    /// The value after option `name`.
    fn option<'a>(spec: &'a CommandSpec, name: &str) -> Option<&'a str> {
        let at = spec.args.iter().position(|a| a == name)?;
        spec.args.get(at + 1).map(String::as_str)
    }

    #[test]
    fn redis_cli_keeps_the_password_out_of_args() {
        let mut cfg = redis_cfg();
        cfg.host = Some("cache.internal".into());
        cfg.port = Some(6380);
        cfg.username = Some("bob".into());
        cfg.default_database = Some("db3".into());
        let spec = plain_redis_cli(&cfg, Some("p@ss")).unwrap();
        assert_eq!(
            spec.args,
            ["-h", "cache.internal", "-p", "6380", "-n", "3", "--user", "bob"]
        );
        assert_eq!(spec.env_additions, [("REDISCLI_AUTH".into(), "p@ss".into())]);
        assert!(!format!("{spec:?}").contains("p@ss"));
    }

    #[test]
    fn redis_cli_follows_the_slots_only_in_a_cluster() {
        use manta_core::connection::EngineOptions;
        use manta_core::keyvalue::KvTopology;
        for topology in [KvTopology::Standalone, KvTopology::Cluster, KvTopology::Sentinel] {
            let mut cfg = redis_cfg();
            cfg.engine_options = Some(EngineOptions::Redis {
                topology,
                extra_nodes: Vec::new(),
                sentinel_master: None,
                sentinel_uses_auth: false,
                key_separator: None,
            });
            let spec = plain_redis_cli(&cfg, None).unwrap();
            let follows = spec.args.iter().any(|arg| arg == "-c");
            assert_eq!(follows, topology == KvTopology::Cluster, "{topology:?}");
        }
    }

    #[test]
    fn redis_cli_connects_like_the_driver() {
        let mut cfg = redis_cfg();
        cfg.username = Some("bob".into());
        cfg.default_database = Some("db3".into());
        // Without a password the driver sends no user, and the user's own shell must not add one.
        for password in [None, Some("")] {
            let spec = plain_redis_cli(&cfg, password).unwrap();
            assert_eq!(spec.args, ["-h", "127.0.0.1", "-p", "6379", "-n", "3"]);
            assert!(spec.env_additions.is_empty());
            for name in ["REDISCLI_AUTH", "VALKEYCLI_AUTH", "VALKEYCLI_USER"] {
                assert!(spec.env_removals.contains(&name.into()), "{name}");
            }
        }
        cfg.username = Some("  ".into());
        let spec = plain_redis_cli(&cfg, Some("p@ss")).unwrap();
        assert_eq!(option(&spec, "--user"), None);

        cfg.host = Some("[::1]".into());
        assert_eq!(option(&plain_redis_cli(&cfg, None).unwrap(), "-h"), Some("::1"));

        // The open database wins over the default one.
        let base = tempfile::tempdir().unwrap();
        let mut tmp = TempSecretDir::new(base.path()).unwrap();
        let secrets = ResolvedSecrets::default();
        let spec = redis_cli("redis-cli 6.2.24", &cfg, &secrets, "db7", None, &mut tmp).unwrap();
        assert_eq!(option(&spec, "-n"), Some("7"));
    }

    #[test]
    fn redis_cli_tls_through_a_tunnel() {
        let base = tempfile::tempdir().unwrap();
        let mut tmp = TempSecretDir::new(base.path()).unwrap();
        let mut cfg = redis_cfg();
        cfg.host = Some("db.internal".into());
        cfg.tls.enabled = true;
        cfg.tls.ca_cert_path = Some("/etc/ca.pem".into());
        cfg.tls.client_cert_path = Some("/etc/client.pem".into());
        let secrets = ResolvedSecrets {
            tls_client_key_pem: Some("CLIENT KEY".into()),
            ..Default::default()
        };
        let mut build = |cfg: &ConnectionConfig, secrets: &ResolvedSecrets| {
            redis_cli("redis-cli 8.12.2", cfg, secrets, "db0", Some(41000), &mut tmp)
        };
        let spec = build(&cfg, &secrets).unwrap();
        assert!(spec.args.contains(&"--tls".into()));
        assert!(!spec.args.contains(&"--insecure".into()));
        assert_eq!(option(&spec, "-h"), Some("127.0.0.1"));
        assert_eq!(option(&spec, "-p"), Some("41000"));
        assert_eq!(option(&spec, "--sni"), Some("db.internal"));
        assert_eq!(option(&spec, "--tls-expected-peer-name"), Some("db.internal"));
        assert_eq!(option(&spec, "--cacert"), Some("/etc/ca.pem"));
        assert_eq!(option(&spec, "--cert"), Some("/etc/client.pem"));
        let key = PathBuf::from(option(&spec, "--key").unwrap());
        assert_eq!(std::fs::read_to_string(&key).unwrap(), "CLIENT KEY");
        assert!(!format!("{spec:?}").contains("CLIENT KEY"));

        assert!(build(&cfg, &ResolvedSecrets::default()).unwrap_err().contains("no client key"));
        cfg.tls.client_cert_path = None;
        assert!(build(&cfg, &secrets).unwrap_err().contains("no client certificate"));

        // An IP address is checked too, but it cannot be a server name.
        cfg.host = Some("10.0.0.5".into());
        let spec = build(&cfg, &ResolvedSecrets::default()).unwrap();
        assert_eq!(option(&spec, "--sni"), None);
        assert_eq!(option(&spec, "--tls-expected-peer-name"), Some("10.0.0.5"));
        assert_eq!(key.parent(), Some(tmp.path()));
    }

    #[test]
    fn redis_cli_never_checks_less_than_the_connection_asks() {
        let base = tempfile::tempdir().unwrap();
        let mut cfg = redis_cfg();
        cfg.host = Some("db.internal".into());
        cfg.tls.enabled = true;
        cfg.tls.ca_cert_path = Some("/missing/ca.pem".into());
        let secrets = ResolvedSecrets::default();
        let mut tmp = TempSecretDir::new(base.path()).unwrap();
        let mut build = |version: &str, cfg: &ConnectionConfig| {
            redis_cli(version, cfg, &secrets, "db0", None, &mut tmp)
        };
        for version in ["redis-cli 8.10.5", "redis-cli 7.2.17", "valkey-cli 9.1.0", "?"] {
            let error = build(version, &cfg).unwrap_err();
            assert!(error.contains(version) && error.contains("8.12"), "{error}");
        }
        for version in ["redis-cli 8.12.0", "redis-cli 8.14.1 (git:0a1b2c3d)", "redis-cli 9.0.0"] {
            assert!(build(version, &cfg).is_ok(), "{version}");
        }

        // The connection accepts any certificate, so an older tool checks no less.
        cfg.tls.danger_accept_invalid_certs = true;
        let spec = build("valkey-cli 8.1.13", &cfg).unwrap();
        assert!(spec.args.contains(&"--insecure".into()));
        assert_eq!(option(&spec, "--sni"), Some("db.internal"));
        assert_eq!(option(&spec, "--tls-expected-peer-name"), None);
        assert_eq!(option(&spec, "--cacert"), None);
    }

    #[test]
    fn related_engines_prefer_their_own_cli() {
        for (engine, binaries) in [
            (EngineKind::Valkey, ["valkey-cli", "redis-cli"]),
            (EngineKind::KeyDb, ["keydb-cli", "redis-cli"]),
            (EngineKind::Dragonfly, ["redis-cli", "valkey-cli"]),
        ] {
            let cli = interactive_cli_dialect(engine).as_supported().unwrap();
            assert_eq!(cli.cli_tool().binary_names_for(false), &binaries);
            assert!(cli.display_name().starts_with(binaries[0]));
            assert!(cli.install_hint().contains(binaries[0]));
            assert!(cli.read_only_refusal().is_some());
        }
    }

    #[test]
    fn redis_cli_refuses_read_only_connections() {
        let mut cfg = redis_cfg();
        cfg.access_mode = AccessMode::ReadOnly;
        let error = plain_redis_cli(&cfg, None).unwrap_err();
        assert!(error.contains("Read-Only"), "{error}");
    }

    #[test]
    fn redis_cli_tool_is_redis_cli_or_valkey_cli() {
        let cli = interactive_cli_dialect(EngineKind::Redis).as_supported().unwrap();
        assert_eq!(cli.cli_tool().binary_names_for(false), &["redis-cli", "valkey-cli"]);
        for name in ["redis-cli", "valkey-cli"] {
            assert!(cli.install_hint().contains(name), "{}", cli.install_hint());
        }
        let mut cfg = redis_cfg();
        assert_eq!(cli.remote_port(&cfg), Some(6379));
        cfg.port = Some(6380);
        assert_eq!(cli.remote_port(&cfg), Some(6380));
    }
}
