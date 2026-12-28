//! GPUI-free logic behind the Query editor: running editor text through the shared execution
//! policy, the status line, and schema-aware keyword completion.

use crate::i18n::tr;
use crate::trf;
use manta_core::classifier::redis::{parse_cli_tokens, session_block_reason};
use manta_core::connection::{AccessMode, EngineKind};
use manta_core::driver::{
    DriverAdapter, ObjectSchema, QueryResult, ScriptStatementOutcome, script_sql_preview,
};
use manta_core::engine_spec::{ClassifierKind, IdentQuoteStyle, SqlParserDialectKind};
use manta_core::policy::{ExecutionIntent, check_execution};
use manta_core::{MantaError, Result};

/// Largest `.sql` file the Query editor opens; bigger scripts belong in Import SQL File.
pub const SQL_FILE_MAX_BYTES: u64 = 5 * 1024 * 1024;

/// Reads a `.sql` file for the Query editor: UTF-8 text no larger than `max` bytes.
pub fn read_sql_file(path: &std::path::Path, max: u64) -> std::result::Result<String, String> {
    let name = path.display();
    let len = std::fs::metadata(path)
        .map_err(|e| trf!("Could not open {name}: {err}", name = name, err = e))?
        .len();
    if len > max {
        return Err(trf!("{name} is {size} MB; the editor opens files up to {max} MB. Use Import SQL File to run it.", name = name, size = format!("{:.1}", len as f64 / 1_048_576.0), max = max / 1_048_576));
    }
    let bytes = std::fs::read(path).map_err(|e| trf!("Could not read {name}: {err}", name = name, err = e))?;
    String::from_utf8(bytes).map_err(|_| trf!("{name} is not UTF-8 text", name = name))
}

/// Most rows a read shows; more are cut off and the result is marked truncated.
pub const QUERY_ROW_LIMIT: usize = 1000;

/// Keywords offered by completion, besides the active database's tables and columns.
const SQL_KEYWORDS: &[&str] = &[
    "ALL",
    "ALTER",
    "AND",
    "AS",
    "ASC",
    "AVG",
    "BEGIN",
    "BETWEEN",
    "BY",
    "CASE",
    "CAST",
    "CHECK",
    "COALESCE",
    "COMMIT",
    "CONSTRAINT",
    "COUNT",
    "CREATE",
    "CROSS",
    "DEFAULT",
    "DELETE",
    "DESC",
    "DISTINCT",
    "DROP",
    "ELSE",
    "END",
    "EXCEPT",
    "EXISTS",
    "EXPLAIN",
    "FALSE",
    "FOREIGN",
    "FROM",
    "FULL",
    "GROUP",
    "HAVING",
    "IN",
    "INDEX",
    "INNER",
    "INSERT",
    "INTERSECT",
    "INTO",
    "IS",
    "JOIN",
    "KEY",
    "LEFT",
    "LIKE",
    "LIMIT",
    "MAX",
    "MIN",
    "NOT",
    "NULL",
    "OFFSET",
    "ON",
    "OR",
    "ORDER",
    "OUTER",
    "PRIMARY",
    "RECURSIVE",
    "REFERENCES",
    "RETURNING",
    "RIGHT",
    "ROLLBACK",
    "SELECT",
    "SET",
    "SUM",
    "TABLE",
    "THEN",
    "TRUE",
    "UNION",
    "UNIQUE",
    "UPDATE",
    "USING",
    "VALUES",
    "VIEW",
    "WHEN",
    "WHERE",
    "WITH",
];

/// Outcome of one run: rows from a read, or the affected-row count of a write.
#[derive(Debug, Clone)]
pub struct QueryRun {
    /// Ran through `execute_write` (the result has no rows).
    pub write: bool,
    pub result: QueryResult,
}

impl QueryRun {
    /// `N rows · X ms` (with `· truncated at N` when cut at the row limit), or `N rows affected · X ms`.
    pub fn summary(&self) -> String {
        let r = &self.result;
        if self.write {
            return format!(
                "{} · {} ms",
                rows_affected_text(r.rows_affected),
                r.execution_time_ms
            );
        }
        let mut line = format!(
            "{} · {} ms",
            rows_text(r.rows.len()),
            r.execution_time_ms
        );
        if r.truncated {
            line.push_str(&truncated_text(r.rows.len()));
        }
        line
    }
}

fn rows_text(n: usize) -> String {
    if n == 1 { tr("1 row").to_string() } else { trf!("{n} rows", n = n) }
}

fn rows_affected_text(n: u64) -> String {
    if n == 1 { tr("1 row affected").to_string() } else { trf!("{n} rows affected", n = n) }
}

fn truncated_text(n: usize) -> String {
    format!(" · {}", trf!("truncated at {n}", n = n))
}

/// Runs editor text with the same policy as the agent bridge. A read runs through
/// `execute_read` (capped at [`QUERY_ROW_LIMIT`]); anything else is checked as a mutation and,
/// when the access mode allows it, runs through `execute_write` — the human at the keyboard
/// is the approver. Session switches and read-only rejections come back as errors.
fn is_redis_read_query(sql: &str) -> bool {
    manta_drivers::redis::parse_cli_tokens(sql.trim())
        .map(|toks| manta_drivers::redis::is_read_only_redis_command(&toks))
        .unwrap_or(false)
}

