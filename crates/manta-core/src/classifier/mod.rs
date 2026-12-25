//! Multi-dialect SQL, MongoDB MQL, and Redis CLI classification for bridge read/write policy enforcement.

pub mod mongo;
pub mod mql_relax;
pub mod redis;

use std::ops::ControlFlow;

use serde::{Deserialize, Serialize};
use sqlparser::ast::{
    ContextModifier, Expr, ObjectName, Select, Set, Statement, TableFactor, Visit, Visitor,
};
use sqlparser::dialect::{
    BigQueryDialect, ClickHouseDialect, DatabricksDialect, Dialect, DuckDbDialect, GenericDialect,
    MsSqlDialect, MySqlDialect, PostgreSqlDialect, RedshiftSqlDialect, SQLiteDialect,
    SnowflakeDialect,
};
use sqlparser::parser::Parser;
use sqlparser::tokenizer::{Token, Tokenizer};

use crate::connection::EngineKind;
use crate::engine_spec::{ClassifierKind, EngineSpec, SqlParserDialectKind, SqlSyntaxSpec};

/// Coarse safety classification for a parsed SQL statement or batch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum StatementKind {
    /// Strictly read-only query or metadata inspection (`SELECT`, `SHOW`, `DESCRIBE`, `EXPLAIN SELECT`).
    Read,
    /// Data mutation (`INSERT`, `UPDATE`, `DELETE`, `MERGE`, `SELECT INTO`, `COPY`, writable CTEs).
    Write,
    /// Schema, privilege, or structural definition change (`CREATE`, `ALTER`, `DROP`, `TRUNCATE`, `GRANT`, `REVOKE`).
    Ddl,
    /// Session-scoped state mutation unsafe on pooled connections (`USE`, `SET`, `RESET`, `ATTACH`).
    SessionSwitch,
    /// Empty, unparseable, non-SQL, or unrecognized statement requiring conservative gating.
    Unknown,
}

impl StatementKind {
    /// Returns `true` only when every statement and nested subquery/CTE is strictly read-only.
    pub fn is_read_only(self) -> bool {
        matches!(self, Self::Read)
    }

    fn rank(self) -> u8 {
        match self {
            Self::Read => 0,
            Self::Write => 1,
            Self::Ddl => 2,
            Self::Unknown => 3,
            Self::SessionSwitch => 4,
        }
    }
}

/// Result of classifying a SQL input string for a specific database engine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Classification {
    pub kind: StatementKind,
    pub statement_count: usize,
    pub reason: String,
}

impl Classification {
    /// Returns `true` when the classified input is strictly read-only.
    pub fn is_read_only(&self) -> bool {
        self.kind.is_read_only()
    }
}

/// Conservative SQL AST classifier powered by `sqlparser`.
pub struct QueryClassifier;

impl QueryClassifier {
    /// Parses `input` using `engine`'s query language and classifies the entire batch conservatively.
    ///
    /// Any parse failure, empty statement batch, writable CTE, `SELECT ... INTO`,
    /// mutating `EXPLAIN ANALYZE`, or mixed read/write batch promotes the result away from `Read`.
    pub fn classify(engine: EngineKind, input: &str) -> Classification {
        classify_with_spec(engine.spec(), input)
    }
}

pub(crate) fn classify_with_spec(spec: &EngineSpec, input: &str) -> Classification {
    match spec.classifier {
        ClassifierKind::MongoMql => mongo::classify_mongo(input),
        ClassifierKind::RedisCli => redis::classify_redis(input),
        ClassifierKind::Sql => {
            let Some(sql) = spec.sql.as_ref() else {
                return Classification {
                    kind: StatementKind::Unknown,
                    statement_count: 0,
                    reason: format!("{} does not use the SQL query classifier", spec.label),
                };
            };
            classify_sql(sql, input)
        }
    }
}

fn classify_sql(sql: &SqlSyntaxSpec, input: &str) -> Classification {
    let dialect = dialect_for_kind(sql.parser_dialect);
    let check_into_outfile = blocks_into_outfile(sql);

    let statements = match Parser::parse_sql(dialect.as_ref(), input) {
        Ok(stmts) => stmts,
        Err(err) => {
            if check_into_outfile && contains_into_outfile(input, sql.supports_hash_comments) {
                return Classification {
                    kind: StatementKind::Write,
                    statement_count: 1,
                    reason: "`INTO OUTFILE` writes to local filesystem".into(),
                };
            }
            if sql.parser_dialect == SqlParserDialectKind::DuckDb
                && let Some(classification) =
                    classify_duckdb_summarize(dialect.as_ref(), sql, input)
            {
                return classification;
            }
            if sql.parser_dialect == SqlParserDialectKind::Generic
                && let Some(classification) =
                    classify_explain_plan_for(dialect.as_ref(), sql, input, check_into_outfile)
            {
                return classification;
            }
            if sql.parser_dialect == SqlParserDialectKind::Snowflake
                && let Some(classification) =
                    classify_snowflake_explain_using(dialect.as_ref(), sql, input)
            {
                return classification;
            }
            return Classification {
                kind: StatementKind::Unknown,
                statement_count: 0,
                reason: format!("SQL parse error: {err}"),
            };
        }
    };

    if statements.is_empty() {
        return Classification {
            kind: StatementKind::Unknown,
            statement_count: 0,
            reason: "empty SQL input".to_string(),
        };
    }

    let mut visitor = AstClassifierVisitor::new(sql);
    let _ = statements.visit(&mut visitor);

    if check_into_outfile && contains_into_outfile(input, sql.supports_hash_comments) {
        visitor.promote(
            StatementKind::Write,
            "`INTO OUTFILE` writes to local filesystem",
        );
    }

    Classification {
        kind: visitor.kind,
        statement_count: statements.len(),
        reason: visitor.reason,
    }
}

/// DuckDB `SUMMARIZE <table>` (or `SUMMARIZE <schema.table>`) is read-only introspection.
/// Validates the target by parsing `SELECT * FROM <target>` with `DuckDbDialect`.
fn classify_duckdb_summarize(
    dialect: &dyn Dialect,
    sql: &SqlSyntaxSpec,
    input: &str,
) -> Option<Classification> {
    let trimmed = input.trim().trim_end_matches(';').trim();
    let mut parts = trimmed.splitn(2, char::is_whitespace);
    let kw = parts.next()?;
    if !kw.eq_ignore_ascii_case("SUMMARIZE") {
        return None;
    }
    let target = parts.next()?.trim();
    if target.is_empty() {
        return None;
    }
    let probe = format!("SELECT * FROM {target}");
    let stmts = Parser::parse_sql(dialect, &probe).ok()?;
    if stmts.len() != 1 {
        return None;
    }
    let mut visitor = AstClassifierVisitor::new(sql);
    let _ = stmts.visit(&mut visitor);
    if visitor.kind.is_read_only() {
        Some(Classification {
            kind: StatementKind::Read,
            statement_count: 1,
            reason: "read-only DuckDB SUMMARIZE inspection".into(),
        })
    } else {
        Some(Classification {
            kind: visitor.kind,
            statement_count: 1,
            reason: visitor.reason,
        })
    }
}

