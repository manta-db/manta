//! Domain dialect traits and exhaustive 3-state registration for database Backup/Restore and
//! interactive external CLI terminals.

use std::path::Path;

use manta_core::connection::{AccessMode, ConnectionConfig, EngineKind, ResolvedSecrets};
use manta_core::engine_spec::DialectSupport;

use super::duckdb::is_duckdb_magic;
use super::temp_secrets::TempSecretDir;
use super::tools::{
    CommandSpec, MysqlFlavor, ToolInfo, ToolKind, append_mysql_connection, append_pg_connection,
    build_mysql_dump_command_with_flavor, build_mysql_restore_command_with_flavor,
    build_pg_dump_command, build_pg_restore_command, default_env_removals,
};
use super::{BackupFormat, BackupOptions, RestoreFileProbe, RestoreFormat, RestoreOptions};

const SQLITE_MAGIC: &[u8; 16] = b"SQLite format 3\0";

/// Strategy used by an engine's [`BackupDialect`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackupStrategy {
    ExternalCli,
    BuiltInSqlite,
    BuiltInDuckDb,
}

impl BackupStrategy {
    /// True for built-in in-process backup/restore strategies (no external CLI required).
    pub fn is_built_in(self) -> bool {
        matches!(self, Self::BuiltInSqlite | Self::BuiltInDuckDb)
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

    fn restore_clean_label(&self, _format: RestoreFormat) -> Option<&'static str> {
        None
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

pub struct PostgresCli;
pub struct MysqlCli {
    flavor: MysqlFlavor,
}
pub struct SqliteCli;
pub struct DuckDbCli;

pub static POSTGRES_CLI: PostgresCli = PostgresCli;
pub static MYSQL_CLI: MysqlCli = MysqlCli {
    flavor: MysqlFlavor::OracleMysql,
};
pub static MARIADB_CLI: MysqlCli = MysqlCli {
    flavor: MysqlFlavor::MariaDb,
};
pub static SQLITE_CLI: SqliteCli = SqliteCli;
pub static DUCKDB_CLI: DuckDbCli = DuckDbCli;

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
        append_pg_connection(
            ctx.cfg,
            ctx.secrets,
            ctx.database,
            ctx.tunnel_port,
            ctx.temp_dir,
            &mut args,
            &mut env,
        )?;
        if ctx.cfg.access_mode == AccessMode::ReadOnly {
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
        if !ctx.database.trim().is_empty() {
            args.push(format!("--database={}", ctx.database));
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
                "Encrypted SQLCipher databases cannot be opened directly in standard `sqlite3`"
                    .into(),
            );
        }
        let path = ctx
            .cfg
            .file_path
            .as_ref()
            .ok_or_else(|| "SQLite connection has no database file path".to_string())?;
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

// ------------------------------------------------------------------ Backup & Restore dialects

pub struct PostgresBackup;
pub struct MysqlBackup {
    flavor: MysqlFlavor,
}
pub struct SqliteBackup;
pub struct DuckDbBackup;

pub static POSTGRES_BACKUP: PostgresBackup = PostgresBackup;
pub static MYSQL_BACKUP: MysqlBackup = MysqlBackup {
    flavor: MysqlFlavor::OracleMysql,
};
pub static MARIADB_BACKUP: MysqlBackup = MysqlBackup {
    flavor: MysqlFlavor::MariaDb,
};
pub static SQLITE_BACKUP: SqliteBackup = SqliteBackup;
pub static DUCKDB_BACKUP: DuckDbBackup = DuckDbBackup;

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
            "Gzipped tarballs (.tar.gz / .tgz) are not supported; extract first or use .sql.gz / .dump"
                .into(),
        );
    }

    // 1. PostgreSQL custom archive (`PGDMP`) or POSIX `ustar` tar archive.
    let is_pgdmp = header.len() >= 5 && &header[..5] == b"PGDMP";
    let is_tar = header.len() >= 262 && &header[257..262] == b"ustar";
    if is_pgdmp || is_tar {
        if !accepts.pg_archive {
            return Err("PostgreSQL archive files can only be restored into PostgreSQL".into());
        }
        return Ok(RestoreFormat::PgArchive);
    }

    // 2. SQLite binary database file (`SQLite format 3\0`).
    if header.len() >= 16 && &header[..16] == SQLITE_MAGIC {
        if !accepts.sqlite_file {
            return Err("SQLite database files can only be restored into SQLite".into());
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
            return Err("DuckDB database files can only be restored into DuckDB".into());
        }
    }

    if !accepts.sql_scripts {
        return Err(
            "File does not have a valid DuckDB database header (expected DUCK magic at bytes 8..12)"
                .into(),
        );
    }

    // 4. Gzip-compressed SQL script (`\x1f\x8b`).
    if header.len() >= 2 && header[0] == 0x1f && header[1] == 0x8b {
        return Ok(RestoreFormat::SqlGzip);
    }

    // 5. Guard against incompatible extensions or binary files being treated as plain SQL.
    if lower_name.ends_with(".dump") || lower_name.ends_with(".backup") || lower_name.ends_with(".tar") {
        return Err("File does not have a valid PostgreSQL archive header".into());
    }
    if lower_name.ends_with(".db") || lower_name.ends_with(".sqlite") || lower_name.ends_with(".sqlite3") {
        return Err("File does not have a valid SQLite 3 database header".into());
    }
    if is_duck_ext {
        return Err("File does not have a valid DuckDB database header".into());
    }
    if header.contains(&0) {
        return Err("File appears to be binary and is not a recognized backup archive".into());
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
            .then_some("Clean existing objects before restore (--clean --if-exists)")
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
        Some("SQLite native engine (built-in — no external CLI required)")
    }

    fn restore_clean_label(&self, format: RestoreFormat) -> Option<&'static str> {
        matches!(format, RestoreFormat::SqlPlain | RestoreFormat::SqlGzip)
            .then_some("Start from a clean empty database (replaces all tables)")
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
        Some("DuckDB native engine (built-in — no external CLI required)")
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
        EngineKind::ClickHouse => DialectSupport::Todo("ClickHouse clickhouse-backup"),
        EngineKind::MongoDb => DialectSupport::Todo("MongoDB mongodump/mongorestore"),
        EngineKind::Redis => DialectSupport::Todo("Redis RDB/AOF backup & restore"),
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
        EngineKind::ClickHouse => DialectSupport::Todo("ClickHouse clickhouse-client CLI"),
        EngineKind::MongoDb => DialectSupport::Todo("MongoDB mongosh interactive CLI"),
        EngineKind::Redis => DialectSupport::Todo("Redis redis-cli interactive CLI"),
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
        };
        assert_eq!(
            pg.restore_tools(Some(&pg_archive_probe)),
            &[ToolKind::PgRestore]
        );
        let sql_script_probe = RestoreFileProbe {
            path: PathBuf::from("a.sql"),
            format: RestoreFormat::SqlPlain,
            file_size: 100,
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
            EngineKind::MsSql,
            EngineKind::ClickHouse,
            EngineKind::MongoDb,
            EngineKind::Redis,
        ] {
            assert!(
                matches!(backup_dialect(engine), DialectSupport::Todo(_)),
                "{engine:?} backup should be Todo"
            );
        }

        for &engine in EngineKind::ALL {
            assert_eq!(
                backup_dialect(engine).is_supported(),
                engine.spec().features.supports_backup_restore,
                "{engine:?} backup_restore parity mismatch"
            );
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

        for engine in [
            EngineKind::MsSql,
            EngineKind::ClickHouse,
            EngineKind::MongoDb,
            EngineKind::Redis,
        ] {
            assert!(
                matches!(interactive_cli_dialect(engine), DialectSupport::Todo(_)),
                "{engine:?} interactive CLI should be Todo"
            );
        }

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
}