enum NonSqlOutcome {
    Read,
    Write,
}

fn check_non_sql(
    engine: EngineKind,
    access: AccessMode,
    text: &str,
) -> Option<Result<NonSqlOutcome>> {
    let (is_read, session_block) = match engine.spec().classifier {
        ClassifierKind::Sql | ClassifierKind::MongoMql => return None,
        ClassifierKind::RedisCli => (
            is_redis_read_query(text),
            parse_cli_tokens(text.trim())
                .ok()
                .and_then(|tokens| session_block_reason(&tokens)),
        ),
    };
    if is_read {
        Some(Ok(NonSqlOutcome::Read))
    } else if access == AccessMode::ReadOnly {
        Some(Err(MantaError::ReadOnlyBlocked(trf!("Connection is Read-Only: mutating {engine} commands are blocked", engine = format!("{:?}", engine)))))
    } else if let Some(reason) = session_block {
        Some(Err(MantaError::SessionSwitchBlocked(reason)))
    } else {
        Some(Ok(NonSqlOutcome::Write))
    }
}

fn supports_driver_execute_script(engine: EngineKind) -> bool {
    match engine.spec().sql.map(|s| s.parser_dialect) {
        Some(
            SqlParserDialectKind::Postgres
            | SqlParserDialectKind::Redshift
            | SqlParserDialectKind::MySql
            | SqlParserDialectKind::Sqlite
            | SqlParserDialectKind::DuckDb,
        ) => true,
        Some(
            SqlParserDialectKind::MsSql
            | SqlParserDialectKind::ClickHouse
            | SqlParserDialectKind::Trino
            | SqlParserDialectKind::Snowflake
            | SqlParserDialectKind::BigQuery
            | SqlParserDialectKind::Databricks
            | SqlParserDialectKind::Generic,
        )
        | None => false,
    }
}

pub async fn run_query(
    driver: &dyn DriverAdapter,
    engine: EngineKind,
    access: AccessMode,
    database: &str,
    sql: &str,
) -> Result<QueryRun> {
    run_query_with_limit(driver, engine, access, database, sql, QUERY_ROW_LIMIT).await
}

/// Like [`run_query`] with a caller-configured result row limit (up to 500k).
pub async fn run_query_with_limit(
    driver: &dyn DriverAdapter,
    engine: EngineKind,
    access: AccessMode,
    database: &str,
    sql: &str,
    row_limit: usize,
) -> Result<QueryRun> {
    let cap = row_limit.clamp(1, 500_000);
    match check_non_sql(engine, access, sql) {
        Some(Ok(NonSqlOutcome::Read)) => {
            return Ok(QueryRun {
                write: false,
                result: driver.execute_read(database, sql, Some(cap)).await?,
            });
        }
        Some(Ok(NonSqlOutcome::Write)) => {
            return Ok(QueryRun {
                write: true,
                result: driver.execute_write(database, sql).await?,
            });
        }
        Some(Err(err)) => return Err(err),
        None => {}
    }
    match check_execution(engine, access, ExecutionIntent::Read, sql) {
        Ok(_) => Ok(QueryRun {
            write: false,
            result: driver
                .execute_read(database, sql, Some(cap))
                .await?,
        }),
        Err(err @ MantaError::SessionSwitchBlocked(_)) => Err(err),
        Err(_) => {
            check_execution(engine, access, ExecutionIntent::Mutate, sql)?;
            Ok(QueryRun {
                write: true,
                result: driver.execute_write(database, sql).await?,
            })
        }
    }
}

/// Whether `sql` may be run again by an export: only what the policy accepts as a read.
pub fn exportable(engine: EngineKind, access: AccessMode, sql: &str) -> bool {
    check_execution(engine, access, ExecutionIntent::Read, sql).is_ok()
}

/// The text a run executes: the selection when it holds more than whitespace, otherwise the
/// whole editor. `None` when there is nothing to run.
pub fn run_text(text: &str, selection: &str) -> Option<String> {
    [selection, text]
        .into_iter()
        .find(|s| !s.trim().is_empty())
        .map(str::to_string)
}

/// What `Run` (`Ctrl+Enter`) should execute: either one statement or a multi-statement script
/// when the user highlighted multiple statements.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunTarget {
    Single(String),
    Script { raw: String, statements: Vec<String> },
}

/// Resolves what `Run` executes:
/// - If `selection` is non-whitespace: splits it into statements; `0` statements -> `None`,
///   `1` statement -> `RunTarget::Single`, `>1` statements -> `RunTarget::Script`.
/// - Otherwise: returns the single statement at `cursor_byte`.
pub fn resolve_run_target(
    engine: EngineKind,
    full_text: &str,
    selection: &str,
    cursor_byte: usize,
) -> Option<RunTarget> {
    if !selection.trim().is_empty() {
        let spans = crate::sql_spans::split_statements_with_spans(engine, selection);
        return match spans.len() {
            0 => None,
            1 => Some(RunTarget::Single(spans.into_iter().next().unwrap().sql)),
            _ => Some(RunTarget::Script {
                raw: selection.to_string(),
                statements: spans.into_iter().map(|s| s.sql).collect(),
            }),
        };
    }
    crate::sql_spans::statement_at_cursor(engine, full_text, cursor_byte)
        .map(|s| RunTarget::Single(s.sql))
}