/// Apache Calcite / Druid / Pinot `EXPLAIN PLAN FOR <stmt>` is not natively parsed by `sqlparser`
/// 0.64. Strip the leading unquoted `EXPLAIN PLAN FOR` keywords and classify the target statement(s).
fn classify_explain_plan_for(
    dialect: &dyn Dialect,
    sql: &SqlSyntaxSpec,
    input: &str,
    check_into_outfile: bool,
) -> Option<Classification> {
    classify_prefixed_explain(
        dialect,
        sql,
        input,
        check_into_outfile,
        "read-only EXPLAIN PLAN FOR query",
        |is_unquoted_kw| {
            is_unquoted_kw(0, "EXPLAIN")
                && is_unquoted_kw(1, "PLAN")
                && is_unquoted_kw(2, "FOR")
        },
    )
}

/// Snowflake `EXPLAIN USING { TABULAR | JSON | TEXT } <stmt>` is not natively parsed by
/// `sqlparser` 0.64. Strip the leading unquoted `EXPLAIN USING <fmt>` keywords and classify the
/// underlying statement conservatively.
fn classify_snowflake_explain_using(
    dialect: &dyn Dialect,
    sql: &SqlSyntaxSpec,
    input: &str,
) -> Option<Classification> {
    classify_prefixed_explain(
        dialect,
        sql,
        input,
        false,
        "read-only Snowflake EXPLAIN USING query",
        |is_unquoted_kw| {
            is_unquoted_kw(0, "EXPLAIN")
                && is_unquoted_kw(1, "USING")
                && (is_unquoted_kw(2, "TABULAR")
                    || is_unquoted_kw(2, "JSON")
                    || is_unquoted_kw(2, "TEXT"))
        },
    )
}

/// Shared helper for dialect-specific 3-keyword `EXPLAIN ...` prefixes not parsed by `sqlparser`.
fn classify_prefixed_explain(
    dialect: &dyn Dialect,
    sql: &SqlSyntaxSpec,
    input: &str,
    check_into_outfile: bool,
    read_reason: &'static str,
    matches_prefix: impl FnOnce(&dyn Fn(usize, &str) -> bool) -> bool,
) -> Option<Classification> {
    let tokens = Tokenizer::new(dialect, input)
        .tokenize_with_location()
        .ok()?;
    let mut non_ws_indices = tokens
        .iter()
        .enumerate()
        .filter(|(_, t)| !matches!(t.token, Token::Whitespace(_)))
        .map(|(idx, _)| idx);

    let prefix_indices = [
        non_ws_indices.next()?,
        non_ws_indices.next()?,
        non_ws_indices.next()?,
    ];
    let is_unquoted_kw = |pos: usize, expected: &str| -> bool {
        matches!(
            &tokens[prefix_indices[pos]].token,
            Token::Word(w) if w.quote_style.is_none() && w.value.eq_ignore_ascii_case(expected)
        )
    };
    if !matches_prefix(&is_unquoted_kw) {
        return None;
    }

    let rest_tokens = tokens[prefix_indices[2] + 1..].to_vec();
    let stmts = Parser::new(dialect)
        .with_tokens_with_locations(rest_tokens)
        .parse_statements()
        .ok()?;
    if stmts.is_empty()
        || stmts
            .iter()
            .any(|s| matches!(s, Statement::Explain { .. } | Statement::ExplainTable { .. }))
    {
        return None;
    }

    let mut visitor = AstClassifierVisitor::new(sql);
    let _ = stmts.visit(&mut visitor);
    if check_into_outfile && contains_into_outfile(input, sql.supports_hash_comments) {
        visitor.promote(
            StatementKind::Write,
            "`INTO OUTFILE` writes to local filesystem",
        );
    }
    if stmts.len() != 1 && visitor.kind.is_read_only() {
        return None;
    }

    Some(Classification {
        kind: visitor.kind,
        statement_count: stmts.len(),
        reason: if visitor.kind.is_read_only() {
            read_reason.into()
        } else {
            visitor.reason
        },
    })
}

fn blocks_into_outfile(sql: &SqlSyntaxSpec) -> bool {
    sql.parser_dialect == SqlParserDialectKind::ClickHouse
        || sql
            .extra_dangerous_functions
            .iter()
            .any(|f| f.eq_ignore_ascii_case("outfile"))
}

/// Detects `INTO OUTFILE` outside SQL string literals and comments.
fn contains_into_outfile(input: &str, hash_comments: bool) -> bool {
    let mut tokens: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\'' | '"' | '`' => {
                if !cur.is_empty() {
                    tokens.push(std::mem::take(&mut cur));
                }
                while let Some(c) = chars.next() {
                    if c == '\\' && ch != '`' {
                        let _ = chars.next();
                    } else if c == ch {
                        if chars.peek() == Some(&ch) {
                            let _ = chars.next();
                        } else {
                            break;
                        }
                    }
                }
            }
            '-' if chars.peek() == Some(&'-') => {
                if !cur.is_empty() {
                    tokens.push(std::mem::take(&mut cur));
                }
                for c in chars.by_ref() {
                    if c == '\n' {
                        break;
                    }
                }
            }
            '#' if hash_comments => {
                if !cur.is_empty() {
                    tokens.push(std::mem::take(&mut cur));
                }
                for c in chars.by_ref() {
                    if c == '\n' {
                        break;
                    }
                }
            }
            '/' if chars.peek() == Some(&'*') => {
                if !cur.is_empty() {
                    tokens.push(std::mem::take(&mut cur));
                }
                let _ = chars.next();
                while let Some(c) = chars.next() {
                    if c == '*' && chars.peek() == Some(&'/') {
                        let _ = chars.next();
                        break;
                    }
                }
            }
            c if c.is_ascii_alphanumeric() || c == '_' => cur.push(c.to_ascii_lowercase()),
            _ => {
                if !cur.is_empty() {
                    tokens.push(std::mem::take(&mut cur));
                }
            }
        }
    }
    if !cur.is_empty() {
        tokens.push(cur);
    }
    tokens
        .windows(2)
        .any(|w| w[0] == "into" && w[1] == "outfile")
}

fn dialect_for_kind(kind: SqlParserDialectKind) -> Box<dyn Dialect> {
    match kind {
        SqlParserDialectKind::Postgres => Box::new(PostgreSqlDialect {}),
        SqlParserDialectKind::Redshift => Box::new(RedshiftSqlDialect {}),
        SqlParserDialectKind::MySql => Box::new(MySqlDialect {}),
        SqlParserDialectKind::Sqlite => Box::new(SQLiteDialect {}),
        SqlParserDialectKind::MsSql => Box::new(MsSqlDialect {}),
        SqlParserDialectKind::ClickHouse => Box::new(ClickHouseDialect {}),
        SqlParserDialectKind::DuckDb => Box::new(DuckDbDialect {}),
        SqlParserDialectKind::Trino | SqlParserDialectKind::Generic => Box::new(GenericDialect {}),
        SqlParserDialectKind::Snowflake => Box::new(SnowflakeDialect {}),
        SqlParserDialectKind::BigQuery => Box::new(BigQueryDialect {}),
        SqlParserDialectKind::Databricks => Box::new(DatabricksDialect {}),
    }
}

struct AstClassifierVisitor<'a> {
    sql: &'a SqlSyntaxSpec,
    kind: StatementKind,
    reason: String,
}

impl<'a> AstClassifierVisitor<'a> {
    fn new(sql: &'a SqlSyntaxSpec) -> Self {
        Self {
            sql,
            kind: StatementKind::Read,
            reason: "read-only SQL query".to_string(),
        }
    }

    fn check_function(&mut self, name: &ObjectName) {
        if self.sql.parser_dialect == SqlParserDialectKind::Trino && is_trino_system_query(name) {
            self.promote(
                StatementKind::Write,
                "Trino `system.query` passthrough table function may mutate data",
            );
            return;
        }
        let Some(last) = name.0.last().and_then(|part| part.as_ident()) else {
            return;
        };
        let lowered = last.value.to_ascii_lowercase();
        if let Some(kind) = function_effect(self.sql, &lowered) {
            self.promote(
                kind,
                format!("function `{lowered}` has side effects or mutates session state"),
            );
        }
    }

    fn promote(&mut self, candidate: StatementKind, reason: impl Into<String>) {
        if candidate.rank() > self.kind.rank() {
            self.kind = candidate;
            self.reason = reason.into();
        }
    }
}

impl Visitor for AstClassifierVisitor<'_> {
    type Break = ();

    fn pre_visit_select(&mut self, select: &Select) -> ControlFlow<Self::Break> {
        if select.into.is_some() {
            self.promote(
                StatementKind::Write,
                "SELECT ... INTO creates/writes a table",
            );
        }
        ControlFlow::Continue(())
    }

    fn pre_visit_expr(&mut self, expr: &Expr) -> ControlFlow<Self::Break> {
        if let Expr::Function(func) = expr {
            self.check_function(&func.name);
        }
        ControlFlow::Continue(())
    }

    fn pre_visit_table_factor(&mut self, table_factor: &TableFactor) -> ControlFlow<Self::Break> {
        match table_factor {
            TableFactor::Table {
                name,
                args: Some(_),
                ..
            }
            | TableFactor::Function { name, .. } => self.check_function(name),
            _ => {}
        }
        ControlFlow::Continue(())
    }

    fn pre_visit_statement(&mut self, statement: &Statement) -> ControlFlow<Self::Break> {
        if matches!(
            self.sql.parser_dialect,
            SqlParserDialectKind::Postgres | SqlParserDialectKind::Redshift
        ) && let Statement::Set(set) = statement
            && is_transaction_scoped_set(set)
        {
            self.promote(StatementKind::Write, "transaction-scoped SET");
            return ControlFlow::Continue(());
        }
        let (kind, reason) = classify_single_statement(statement);
        self.promote(kind, reason);
        ControlFlow::Continue(())
    }
}

/// Postgres `SET LOCAL ...` and `SET TRANSACTION ...` only last until the transaction ends.
fn is_transaction_scoped_set(set: &Set) -> bool {
    match set {
        Set::SingleAssignment { scope, .. } => matches!(scope, Some(ContextModifier::Local)),
        Set::SetRole {
            context_modifier, ..
        } => matches!(context_modifier, Some(ContextModifier::Local)),
        Set::SetTimeZone { local, .. } => *local,
        Set::SetTransaction { session, .. } => !*session,
        _ => false,
    }
}

/// Side-effect classification for known dangerous functions; entries ending in `*` are prefixes.
fn function_effect(sql: &SqlSyntaxSpec, name: &str) -> Option<StatementKind> {
    const PG_WRITE: &[&str] = &[
        "pg_terminate_backend",
        "pg_cancel_backend",
        "pg_reload_conf",
        "pg_rotate_logfile",
        "pg_switch_wal",
        "pg_create_restore_point",
        "pg_promote",
        "pg_notify",
        "nextval",
        "setval",
        "dblink*",
        "lo_*",
        "pg_file_*",
        "pg_logical_emit_message",
        "pg_replication_*",
        "pg_drop_replication_slot",
        "pg_create_*_replication_slot",
        "pg_stat_reset*",
        "pg_stat_statements_reset",
        "pg_wal_replay_pause",
        "pg_wal_replay_resume",
        "pg_backup_start",
        "pg_backup_stop",
        "pg_start_backup",
        "pg_stop_backup",
        "pg_log_backend_memory_contexts",
        // These run their SQL text argument, which the classifier cannot see.
        "query_to_xml*",
        "cursor_to_xml*",
    ];
    const PG_SESSION: &[&str] = &["set_config", "pg_advisory_*", "pg_try_advisory_*"];
    const MYSQL_WRITE: &[&str] = &["load_file"];
    const MYSQL_SESSION: &[&str] = &["get_lock", "release_lock", "release_all_locks"];
    const SQLITE_WRITE: &[&str] = &["load_extension", "writefile"];
    const DUCKDB_WRITE: &[&str] = &[
        "copy*",
        "write_*",
        "postgres_execute",
        "sqlite_execute",
        "mysql_execute",
        "http_*",
    ];
    const CLICKHOUSE_WRITE: &[&str] = &[
        "url",
        "remote",
        "remotesecure",
        "jdbc",
        "odbc",
        "s3",
        "s3cluster",
        "hdfs",
        "file",
        "mysql",
        "postgresql",
        "mongodb",
        "redis",
        "executable",
        "executablepool",
    ];
    const MSSQL_WRITE: &[&str] = &[
        "openrowset",
        "opendatasource",
        "openquery",
        "xp_*",
        "sp_oacreate",
        "sp_oamethod",
    ];

    const REDSHIFT_EXTRA_WRITE: &[&str] = &["unload", "copy"];
    const TRINO_WRITE: &[&str] = &[
        "kill_query",
        "flush_metadata_cache",
        "register_table",
        "unregister_table",
        "drop_extended_stats",
        "unload",
    ];
    const SNOWFLAKE_WRITE: &[&str] = &[
        "system$*",
        "call",
        "copy",
        "put",
        "get",
        "remove",
        "create_task",
        "execute",
    ];
    const BIGQUERY_WRITE: &[&str] = &[
        "external_query",
        "export",
        "load",
        "execute",
        "call",
        "assert",
    ];
    const DATABRICKS_WRITE: &[&str] = &[
        "copy",
        "optimize",
        "vacuum",
        "restore",
        "fsck",
        "call",
        "execute",
    ];

    let (write, extra_write, session): (&[&str], &[&str], &[&str]) = match sql.parser_dialect {
        SqlParserDialectKind::Postgres => (PG_WRITE, &[], PG_SESSION),
        SqlParserDialectKind::Redshift => (PG_WRITE, REDSHIFT_EXTRA_WRITE, PG_SESSION),
        SqlParserDialectKind::MySql => (MYSQL_WRITE, &[], MYSQL_SESSION),
        SqlParserDialectKind::Sqlite => (SQLITE_WRITE, &[], &[]),
        SqlParserDialectKind::DuckDb => (DUCKDB_WRITE, &[], &[]),
        SqlParserDialectKind::ClickHouse => (CLICKHOUSE_WRITE, &[], &[]),
        SqlParserDialectKind::MsSql => (MSSQL_WRITE, &[], &[]),
        SqlParserDialectKind::Trino => (TRINO_WRITE, &[], &[]),
        SqlParserDialectKind::Snowflake => (SNOWFLAKE_WRITE, &[], &[]),
        SqlParserDialectKind::BigQuery => (BIGQUERY_WRITE, &[], &[]),
        SqlParserDialectKind::Databricks => (DATABRICKS_WRITE, &[], &[]),
        SqlParserDialectKind::Generic => (&[], &[], &[]),
    };
    if session.iter().any(|p| pattern_matches(p, name)) {
        Some(StatementKind::SessionSwitch)
    } else if write.iter().any(|p| pattern_matches(p, name))
        || extra_write.iter().any(|p| pattern_matches(p, name))
        || sql
            .extra_dangerous_functions
            .iter()
            .any(|p| pattern_matches(p, name))
    {
        Some(StatementKind::Write)
    } else {
        None
    }
}