/// The text `Run` executes: the selection when it holds more than whitespace, otherwise the
/// single statement covering `cursor_byte`. `None` when there is nothing executable to run.
pub fn run_target_text(
    engine: EngineKind,
    full_text: &str,
    selection: &str,
    cursor_byte: usize,
) -> Option<String> {
    if !selection.trim().is_empty() {
        return Some(selection.to_string());
    }
    crate::sql_spans::statement_at_cursor(engine, full_text, cursor_byte).map(|s| s.sql)
}

/// Per-statement result entry returned by [`run_script_with_limit`].
#[derive(Debug, Clone)]
pub struct ScriptResultEntry {
    pub outcome: ScriptStatementOutcome,
    /// SQL eligible for Export → All rows (populated for read-only scripts).
    pub export_sql: Option<String>,
}

/// Outcome of executing a multi-statement script (`Run all`).
#[derive(Debug, Clone)]
pub struct ScriptRun {
    pub statements_executed: u64,
    pub total_rows_affected: u64,
    pub execution_time_ms: u64,
    /// True if the script contained any non-read statement (ran through `execute_script`).
    pub write: bool,
    /// Result of the last statement that returned columns/rows, if any.
    pub last_result: Option<QueryResult>,
    /// SQL eligible for Export (populated only when every statement in the script was a read
    /// and the last statement returned rows).
    pub export_sql: Option<String>,
    /// Ordered per-statement results (powers multi-result tabs & Summary view).
    pub outcomes: Vec<ScriptResultEntry>,
}

impl ScriptRun {
    pub fn summary(&self) -> String {
        let stmts = match self.statements_executed {
            1 => tr("1 statement").to_string(),
            n => trf!("{n} statements", n = n),
        };
        if let Some(r) = &self.last_result {
            let mut line = format!(
                "{stmts} · {} · {} ms",
                rows_text(r.rows.len()),
                self.execution_time_ms
            );
            if r.truncated {
                line.push_str(&truncated_text(r.rows.len()));
            }
            line
        } else {
            format!(
                "{stmts} · {} · {} ms",
                rows_affected_text(self.total_rows_affected),
                self.execution_time_ms
            )
        }
    }
}

/// Extracts uppercase ASCII identifier words from `sql`, skipping string literals, quoted
/// identifiers, and SQL comments.
fn unquoted_keywords(engine: EngineKind, sql: &str) -> Vec<String> {
    let sql_spec = engine.spec().sql;
    let hash_comments = sql_spec.is_some_and(|s| s.supports_hash_comments);
    let dollar_quoting = sql_spec.is_some_and(|s| s.supports_dollar_quoting);
    let backtick_ident = sql_spec.is_some_and(|s| s.quote_style == IdentQuoteStyle::Backtick);
    let is_mysql_dialect =
        sql_spec.is_some_and(|s| s.parser_dialect == SqlParserDialectKind::MySql);
    let is_pg_dialect =
        sql_spec.is_some_and(|s| s.parser_dialect == SqlParserDialectKind::Postgres);
    let bytes = sql.as_bytes();
    let mut i = 0;
    let mut words = Vec::new();

    while i < bytes.len() {
        if bytes[i..].starts_with(b"--") || (hash_comments && bytes[i] == b'#') {
            i = bytes[i..]
                .iter()
                .position(|&b| b == b'\n')
                .map_or(bytes.len(), |off| i + off + 1);
        } else if bytes[i..].starts_with(b"/*") {
            let mut depth = 1usize;
            i += 2;
            while i < bytes.len() && depth > 0 {
                if is_pg_dialect && bytes[i..].starts_with(b"/*") {
                    depth += 1;
                    i += 2;
                } else if bytes[i..].starts_with(b"*/") {
                    depth -= 1;
                    i += 2;
                } else {
                    i += 1;
                }
            }
        } else if dollar_quoting && bytes[i] == b'$' {
            let mut j = i + 1;
            if j < bytes.len() && (bytes[j].is_ascii_alphabetic() || bytes[j] == b'_') {
                j += 1;
                while j < bytes.len() && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'_') {
                    j += 1;
                }
            }
            if bytes.get(j) == Some(&b'$') {
                let tag = &bytes[i..=j];
                let mut k = j + 1;
                while k < bytes.len() && !bytes[k..].starts_with(tag) {
                    k += 1;
                }
                i = if k < bytes.len() {
                    k + tag.len()
                } else {
                    bytes.len()
                };
            } else {
                i += 1;
            }
        } else if bytes[i] == b'\'' {
            let esc = is_mysql_dialect
                || (is_pg_dialect && i > 0 && matches!(bytes[i - 1], b'E' | b'e'));
            i += 1;
            while i < bytes.len() {
                if esc && bytes[i] == b'\\' && i + 1 < bytes.len() {
                    let ch = sql[i + 1..].chars().next().unwrap();
                    i += 1 + ch.len_utf8();
                } else if bytes[i] == b'\'' {
                    if bytes.get(i + 1) == Some(&b'\'') {
                        i += 2;
                    } else {
                        i += 1;
                        break;
                    }
                } else {
                    let ch = sql[i..].chars().next().unwrap();
                    i += ch.len_utf8();
                }
            }
        } else if bytes[i] == b'"' || (backtick_ident && bytes[i] == b'`') {
            let q = bytes[i];
            i += 1;
            while i < bytes.len() {
                if bytes[i] == q {
                    if bytes.get(i + 1) == Some(&q) {
                        i += 2;
                    } else {
                        i += 1;
                        break;
                    }
                } else {
                    let ch = sql[i..].chars().next().unwrap();
                    i += ch.len_utf8();
                }
            }
        } else if bytes[i].is_ascii_alphabetic() || bytes[i] == b'_' {
            let start = i;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            words.push(sql[start..i].to_ascii_uppercase());
        } else {
            let ch = sql[i..].chars().next().unwrap();
            i += ch.len_utf8();
        }
    }
    words
}

/// Returns true if any statement in `stmts` starts with explicit transaction control (`BEGIN`,
/// `START TRANSACTION`, `COMMIT`, `ROLLBACK`, `END`, `SAVEPOINT`, `RELEASE`).
pub fn script_has_explicit_tx(engine: EngineKind, stmts: &[String]) -> bool {
    stmts.iter().any(|stmt| {
        let words = unquoted_keywords(engine, stmt);
        match words.first().map(String::as_str) {
            Some("BEGIN" | "COMMIT" | "ROLLBACK" | "END" | "SAVEPOINT" | "RELEASE") => true,
            Some("START") => words.get(1).map(String::as_str) == Some("TRANSACTION"),
            _ => false,
        }
    })
}

/// Returns true if any statement in `stmts` cannot run inside a transaction block on `engine`
/// (`VACUUM`, `CREATE/DROP/ALTER DATABASE`, `ALTER SYSTEM`, `CREATE/DROP TABLESPACE`,
/// `DISCARD`, or PostgreSQL `CONCURRENTLY` / `CLUSTER` / `REINDEX DATABASE|SYSTEM`).
pub fn script_has_non_tx_statement(engine: EngineKind, stmts: &[String]) -> bool {
    let is_pg_dialect = engine
        .spec()
        .sql
        .is_some_and(|s| s.parser_dialect == SqlParserDialectKind::Postgres);
    stmts.iter().any(|stmt| {
        let words = unquoted_keywords(engine, stmt);
        let first = words.first().map(String::as_str);
        let second = words.get(1).map(String::as_str);
        match (first, second) {
            (Some("VACUUM" | "DISCARD"), _) => true,
            (Some("CREATE" | "DROP" | "ALTER"), Some("DATABASE" | "TABLESPACE")) => true,
            (Some("ALTER"), Some("SYSTEM")) => true,
            (Some("CLUSTER"), _) if is_pg_dialect => true,
            (Some("REINDEX"), Some("DATABASE" | "SYSTEM")) if is_pg_dialect => true,
            _ => {
                is_pg_dialect
                    && matches!(first, Some("CREATE" | "DROP" | "REINDEX" | "REFRESH"))
                    && words.iter().any(|w| w == "CONCURRENTLY")
            }
        }
    })
}

/// Executes a pre-split multi-statement script through the shared policy.
///
/// Every statement is policy-checked before any statement executes. All-read scripts run each
/// statement via `execute_read` (preserving strict read-only transaction isolation); scripts
/// with any write run via `execute_script` on one connection.
pub async fn run_script(
    driver: &dyn DriverAdapter,
    engine: EngineKind,
    access: AccessMode,
    database: &str,
    statements: &[String],
) -> Result<ScriptRun> {
    run_script_with_limit(driver, engine, access, database, statements, QUERY_ROW_LIMIT).await
}