fn is_trino_system_query(name: &ObjectName) -> bool {
    let mut parts = name.0.iter().rev();
    let Some(last) = parts.next().and_then(|p| p.as_ident()) else {
        return false;
    };
    let Some(prev) = parts.next().and_then(|p| p.as_ident()) else {
        return false;
    };
    last.value.eq_ignore_ascii_case("query") && prev.value.eq_ignore_ascii_case("system")
}

/// Matches `name` (case-insensitively) against an exact entry, or a glob where `*` matches any run of characters.
fn pattern_matches(pattern: &str, name: &str) -> bool {
    match pattern.split_once('*') {
        None => pattern.eq_ignore_ascii_case(name),
        Some((prefix, rest)) => {
            let Some(head) = name.get(..prefix.len()) else {
                return false;
            };
            if !head.eq_ignore_ascii_case(prefix) {
                return false;
            }
            if rest.is_empty() {
                return true;
            }
            let tail = &name[prefix.len()..];
            // Only one wildcard form with a suffix exists (`pg_create_*_replication_slot`).
            tail.len()
                .checked_sub(rest.len())
                .and_then(|start| tail.get(start..))
                .is_some_and(|suffix| suffix.eq_ignore_ascii_case(rest))
        }
    }
}

fn is_readonly_pragma_name(name: &sqlparser::ast::ObjectName) -> bool {
    let Some(last) = name.0.last().and_then(|part| part.as_ident()) else {
        return false;
    };
    matches!(
        last.value.to_ascii_lowercase().as_str(),
        "table_info"
            | "table_xinfo"
            | "index_list"
            | "index_info"
            | "index_xinfo"
            | "foreign_key_list"
            | "database_list"
            | "collation_list"
            | "compile_options"
            | "function_list"
            | "module_list"
            | "pragma_list"
    )
}

fn classify_single_statement(statement: &Statement) -> (StatementKind, &'static str) {
    match statement {
        // Queries and metadata inspection (nested CTEs/subqueries/Select.into are checked by Visitor).
        Statement::Query(_) => (StatementKind::Read, "read-only query"),
        Statement::ExplainTable { .. } => (StatementKind::Read, "read-only table description"),
        Statement::Explain { .. } => (StatementKind::Read, "read-only explain plan"),
        Statement::ShowFunctions { .. }
        | Statement::ShowVariable { .. }
        | Statement::ShowStatus { .. }
        | Statement::ShowVariables { .. }
        | Statement::ShowCreate { .. }
        | Statement::ShowColumns { .. }
        | Statement::ShowCatalogs { .. }
        | Statement::ShowDatabases { .. }
        | Statement::ShowProcessList { .. }
        | Statement::ShowSchemas { .. }
        | Statement::ShowCharset(_)
        | Statement::ShowObjects(_)
        | Statement::ShowTables { .. }
        | Statement::ShowViews { .. }
        | Statement::ShowCollation { .. } => (StatementKind::Read, "read-only SHOW inspection"),

        // SQLite PRAGMA: allow strictly read-only introspection pragmas without `=`.
        Statement::Pragma { name, is_eq, .. } => {
            if *is_eq {
                (
                    StatementKind::SessionSwitch,
                    "PRAGMA assignment mutates session/database state",
                )
            } else if is_readonly_pragma_name(name) {
                (StatementKind::Read, "read-only PRAGMA introspection")
            } else {
                (StatementKind::Unknown, "unclassified PRAGMA statement")
            }
        }

        // Session-switching / connection-state mutating statements.
        Statement::Use(_) => (
            StatementKind::SessionSwitch,
            "USE switches database/session context",
        ),
        Statement::Set(_) => (StatementKind::SessionSwitch, "SET mutates session state"),
        Statement::Reset(_) => (StatementKind::SessionSwitch, "RESET mutates session state"),
        Statement::AlterSession { .. } => (
            StatementKind::SessionSwitch,
            "ALTER SESSION mutates session state",
        ),
        Statement::Discard { .. } => (
            StatementKind::SessionSwitch,
            "DISCARD mutates session state",
        ),
        Statement::AttachDatabase { .. } | Statement::AttachDuckDBDatabase { .. } => (
            StatementKind::SessionSwitch,
            "ATTACH DATABASE modifies connection catalogs",
        ),
        Statement::DetachDuckDBDatabase { .. } => (
            StatementKind::SessionSwitch,
            "DETACH DATABASE modifies connection catalogs",
        ),
        Statement::LISTEN { .. } | Statement::UNLISTEN { .. } => (
            StatementKind::SessionSwitch,
            "LISTEN/UNLISTEN mutates session state",
        ),
        Statement::Declare { .. }
        | Statement::Open(_)
        | Statement::Close { .. }
        | Statement::Fetch { .. }
        | Statement::Prepare { .. }
        | Statement::Deallocate { .. } => (
            StatementKind::SessionSwitch,
            "cursor/prepared statement mutates session state",
        ),

        // Data modification statements (DML) and transaction control.
        Statement::Insert(_) => (StatementKind::Write, "INSERT mutates table rows"),
        Statement::Update(_) => (StatementKind::Write, "UPDATE mutates table rows"),
        Statement::Delete(_) => (StatementKind::Write, "DELETE mutates table rows"),
        Statement::Merge(_) => (StatementKind::Write, "MERGE mutates table rows"),
        Statement::Copy { .. } | Statement::CopyIntoSnowflake { .. } => (
            StatementKind::Write,
            "COPY reads/writes bulk table or file data",
        ),
        Statement::LoadData { .. } | Statement::Directory { .. } => (
            StatementKind::Write,
            "LOAD DATA writes table/directory data",
        ),
        Statement::Unload { .. }
        | Statement::ExportData(_)
        | Statement::Put { .. }
        | Statement::Remove(_) => (StatementKind::Write, "data export/staging statement"),
        Statement::Call(_) | Statement::Execute { .. } => (
            StatementKind::Write,
            "procedure/statement execution may mutate data",
        ),
        Statement::NOTIFY { .. } => (
            StatementKind::Write,
            "NOTIFY emits side-effect notification",
        ),
        Statement::StartTransaction { .. }
        | Statement::Commit { .. }
        | Statement::Rollback { .. }
        | Statement::Savepoint { .. }
        | Statement::ReleaseSavepoint { .. } => (
            StatementKind::Write,
            "explicit transaction control statement",
        ),

        // Schema, privilege, maintenance, and extension definitions (DDL/DCL).
        Statement::Truncate(_) => (
            StatementKind::Ddl,
            "TRUNCATE deletes all rows and resets storage",
        ),
        Statement::CreateTable(_)
        | Statement::CreateView(_)
        | Statement::CreateVirtualTable { .. }
        | Statement::CreateIndex(_)
        | Statement::CreateRole(_)
        | Statement::CreateSecret { .. }
        | Statement::CreateServer(_)
        | Statement::CreateForeignTable(_)
        | Statement::CreateForeignDataWrapper(_)
        | Statement::CreateUserMapping(_)
        | Statement::CreatePolicy(_)
        | Statement::CreateRule(_)
        | Statement::CreateConnector(_)
        | Statement::CreateOperator(_)
        | Statement::CreateOperatorFamily(_)
        | Statement::CreateOperatorClass(_)
        | Statement::CreateTextSearch(_)
        | Statement::CreateAggregate(_)
        | Statement::CreateSchema { .. }
        | Statement::CreateDatabase { .. }
        | Statement::CreateFunction(_)
        | Statement::CreateTrigger(_)
        | Statement::CreateProcedure { .. }
        | Statement::CreateMacro { .. }
        | Statement::CreateStage { .. }
        | Statement::CreateFileFormat { .. }
        | Statement::CreateWarehouse(_)
        | Statement::CreateExtension(_)
        | Statement::CreateCollation(_)
        | Statement::CreateSequence { .. }
        | Statement::CreateDomain(_)
        | Statement::CreateType { .. }
        | Statement::CreateUser(_) => (StatementKind::Ddl, "CREATE DDL statement"),
        Statement::AlterTable(_)
        | Statement::AlterSchema(_)
        | Statement::AlterIndex { .. }
        | Statement::AlterView(_)
        | Statement::AlterFunction(_)
        | Statement::AlterType(_)
        | Statement::AlterCollation(_)
        | Statement::AlterOperator(_)
        | Statement::AlterOperatorFamily(_)
        | Statement::AlterOperatorClass(_)
        | Statement::AlterTextSearch(_)
        | Statement::AlterRole { .. }
        | Statement::AlterPolicy(_)
        | Statement::AlterTrigger(_)
        | Statement::AlterConnector { .. }
        | Statement::AlterDefaultPrivileges(_)
        | Statement::AlterUser(_) => (StatementKind::Ddl, "ALTER DDL statement"),
        Statement::Drop { .. }
        | Statement::DropFunction(_)
        | Statement::DropDomain(_)
        | Statement::DropProcedure { .. }
        | Statement::DropSecret { .. }
        | Statement::DropPolicy(_)
        | Statement::DropRule(_)
        | Statement::DropConnector { .. }
        | Statement::DropExtension(_)
        | Statement::DropOperator(_)
        | Statement::DropOperatorFamily(_)
        | Statement::DropOperatorClass(_)
        | Statement::DropTrigger(_) => (StatementKind::Ddl, "DROP DDL statement"),
        Statement::RenameTable(_)
        | Statement::Comment { .. }
        | Statement::RefreshMaterializedView(_) => {
            (StatementKind::Ddl, "schema metadata DDL statement")
        }
        Statement::Grant(_)
        | Statement::GrantRole(_)
        | Statement::Deny(_)
        | Statement::Revoke(_)
        | Statement::RevokeRole(_) => (StatementKind::Ddl, "privilege/role DCL statement"),
        Statement::Analyze(_)
        | Statement::Vacuum(_)
        | Statement::OptimizeTable { .. }
        | Statement::Msck(_)
        | Statement::Install { .. }
        | Statement::Load { .. } => (
            StatementKind::Ddl,
            "storage/extension maintenance statement",
        ),

        // Procedural, locking, administrative, and dialect-specific statements treated conservatively.
        Statement::Case(_)
        | Statement::If(_)
        | Statement::While(_)
        | Statement::Raise(_)
        | Statement::RaisError { .. }
        | Statement::Throw(_)
        | Statement::Print(_)
        | Statement::WaitFor(_)
        | Statement::Return(_)
        | Statement::Assert { .. }
        | Statement::Flush { .. }
        | Statement::Kill { .. }
        | Statement::Lock(_)
        | Statement::LockTables { .. }
        | Statement::UnlockTables
        | Statement::Cache { .. }
        | Statement::UNCache { .. }
        | Statement::List(_) => (
            StatementKind::Unknown,
            "unclassified procedural or administrative statement",
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine_spec::{ClassifierKind, SqlParserDialectKind};

    #[test]
    fn extra_dangerous_functions_on_spec_promote_select_to_write() {
        let mut spec = *EngineKind::Postgres.spec();
        let mut sql = spec.sql.expect("Postgres has SqlSyntaxSpec");
        sql.extra_dangerous_functions = &["custom_side_effect_fn"];
        spec.sql = Some(sql);
        assert_eq!(
            classify_with_spec(&spec, "SELECT custom_side_effect_fn(1)").kind,
            StatementKind::Write
        );
        assert_eq!(
            classify_with_spec(&spec, "SELECT CUSTOM_SIDE_EFFECT_FN(1)").kind,
            StatementKind::Write
        );
    }

    #[test]
    fn extra_dangerous_functions_case_insensitive_and_generic_dialect() {
        let mut spec = *EngineKind::Postgres.spec();
        let mut sql = spec.sql.expect("Postgres has SqlSyntaxSpec");
        sql.parser_dialect = SqlParserDialectKind::Generic;
        sql.extra_dangerous_functions = &["MixedCase_Danger_Fn", "custom_prefix_*"];
        spec.sql = Some(sql);
        assert_eq!(
            classify_with_spec(&spec, "SELECT mixedcase_danger_fn(1)").kind,
            StatementKind::Write
        );
        assert_eq!(
            classify_with_spec(&spec, "SELECT custom_prefix_exec('x')").kind,
            StatementKind::Write
        );
        assert_eq!(
            classify_with_spec(&spec, "SELECT 1").kind,
            StatementKind::Read
        );
    }

    #[test]
    fn all_sql_engines_classify_basic_select_as_read() {
        for &engine in EngineKind::ALL {
            if engine.spec().classifier == ClassifierKind::Sql {
                assert_eq!(
                    QueryClassifier::classify(engine, "SELECT 1").kind,
                    StatementKind::Read,
                    "engine={engine:?}"
                );
            }
        }
    }

    #[test]
    fn invalid_non_sql_inputs_classify_as_unknown() {
        assert_eq!(
            QueryClassifier::classify(EngineKind::MongoDb, "not a valid mongo call").kind,
            StatementKind::Unknown
        );
        assert_eq!(
            QueryClassifier::classify(EngineKind::Redis, "UNKNOWNCMD foo").kind,
            StatementKind::Unknown
        );
    }

    #[test]
    fn explain_analyze_and_union_cte_smuggling_are_caught() {
        let explain_paren = QueryClassifier::classify(
            EngineKind::Postgres,
            "EXPLAIN (ANALYZE TRUE) UPDATE users SET role = 'admin';",
        );
        assert_eq!(explain_paren.kind, StatementKind::Write);

        let explain_analyze_select =
            QueryClassifier::classify(EngineKind::Postgres, "EXPLAIN ANALYZE SELECT * FROM users;");
        assert_eq!(explain_analyze_select.kind, StatementKind::Read);

        let union_cte = QueryClassifier::classify(
            EngineKind::Postgres,
            "SELECT 1 UNION ALL (WITH d AS (DELETE FROM users RETURNING 1) SELECT * FROM d);",
        );
        assert_eq!(union_cte.kind, StatementKind::Write);

        let exists_cte = QueryClassifier::classify(
            EngineKind::Postgres,
            "SELECT 1 WHERE EXISTS (WITH d AS (DELETE FROM users RETURNING 1) SELECT * FROM d);",
        );
        assert_eq!(exists_cte.kind, StatementKind::Write);
    }

    #[test]
    fn sqlite_pragma_distinguishes_introspection_from_mutation() {
        assert_eq!(
            QueryClassifier::classify(EngineKind::Sqlite, "PRAGMA table_info('users');").kind,
            StatementKind::Read
        );
        assert_eq!(
            QueryClassifier::classify(EngineKind::Sqlite, "PRAGMA query_only = 0;").kind,
            StatementKind::SessionSwitch
        );
        // Bare identifier pragma values fail sqlparser parsing and fall back to Unknown (non-Read).
        assert_eq!(
            QueryClassifier::classify(EngineKind::Sqlite, "PRAGMA query_only = OFF;").kind,
            StatementKind::Unknown
        );
        assert_eq!(
            QueryClassifier::classify(EngineKind::Sqlite, "ATTACH DATABASE 'evil.db' AS evil;")
                .kind,
            StatementKind::SessionSwitch
        );
    }

    #[test]
    fn postgres_copy_and_reset_classify_conservatively() {
        assert_eq!(
            QueryClassifier::classify(EngineKind::Postgres, "COPY users TO '/tmp/leak.csv';").kind,
            StatementKind::Write
        );
        assert_eq!(
            QueryClassifier::classify(EngineKind::Postgres, "RESET ALL;").kind,
            StatementKind::SessionSwitch
        );
        assert_eq!(
            QueryClassifier::classify(
                EngineKind::Postgres,
                "MERGE INTO target t USING src s ON t.id = s.id WHEN MATCHED THEN UPDATE SET v = s.v;"
            )
            .kind,
            StatementKind::Write
        );
        assert_eq!(
            QueryClassifier::classify(EngineKind::Postgres, "CREATE TABLE t (id INT);").kind,
            StatementKind::Ddl
        );
        assert_eq!(
            QueryClassifier::classify(EngineKind::Postgres, "ALTER TABLE t ADD COLUMN x INT;").kind,
            StatementKind::Ddl
        );
    }

    #[test]
    fn wave1_classifiers_allow_reads_and_block_dangerous_analytics_constructs() {
        // Redshift: SELECT/WITH/EXPLAIN/SHOW allowed; UNLOAD, COPY, PG_TERMINATE_BACKEND,
        // PG_CANCEL_BACKEND, SET_CONFIG, and inherited PG dangerous functions rejected.
        for read_sql in [
            "SELECT 1",
            "WITH c AS (SELECT id FROM sales) SELECT * FROM c LIMIT 10",
            "SELECT \"id\" FROM \"public\".\"sales\" WHERE \"name\" ILIKE '%abc%' LIMIT 10",
            "EXPLAIN SELECT * FROM sales",
            "SHOW TABLES",
        ] {
            assert_eq!(
                QueryClassifier::classify(EngineKind::Redshift, read_sql).kind,
                StatementKind::Read,
                "Redshift read should be allowed: {read_sql}"
            );
        }
        for dangerous_sql in [
            "UNLOAD ('select 1') TO 's3://b/k'",
            "UNLOAD ('select 1') TO 's3://b/k' IAM_ROLE 'arn:aws:iam::123:role/r'",
            "COPY t FROM 's3://b'",
            "SELECT pg_terminate_backend(1)",
            "SELECT /*c*/ PG_TERMINATE_BACKEND(1)",
            "SELECT pg_cancel_backend(1)",
            "SELECT set_config('search_path', 'evil', false)",
            "SELECT unload('x')",
            "SELECT copy('x')",
            "SELECT dblink_exec('host=x', 'DELETE FROM users')",
        ] {
            let res = QueryClassifier::classify(EngineKind::Redshift, dangerous_sql);
            assert!(
                !res.is_read_only(),
                "Redshift dangerous construct must NOT classify as Read: {dangerous_sql} => {res:?}"
            );
        }
        assert_eq!(
            QueryClassifier::classify(EngineKind::Redshift, "COPY t FROM 's3://b'").kind,
            StatementKind::Write
        );
        assert_eq!(
            QueryClassifier::classify(EngineKind::Redshift, "SELECT pg_terminate_backend(1)").kind,
            StatementKind::Write
        );
        assert_eq!(
            QueryClassifier::classify(
                EngineKind::Redshift,
                "SELECT /*c*/ PG_TERMINATE_BACKEND(1)"
            )
            .kind,
            StatementKind::Write
        );
        assert_eq!(
            QueryClassifier::classify(EngineKind::Redshift, "SELECT pg_cancel_backend(1)").kind,
            StatementKind::Write
        );
        assert_eq!(
            QueryClassifier::classify(
                EngineKind::Redshift,
                "SELECT set_config('search_path', 'evil', false)"
            )
            .kind,
            StatementKind::SessionSwitch
        );

        // Doris & StarRocks: SELECT/SHOW/DESCRIBE allowed; s3/hdfs/broker_load/export/outfile rejected.
        for engine in [EngineKind::Doris, EngineKind::StarRocks] {
            for read_sql in [
                "SELECT 1",
                "SELECT * FROM `my_table` LIMIT 10",
                "SHOW DATABASES",
                "SHOW TABLES",
                "SHOW CREATE TABLE `my_table`",
                "DESCRIBE `my_table`",
                "SELECT * FROM information_schema.partitions WHERE table_name = 'my_table' LIMIT 50",
                "SELECT 'into outfile'",
                "SELECT 1 # INTO OUTFILE '/tmp/x'",
            ] {
                assert_eq!(
                    QueryClassifier::classify(engine, read_sql).kind,
                    StatementKind::Read,
                    "{engine:?} read should be allowed: {read_sql}"
                );
            }
            for dangerous_sql in [
                "SELECT * FROM s3('s3://bucket/file')",
                "SELECT * FROM s3('uri' = 's3://bucket/file')",
                "SELECT * FROM (SELECT * FROM s3('s3://b/k')) t",
                "WITH x AS (SELECT * FROM hdfs('hdfs://nn/p')) SELECT * FROM x",
                "SELECT * FROM hdfs('hdfs://nn/path')",
                "SELECT broker_load('job')",
                "EXPORT TABLE db.tbl TO 's3://b/k'",
                "SELECT 1 INTO OUTFILE '/tmp/x'",
                "SELECT 1 INTO /*c*/ OUTFILE '/tmp/x'",
                "SELECT `a\\` INTO OUTFILE '/tmp/x'",
                "SELECT * FROM t INTO OUTFILE '/tmp/x'",
                "SELECT LOAD_FILE('/etc/passwd')",
                "SELECT GET_LOCK('a', 10)",
                "SELECT * FROM local('file_path' = '/etc/passwd')",
                "SELECT * FROM local('/etc/passwd')",
                "SELECT * FROM files('path' = 's3://b/k')",
                "SELECT * FROM files('s3://b/k')",
                "SELECT * FROM file('/etc/passwd')",
                "SELECT file('/etc/passwd')",
            ] {
                let res = QueryClassifier::classify(engine, dangerous_sql);
                assert!(
                    !res.is_read_only(),
                    "{engine:?} dangerous construct must NOT classify as Read: {dangerous_sql} => {res:?}"
                );
            }
            assert_eq!(
                QueryClassifier::classify(engine, "SELECT * FROM local('/etc/passwd')").kind,
                StatementKind::Write
            );
            assert_eq!(
                QueryClassifier::classify(engine, "SELECT * FROM files('s3://b/k')").kind,
                StatementKind::Write
            );
            assert_eq!(
                QueryClassifier::classify(engine, "SELECT * FROM file('/etc/passwd')").kind,
                StatementKind::Write
            );
            assert_eq!(
                QueryClassifier::classify(engine, "SELECT * FROM s3('s3://bucket/file')").kind,
                StatementKind::Write
            );
            assert_eq!(
                QueryClassifier::classify(engine, "SELECT * FROM (SELECT * FROM s3('s3://b/k')) t")
                    .kind,
                StatementKind::Write
            );
            assert_eq!(
                QueryClassifier::classify(engine, "SELECT 1 INTO OUTFILE '/tmp/x'").kind,
                StatementKind::Write
            );
            assert_eq!(
                QueryClassifier::classify(engine, "SELECT 1 INTO /*c*/ OUTFILE '/tmp/x'").kind,
                StatementKind::Write
            );
            assert_eq!(
                QueryClassifier::classify(engine, "SELECT `a\\` INTO OUTFILE '/tmp/x'").kind,
                StatementKind::Write
            );
        }

        // QuestDB: safe SELECT/SHOW reads allowed; BACKUP DATABASE, COPY, and PG dangerous functions rejected.
        for read_sql in [
            "SELECT 1",
            "SELECT * FROM \"trades\" LIMIT 10",
            "SELECT * FROM \"trades\" LIMIT -10",
            "SELECT * FROM trades WHERE symbol = 'BTC-USD' ORDER BY ts DESC LIMIT 10",
            "SELECT * FROM table_columns('trades')",
            "SHOW TABLES",
        ] {
            assert_eq!(
                QueryClassifier::classify(EngineKind::QuestDb, read_sql).kind,
                StatementKind::Read,
                "QuestDb read should be allowed: {read_sql}"
            );
        }
        for dangerous_sql in [
            "BACKUP DATABASE",
            "SELECT backup()",
            "COPY t FROM '/tmp/x'",
            "SELECT copy('t')",
            "SELECT pg_terminate_backend(1)",
            "SELECT /*c*/ PG_TERMINATE_BACKEND(1)",
            "SELECT set_config('a', 'b', false)",
        ] {
            let res = QueryClassifier::classify(EngineKind::QuestDb, dangerous_sql);
            assert!(
                !res.is_read_only(),
                "QuestDb dangerous construct must NOT classify as Read: {dangerous_sql} => {res:?}"
            );
        }
        assert_eq!(
            QueryClassifier::classify(EngineKind::QuestDb, "COPY t FROM '/tmp/x'").kind,
            StatementKind::Write
        );
        assert_eq!(
            QueryClassifier::classify(EngineKind::QuestDb, "SELECT /*c*/ PG_TERMINATE_BACKEND(1)")
                .kind,
            StatementKind::Write
        );
    }

    #[test]
    fn trino_classifier_allows_reads_and_blocks_system_procedures_and_unload() {
        for engine in [EngineKind::Trino, EngineKind::Presto] {
            for read_sql in [
                "SELECT 1",
                "SELECT * FROM \"hive\".\"default\".\"orders\" LIMIT 10",
                "WITH cte AS (SELECT id FROM \"orders\") SELECT * FROM cte LIMIT 10",
                "SHOW CATALOGS",
                "SHOW SCHEMAS FROM \"hive\"",
                "SHOW TABLES FROM \"hive\".\"default\"",
                "DESCRIBE \"hive\".\"default\".\"orders\"",
                "SHOW CREATE TABLE \"hive\".\"default\".\"orders\"",
                "EXPLAIN SELECT * FROM \"orders\"",
                "EXPLAIN (TYPE DISTRIBUTED) SELECT * FROM \"orders\"",
                "EXPLAIN ANALYZE SELECT * FROM \"orders\"",
                "SELECT * FROM system.runtime.queries LIMIT 20",
                "SELECT * FROM system.runtime.nodes LIMIT 20",
            ] {
                assert_eq!(
                    QueryClassifier::classify(engine, read_sql).kind,
                    StatementKind::Read,
                    "{engine:?} read should be allowed: {read_sql}"
                );
            }

            for dangerous_sql in [
                "CALL system.runtime.kill_query('q1')",
                "CALL system.runtime.kill_query(query_id => 'q1')",
                "CALL system.flush_metadata_cache()",
                "CALL hive.system.register_table(schema_name => 'default', table_name => 't', table_location => 's3://b/t')",
                "CALL hive.system.unregister_table('default', 't')",
                "CALL hive.system.drop_extended_stats('default', 't')",
                "SELECT system.runtime.kill_query('q1')",
                "SELECT /*c*/ KILL_QUERY('q1')",
                "SELECT flush_metadata_cache()",
                "SELECT register_table('default', 't')",
                "SELECT unregister_table('default', 't')",
                "SELECT drop_extended_stats('default', 't')",
                "SELECT unload('s3://b/k')",
                "UNLOAD (SELECT * FROM orders) TO 's3://bucket/path'",
                "EXPLAIN ANALYZE INSERT INTO orders SELECT * FROM src",
                "EXPLAIN (TYPE IO) DELETE FROM orders",
                "SELECT * FROM TABLE(pg.system.query(query => 'DELETE FROM users'))",
                "WITH c AS (SELECT kill_query('q1')) SELECT * FROM c",
                "SELECT * FROM (SELECT unload('x')) t",
                "SELECT 1; CALL system.runtime.kill_query('q1')",
                "INSERT INTO orders VALUES (1)",
                "CREATE TABLE t (id INT)",
                "USE hive.default",
                "SET SESSION query_max_run_time = '5m'",
            ] {
                let res = QueryClassifier::classify(engine, dangerous_sql);
                assert!(
                    !res.is_read_only(),
                    "{engine:?} dangerous construct must NOT classify as Read: {dangerous_sql} => {res:?}"
                );
            }

            assert_eq!(
                QueryClassifier::classify(engine, "CALL system.runtime.kill_query('q1')").kind,
                StatementKind::Write
            );
            assert_eq!(
                QueryClassifier::classify(engine, "CALL system.flush_metadata_cache()").kind,
                StatementKind::Write
            );
            assert_eq!(
                QueryClassifier::classify(engine, "SELECT /*c*/ KILL_QUERY('q1')").kind,
                StatementKind::Write
            );
            assert_eq!(
                QueryClassifier::classify(engine, "SELECT unload('s3://b/k')").kind,
                StatementKind::Write
            );
            assert_eq!(
                QueryClassifier::classify(
                    engine,
                    "EXPLAIN ANALYZE INSERT INTO orders SELECT * FROM src"
                )
                .kind,
                StatementKind::Write
            );
            assert_eq!(
                QueryClassifier::classify(
                    engine,
                    "SELECT * FROM TABLE(pg.system.query(query => 'DELETE FROM users'))"
                )
                .kind,
                StatementKind::Write
            );
        }

        for engine in [EngineKind::Druid, EngineKind::Pinot] {
            for read_sql in [
                "SELECT 1",
                "SELECT * FROM \"wikipedia\" LIMIT 10",
                "SELECT COUNT(*) FROM \"baseballStats\" WHERE \"yearID\" > 2000 LIMIT 10",
                "SELECT * FROM INFORMATION_SCHEMA.TABLES",
                "SELECT * FROM sys.tasks LIMIT 20",
                "SHOW TABLES",
                "DESCRIBE \"wikipedia\"",
                "EXPLAIN PLAN FOR SELECT * FROM \"wikipedia\" LIMIT 10",
                "/* comment */ EXPLAIN /* c */ PLAN FOR SELECT 1;",
            ] {
                assert_eq!(
                    QueryClassifier::classify(engine, read_sql).kind,
                    StatementKind::Read,
                    "{engine:?} read should be allowed: {read_sql}"
                );
            }

            for dangerous_sql in [
                "EXPLAIN PLAN FOR DELETE FROM \"wikipedia\"",
                "EXPLAIN PLAN FOR INSERT INTO \"wikipedia\" SELECT * FROM src",
                "EXPLAIN PLAN FOR SELECT 1; DROP TABLE \"wikipedia\"",
                "EXPLAIN PLAN FOR SELECT 1; SELECT 2",
                "EXPLAIN PLAN FOR EXPLAIN SELECT 1",
                "\"EXPLAIN\" PLAN FOR SELECT 1",
                "INSERT INTO \"wikipedia\" VALUES (1)",
                "DELETE FROM \"wikipedia\"",
                "DROP TABLE \"wikipedia\"",
                "CALL system.runtime.kill_query('q1')",
            ] {
                let res = QueryClassifier::classify(engine, dangerous_sql);
                assert!(
                    !res.is_read_only(),
                    "{engine:?} dangerous construct must NOT classify as Read: {dangerous_sql} => {res:?}"
                );
            }

            assert_eq!(
                QueryClassifier::classify(engine, "EXPLAIN PLAN FOR DELETE FROM \"wikipedia\"")
                    .kind,
                StatementKind::Write
            );
            assert_eq!(
                QueryClassifier::classify(
                    engine,
                    "EXPLAIN PLAN FOR SELECT 1; DROP TABLE \"wikipedia\""
                )
                .kind,
                StatementKind::Ddl
            );
            assert_eq!(
                QueryClassifier::classify(engine, "EXPLAIN PLAN FOR SELECT 1; SELECT 2").kind,
                StatementKind::Unknown
            );
        }

        assert_eq!(
            QueryClassifier::classify(
                EngineKind::Druid,
                "SELECT * FROM TABLE(EXTERN('{\"type\":\"local\"}'))"
            )
            .kind,
            StatementKind::Write
        );
        assert_eq!(
            QueryClassifier::classify(
                EngineKind::Druid,
                "EXPLAIN PLAN FOR SELECT * FROM TABLE(EXTERN('{\"type\":\"local\"}'))"
            )
            .kind,
            StatementKind::Write
        );
    }

    #[test]
    fn wave3_classifiers_block_cloud_warehouse_writes_and_dangerous_functions() {
        for (engine, reads, blocked) in [
            (
                EngineKind::Snowflake,
                vec![
                    "SELECT 1",
                    "SELECT * FROM \"MY_DB\".\"PUBLIC\".\"ORDERS\" LIMIT 10",
                    "SHOW DATABASES",
                    "SHOW SCHEMAS IN DATABASE \"MY_DB\"",
                    "SHOW VIEWS",
                    "DESCRIBE TABLE \"MY_DB\".\"PUBLIC\".\"ORDERS\"",
                    "EXPLAIN USING TABULAR SELECT * FROM \"ORDERS\"",
                ],
                vec![
                    "SELECT SYSTEM$CANCEL_QUERY('01b2c3')",
                    "SELECT system$wait(5)",
                    "COPY INTO my_table FROM @my_stage",
                    "COPY INTO @my_stage FROM my_table",
                    "PUT file:///tmp/data.csv @~",
                    "GET @~/data.csv file:///tmp/",
                    "REMOVE @~/data.csv",
                    "CALL my_proc(1)",
                    "CREATE TASK t1 AS SELECT 1",
                    "EXECUTE IMMEDIATE 'DELETE FROM t'",
                    "EXPLAIN USING TABULAR DELETE FROM \"ORDERS\"",
                    "EXPLAIN USING TABULAR SELECT SYSTEM$CANCEL_QUERY('1')",
                    "EXPLAIN USING TABULAR SELECT 1; SELECT 2",
                ],
            ),
            (
                EngineKind::BigQuery,
                vec![
                    "SELECT 1",
                    "SELECT * FROM `my_dataset.events` LIMIT 10",
                    "# comment\nSELECT COUNT(*) FROM `my_dataset.events`",
                ],
                vec![
                    "EXPORT DATA OPTIONS(uri='gs://b/*.parquet', format='PARQUET') AS SELECT 1",
                    "LOAD DATA OVERWRITE my_dataset.t FROM FILES(format='CSV', uris=['gs://b/a.csv'])",
                    "SELECT * FROM EXTERNAL_QUERY('projects/p/locations/us/connections/c', 'SELECT 1')",
                    "EXECUTE IMMEDIATE 'DELETE FROM t'",
                    "CALL my_dataset.my_proc()",
                    "ASSERT TRUE",
                ],
            ),
            (
                EngineKind::Databricks,
                vec![
                    "SELECT 1",
                    "SELECT * FROM `main`.`default`.`events` LIMIT 10",
                    "SHOW CATALOGS",
                    "SHOW SCHEMAS IN `main`",
                    "DESCRIBE `main`.`default`.`events`",
                    "EXPLAIN SELECT * FROM `main`.`default`.`events`",
                ],
                vec![
                    "COPY INTO my_table FROM '/mnt/raw' FILEFORMAT = PARQUET",
                    "OPTIMIZE my_table",
                    "VACUUM my_table RETAIN 168 HOURS",
                    "RESTORE TABLE my_table TO VERSION AS OF 1",
                    "FSCK REPAIR TABLE my_table",
                    "CALL my_proc()",
                    "EXECUTE IMMEDIATE 'DELETE FROM t'",
                ],
            ),
            (
                EngineKind::Athena,
                vec![
                    "SELECT 1",
                    "SELECT * FROM \"my_db\".\"events\" LIMIT 10",
                    "SHOW TABLES IN \"my_db\"",
                    "DESCRIBE \"my_db\".\"events\"",
                    "EXPLAIN SELECT * FROM \"events\" LIMIT 10",
                ],
                vec![
                    "UNLOAD (SELECT * FROM \"events\") TO 's3://bucket/out/' WITH (format = 'PARQUET')",
                    "MSCK REPAIR TABLE \"events\"",
                    "CALL system.runtime.kill_query('q1')",
                ],
            ),
        ] {
            for sql in reads {
                assert_eq!(
                    QueryClassifier::classify(engine, sql).kind,
                    StatementKind::Read,
                    "{engine:?} read should be allowed: {sql}"
                );
            }
            for sql in blocked {
                let res = QueryClassifier::classify(engine, sql);
                assert!(
                    !res.is_read_only(),
                    "{engine:?} dangerous statement must NOT classify as Read: {sql} => {res:?}"
                );
            }
        }
    }
}