/// Like [`run_script`] with a caller-configured result row limit (up to 500k).
pub async fn run_script_with_limit(
    driver: &dyn DriverAdapter,
    engine: EngineKind,
    access: AccessMode,
    database: &str,
    statements: &[String],
    row_limit: usize,
) -> Result<ScriptRun> {
    let cap = row_limit.clamp(1, 500_000);
    let non_empty: Vec<String> = statements
        .iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    if non_empty.is_empty() {
        return Ok(ScriptRun {
            statements_executed: 0,
            total_rows_affected: 0,
            execution_time_ms: 0,
            write: false,
            last_result: None,
            export_sql: None,
            outcomes: Vec::new(),
        });
    }

    // Pre-check EVERY statement before executing anything so a trailing write or `USE`
    // cannot sneak in after earlier statements have already run.
    let mut any_write = false;
    for stmt in &non_empty {
        if let Some(res) = check_non_sql(engine, access, stmt) {
            if matches!(res?, NonSqlOutcome::Write) {
                any_write = true;
            }
            continue;
        }
        match check_execution(engine, access, ExecutionIntent::Read, stmt) {
            Ok(_) => {}
            Err(err @ MantaError::SessionSwitchBlocked(_)) => return Err(err),
            Err(_) => {
                check_execution(engine, access, ExecutionIntent::Mutate, stmt)?;
                any_write = true;
            }
        }
    }

    if !any_write {
        let mut total_ms = 0u64;
        let mut last_result = None;
        let mut last_sql = None;
        let mut outcomes = Vec::with_capacity(non_empty.len());
        for (idx, stmt) in non_empty.iter().enumerate() {
            let res = driver
                .execute_read(database, stmt, Some(cap))
                .await
                .map_err(|e| match e {
                    MantaError::Cancelled => MantaError::Cancelled,
                    other => MantaError::Driver(trf!("Statement #{n} failed: {err}", n = idx + 1, err = other)),
                })?;
            total_ms += res.execution_time_ms;
            outcomes.push(ScriptResultEntry {
                outcome: ScriptStatementOutcome {
                    index: idx + 1,
                    sql_preview: script_sql_preview(stmt),
                    rows_affected: 0,
                    execution_time_ms: res.execution_time_ms,
                    result: Some(res.clone()),
                },
                export_sql: Some(stmt.clone()),
            });
            last_result = Some(res);
            last_sql = Some(stmt.clone());
        }
        return Ok(ScriptRun {
            statements_executed: non_empty.len() as u64,
            total_rows_affected: 0,
            execution_time_ms: total_ms,
            write: false,
            last_result,
            export_sql: last_sql,
            outcomes,
        });
    }

    if !supports_driver_execute_script(engine) {
        let mut total_ms = 0u64;
        let mut total_affected = 0u64;
        let mut last_result = None;
        let mut outcomes = Vec::with_capacity(non_empty.len());
        for (idx, stmt) in non_empty.iter().enumerate() {
            let run = run_query_with_limit(driver, engine, access, database, stmt, cap)
                .await
                .map_err(|e| match e {
                    MantaError::Cancelled => MantaError::Cancelled,
                    other => MantaError::Driver(trf!("Statement #{n} failed: {err}", n = idx + 1, err = other)),
                })?;
            total_ms += run.result.execution_time_ms;
            total_affected += run.result.rows_affected;
            let has_rows = !run.result.columns.is_empty() || !run.result.rows.is_empty();
            let stmt_result = has_rows.then(|| run.result.clone());
            outcomes.push(ScriptResultEntry {
                outcome: ScriptStatementOutcome {
                    index: idx + 1,
                    sql_preview: script_sql_preview(stmt),
                    rows_affected: run.result.rows_affected,
                    execution_time_ms: run.result.execution_time_ms,
                    result: stmt_result.clone(),
                },
                export_sql: None,
            });
            if let Some(r) = stmt_result {
                last_result = Some(r);
            }
        }
        return Ok(ScriptRun {
            statements_executed: non_empty.len() as u64,
            total_rows_affected: total_affected,
            execution_time_ms: total_ms,
            write: true,
            last_result,
            export_sql: None,
            outcomes,
        });
    }

    let wrap_tx = driver.capabilities().supports_transactions
        && !script_has_explicit_tx(engine, &non_empty)
        && !script_has_non_tx_statement(engine, &non_empty);
    let res = driver
        .execute_script(database, &non_empty, wrap_tx, Some(cap))
        .await?;
    let outcomes = res
        .outcomes
        .into_iter()
        .map(|outcome| ScriptResultEntry {
            outcome,
            export_sql: None,
        })
        .collect();
    Ok(ScriptRun {
        statements_executed: res.statements_executed,
        total_rows_affected: res.total_rows_affected,
        execution_time_ms: res.execution_time_ms,
        write: true,
        last_result: res.last_result,
        export_sql: None,
        outcomes,
    })
}

/// Table and column names of `objects`, sorted and without duplicates.
pub fn completion_names(objects: &[ObjectSchema]) -> Vec<String> {
    let mut names: Vec<String> = objects
        .iter()
        .flat_map(|o| std::iter::once(&o.name).chain(o.columns.iter().map(|c| &c.name)))
        .cloned()
        .collect();
    names.sort();
    names.dedup();
    names
}

/// Keywords, then `names`, starting with `prefix` (ignoring case). Nothing for an empty
/// prefix, and never the word already typed in full.
pub fn completions(prefix: &str, names: &[String]) -> Vec<String> {
    if prefix.is_empty() {
        return Vec::new();
    }
    let prefix = prefix.to_lowercase();
    SQL_KEYWORDS
        .iter()
        .map(|k| k.to_string())
        .chain(names.iter().cloned())
        .filter(|word| {
            let word = word.to_lowercase();
            word.starts_with(&prefix) && word != prefix
        })
        .collect()
}

/// Active sub-tab in `QueryView`'s bottom pane.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum QueryBottomTab {
    #[default]
    Results,
    Charts,
    Map,
    Explain,
    History,
}

/// Pure bottom-pane state for a Query tab: active sub-tab, cached query result (preserved across
/// `Results | Explain | History` switches), explain availability, and maximize toggle.
#[derive(Debug, Clone, Default)]
pub struct QueryBottomState {
    pub active_tab: QueryBottomTab,
    pub result: Option<QueryResult>,
    pub has_plan: bool,
    pub results_maximized: bool,
    last_non_history_tab: QueryBottomTab,
}

impl QueryBottomState {
    /// Switches the visible bottom tab without disturbing the cached [`QueryResult`] or plan.
    pub fn switch_tab(&mut self, tab: QueryBottomTab) {
        self.active_tab = tab;
        if tab != QueryBottomTab::History {
            self.last_non_history_tab = tab;
        }
    }

    /// Toggles between `History` and the most recent non-history tab, returning `true` when
    /// `History` is now active.
    pub fn toggle_history(&mut self) -> bool {
        if self.active_tab == QueryBottomTab::History {
            self.active_tab = self.last_non_history_tab;
            false
        } else {
            self.last_non_history_tab = self.active_tab;
            self.active_tab = QueryBottomTab::History;
            true
        }
    }

    /// Prepares state for a new `RunQuery` / `RunAllQueries` execution.
    pub fn begin_query(&mut self) {
        self.result = None;
        self.has_plan = false;
        self.active_tab = QueryBottomTab::Results;
        self.last_non_history_tab = QueryBottomTab::Results;
    }

    /// Stores a completed query execution result and auto-selects `Explain` if a typed
    /// `EXPLAIN` produced a parsed plan, otherwise `Results`.
    pub fn finish_query(&mut self, result: Option<QueryResult>, has_plan: bool) {
        self.result = result;
        self.has_plan = has_plan;
        self.active_tab = if has_plan {
            QueryBottomTab::Explain
        } else {
            QueryBottomTab::Results
        };
        self.last_non_history_tab = self.active_tab;
    }

    /// Prepares state for an Explain execution while preserving the existing `Results` dataset.
    pub fn begin_explain(&mut self) {
        self.has_plan = false;
        self.active_tab = QueryBottomTab::Explain;
        self.last_non_history_tab = QueryBottomTab::Explain;
    }

    /// Finishes an Explain execution and keeps `Explain` selected while preserving `result`.
    pub fn finish_explain(&mut self, succeeded: bool) {
        self.has_plan = succeeded;
        self.active_tab = QueryBottomTab::Explain;
        self.last_non_history_tab = QueryBottomTab::Explain;
    }

    /// Toggles maximized mode for the bottom pane.
    pub fn toggle_maximize(&mut self) {
        self.results_maximized = !self.results_maximized;
    }
}

/// Computes the clamped editor height share (`EDITOR_SHARE_MIN..=EDITOR_SHARE_MAX`) for a
/// vertical splitter drag at `pointer_y` inside a body spanning `body_top..body_top+body_height`.
pub fn editor_share_at(pointer_y: f32, body_top: f32, body_height: f32) -> f32 {
    if !body_height.is_finite() || body_height <= 1.0 {
        return crate::ui::prefs::DEFAULT_EDITOR_SHARE;
    }
    ((pointer_y - body_top) / body_height).clamp(
        crate::ui::prefs::EDITOR_SHARE_MIN,
        crate::ui::prefs::EDITOR_SHARE_MAX,
    )
}

#[cfg(test)]
mod tests {
    #[test]
    fn read_sql_file_checks_size_and_encoding() {
        let dir = tempfile::tempdir().unwrap();
        let ok = dir.path().join("ok.sql");
        std::fs::write(&ok, "SELECT 1;\n").unwrap();
        assert_eq!(super::read_sql_file(&ok, 100).unwrap(), "SELECT 1;\n");

        let err = super::read_sql_file(&ok, 4).unwrap_err();
        assert!(err.contains("Import SQL File"), "{err}");

        let bin = dir.path().join("bin.sql");
        std::fs::write(&bin, [0xff, 0xfe, 0x00]).unwrap();
        assert!(
            super::read_sql_file(&bin, 100)
                .unwrap_err()
                .contains("not UTF-8")
        );

        let missing = super::read_sql_file(&dir.path().join("none.sql"), 100).unwrap_err();
        assert!(missing.starts_with("Could not open"), "{missing}");
    }

    use super::*;

    #[test]
    fn exportable_only_for_reads() {
        for engine in [EngineKind::Sqlite, EngineKind::Postgres, EngineKind::MySql] {
            for access in [AccessMode::ReadOnly, AccessMode::AutoApprove] {
                assert!(exportable(engine, access, "SELECT 1"), "{engine:?}");
                assert!(
                    !exportable(engine, access, "UPDATE t SET a = 1"),
                    "{engine:?}"
                );
                assert!(exportable(engine, access, "EXPLAIN SELECT 1"), "{engine:?}");
            }
        }
        for access in [AccessMode::ReadOnly, AccessMode::AutoApprove] {
            assert!(exportable(
                EngineKind::MongoDb,
                access,
                "db.users.find({ active: true }).sort({ age: -1 }).limit(10)"
            ));
            assert!(!exportable(
                EngineKind::MongoDb,
                access,
                "db.users.deleteOne({ _id: 1 })"
            ));
            assert!(!exportable(
                EngineKind::MongoDb,
                access,
                "db.orders.aggregate([{ $out: 'x' }]).explain('executionStats')"
            ));
        }
    }

    #[test]
    fn resolve_run_target_splits_mql_selection_and_cursor() {
        let script = "db.users.find({ a: 1 }).limit(5);\ndb.orders.countDocuments({})";
        let target = resolve_run_target(EngineKind::MongoDb, script, script, 0).unwrap();
        assert_eq!(
            target,
            RunTarget::Script {
                raw: script.to_string(),
                statements: vec![
                    "db.users.find({ a: 1 }).limit(5)".to_string(),
                    "db.orders.countDocuments({})".to_string(),
                ],
            }
        );
        let single = resolve_run_target(EngineKind::MongoDb, script, "", 5).unwrap();
        assert_eq!(
            single,
            RunTarget::Single("db.users.find({ a: 1 }).limit(5)".to_string())
        );
    }

    #[test]
    fn editor_share_at_clamps_to_bounds_and_handles_degenerate_heights() {
        use crate::ui::prefs::{DEFAULT_EDITOR_SHARE, EDITOR_SHARE_MAX, EDITOR_SHARE_MIN};

        assert_eq!(editor_share_at(500.0, 100.0, 800.0), 0.5);
        assert_eq!(editor_share_at(0.0, 100.0, 800.0), EDITOR_SHARE_MIN);
        assert_eq!(editor_share_at(1200.0, 100.0, 800.0), EDITOR_SHARE_MAX);
        assert_eq!(editor_share_at(10.0, 0.0, 0.0), DEFAULT_EDITOR_SHARE);
        assert_eq!(editor_share_at(10.0, 0.0, f32::NAN), DEFAULT_EDITOR_SHARE);
    }

    #[test]
    fn unquoted_keywords_respects_clickhouse_backticks_and_mariadb_comments() {
        assert!(!script_has_explicit_tx(
            EngineKind::ClickHouse,
            &["SELECT `BEGIN` FROM `events`".into()]
        ));
        assert!(script_has_explicit_tx(
            EngineKind::MariaDb,
            &["# comment\nBEGIN".into()]
        ));
        assert!(!supports_driver_execute_script(EngineKind::ClickHouse));
        assert!(!supports_driver_execute_script(EngineKind::MsSql));
        assert!(supports_driver_execute_script(EngineKind::DuckDb));
        assert!(supports_driver_execute_script(EngineKind::QuestDb));
        assert!(supports_driver_execute_script(EngineKind::Doris));
    }

    #[tokio::test]
    async fn run_script_disables_wrap_tx_when_driver_lacks_transactions() {
        use std::future::Future;
        use std::pin::Pin;
        use std::sync::{Arc, Mutex};
        use manta_core::driver::{
            CellEdit, DriverCapabilities, PageRequest, SchemaSummary, ScriptRunResult,
            ScriptStatementOutcome,
        };

        struct RecordingDriver {
            engine: EngineKind,
            supports_tx: bool,
            wrap_tx_seen: Arc<Mutex<Option<bool>>>,
        }

        impl DriverAdapter for RecordingDriver {
            fn engine(&self) -> EngineKind {
                self.engine
            }
            fn capabilities(&self) -> DriverCapabilities {
                DriverCapabilities {
                    supports_transactions: self.supports_tx,
                    ..Default::default()
                }
            }
            fn list_databases<'a, 't>(
                &'a self,
            ) -> Pin<Box<dyn Future<Output = Result<Vec<String>>> + Send + 't>>
            where
                'a: 't,
                Self: 't,
            {
                Box::pin(async { Ok(vec![]) })
            }
            fn get_schema<'a, 'b, 'c, 't>(
                &'a self,
                _: &'b str,
                _: Option<&'c str>,
            ) -> Pin<Box<dyn Future<Output = Result<SchemaSummary>> + Send + 't>>
            where
                'a: 't,
                'b: 't,
                'c: 't,
                Self: 't,
            {
                Box::pin(async { Ok(SchemaSummary::default()) })
            }
            fn fetch_page<'a, 'b, 't>(
                &'a self,
                _: &'b str,
                _: PageRequest,
            ) -> Pin<Box<dyn Future<Output = Result<QueryResult>> + Send + 't>>
            where
                'a: 't,
                'b: 't,
                Self: 't,
            {
                Box::pin(async { unimplemented!() })
            }
            fn execute_read<'a, 'b, 'c, 't>(
                &'a self,
                _: &'b str,
                _: &'c str,
                _: Option<usize>,
            ) -> Pin<Box<dyn Future<Output = Result<QueryResult>> + Send + 't>>
            where
                'a: 't,
                'b: 't,
                'c: 't,
                Self: 't,
            {
                Box::pin(async { unimplemented!() })
            }
            fn execute_write<'a, 'b, 'c, 't>(
                &'a self,
                _: &'b str,
                _: &'c str,
            ) -> Pin<Box<dyn Future<Output = Result<QueryResult>> + Send + 't>>
            where
                'a: 't,
                'b: 't,
                'c: 't,
                Self: 't,
            {
                Box::pin(async { Ok(QueryResult::default()) })
            }
            fn execute_script<'a, 'b, 'c, 't>(
                &'a self,
                _database: &'b str,
                statements: &'c [String],
                wrap_tx: bool,
                _row_limit: Option<usize>,
            ) -> Pin<Box<dyn Future<Output = Result<ScriptRunResult>> + Send + 't>>
            where
                'a: 't,
                'b: 't,
                'c: 't,
                Self: 't,
            {
                *self.wrap_tx_seen.lock().unwrap() = Some(wrap_tx);
                let outcomes = statements
                    .iter()
                    .enumerate()
                    .map(|(i, s)| ScriptStatementOutcome {
                        index: i + 1,
                        sql_preview: script_sql_preview(s),
                        rows_affected: 1,
                        execution_time_ms: 0,
                        result: None,
                    })
                    .collect();
                let count = statements.len() as u64;
                Box::pin(async move {
                    Ok(ScriptRunResult {
                        statements_executed: count,
                        outcomes,
                        ..Default::default()
                    })
                })
            }
            fn apply_edits<'a, 'b, 'c, 'd, 't>(
                &'a self,
                _: &'b str,
                _: &'c str,
                _: &'d [CellEdit],
            ) -> Pin<Box<dyn Future<Output = Result<u64>> + Send + 't>>
            where
                'a: 't,
                'b: 't,
                'c: 't,
                'd: 't,
                Self: 't,
            {
                Box::pin(async { unimplemented!() })
            }
            fn close<'a, 't>(
                &'a self,
            ) -> Pin<Box<dyn Future<Output = Result<()>> + Send + 't>>
            where
                'a: 't,
                Self: 't,
            {
                Box::pin(async { Ok(()) })
            }
        }

        let stmts = vec![
            "INSERT INTO \"events\" VALUES (1)".to_string(),
            "INSERT INTO \"events\" VALUES (2)".to_string(),
        ];

        let qd_seen = Arc::new(Mutex::new(None));
        let qd = RecordingDriver {
            engine: EngineKind::QuestDb,
            supports_tx: false,
            wrap_tx_seen: qd_seen.clone(),
        };
        run_script(&qd, EngineKind::QuestDb, AccessMode::AutoApprove, "qdb", &stmts)
            .await
            .unwrap();
        assert_eq!(*qd_seen.lock().unwrap(), Some(false));

        let rs_seen = Arc::new(Mutex::new(None));
        let rs = RecordingDriver {
            engine: EngineKind::Redshift,
            supports_tx: true,
            wrap_tx_seen: rs_seen.clone(),
        };
        run_script(&rs, EngineKind::Redshift, AccessMode::AutoApprove, "dev", &stmts)
            .await
            .unwrap();
        assert_eq!(*rs_seen.lock().unwrap(), Some(true));
    }

    /// Counts every statement and edit that reaches it.
    struct Untouched(std::sync::atomic::AtomicUsize);

    type Fut<'a, T> =
        std::pin::Pin<Box<dyn std::future::Future<Output = Result<T>> + Send + 'a>>;

    impl Untouched {
        fn call<'a, T: 'a>(&'a self) -> Fut<'a, T> {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Box::pin(async { Err(MantaError::Unsupported("mock".into())) })
        }
    }

    impl DriverAdapter for Untouched {
        fn engine(&self) -> EngineKind {
            EngineKind::Redis
        }
        fn capabilities(&self) -> manta_core::driver::DriverCapabilities {
            Default::default()
        }
        fn list_databases<'a, 't>(&'a self) -> Fut<'t, Vec<String>>
        where
            'a: 't,
        {
            self.call()
        }
        fn get_schema<'a, 'b, 'c, 't>(
            &'a self,
            _: &'b str,
            _: Option<&'c str>,
        ) -> Fut<'t, manta_core::driver::SchemaSummary>
        where
            'a: 't,
            'b: 't,
            'c: 't,
        {
            self.call()
        }
        fn fetch_page<'a, 'b, 't>(
            &'a self,
            _: &'b str,
            _: manta_core::driver::PageRequest,
        ) -> Fut<'t, QueryResult>
        where
            'a: 't,
            'b: 't,
        {
            self.call()
        }
        fn execute_read<'a, 'b, 'c, 't>(
            &'a self,
            _: &'b str,
            _: &'c str,
            _: Option<usize>,
        ) -> Fut<'t, QueryResult>
        where
            'a: 't,
            'b: 't,
            'c: 't,
        {
            self.call()
        }
        fn execute_write<'a, 'b, 'c, 't>(&'a self, _: &'b str, _: &'c str) -> Fut<'t, QueryResult>
        where
            'a: 't,
            'b: 't,
            'c: 't,
        {
            self.call()
        }
        fn apply_edits<'a, 'b, 'c, 'd, 't>(
            &'a self,
            _: &'b str,
            _: &'c str,
            _: &'d [manta_core::driver::CellEdit],
        ) -> Fut<'t, u64>
        where
            'a: 't,
            'b: 't,
            'c: 't,
            'd: 't,
        {
            self.call()
        }
        fn close<'a, 't>(&'a self) -> Fut<'t, ()>
        where
            'a: 't,
        {
            self.call()
        }
    }

    #[tokio::test]
    async fn redis_session_commands_never_reach_the_driver() {
        let driver = Untouched(Default::default());
        let run = |access| run_query(&driver, EngineKind::Redis, access, "db0", "SELECT 3");
        let err = run(AccessMode::ApprovalRequired).await.unwrap_err();
        assert!(
            matches!(&err, MantaError::SessionSwitchBlocked(m) if m.ends_with("Use the database CLI tab for this command.")),
            "{err}"
        );
        let err = run(AccessMode::ReadOnly).await.unwrap_err();
        assert!(matches!(err, MantaError::ReadOnlyBlocked(_)), "{err}");
        assert_eq!(driver.0.load(std::sync::atomic::Ordering::SeqCst), 0);
    }
}
