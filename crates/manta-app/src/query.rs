//! GPUI-free logic behind the Query editor: running editor text through the shared execution
//! policy, the status line, and schema-aware keyword completion.

use manta_core::connection::{AccessMode, EngineKind};
use manta_core::driver::{DriverAdapter, ObjectSchema, QueryResult};
use manta_core::policy::{ExecutionIntent, check_execution};
use manta_core::{MantaError, Result};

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
    /// `N rows · X ms` (with `· truncated at 1000` when cut off), or `N rows affected · X ms`.
    pub fn summary(&self) -> String {
        let r = &self.result;
        if self.write {
            return format!(
                "{} affected · {} ms",
                plural(r.rows_affected, "row"),
                r.execution_time_ms
            );
        }
        let mut line = format!(
            "{} · {} ms",
            plural(r.rows.len() as u64, "row"),
            r.execution_time_ms
        );
        if r.truncated {
            line.push_str(&format!(" · truncated at {QUERY_ROW_LIMIT}"));
        }
        line
    }
}

fn plural(n: u64, noun: &str) -> String {
    format!("{n} {noun}{}", if n == 1 { "" } else { "s" })
}

/// Runs editor text with the same policy as the agent bridge. A read runs through
/// `execute_read` (capped at [`QUERY_ROW_LIMIT`]); anything else is checked as a mutation and,
/// when the access mode allows it, runs through `execute_write` — the human at the keyboard
/// is the approver. Session switches and read-only rejections come back as errors.
pub async fn run_query(
    driver: &dyn DriverAdapter,
    engine: EngineKind,
    access: AccessMode,
    database: &str,
    sql: &str,
) -> Result<QueryRun> {
    match check_execution(engine, access, ExecutionIntent::Read, sql) {
        Ok(_) => Ok(QueryRun {
            write: false,
            result: driver
                .execute_read(database, sql, Some(QUERY_ROW_LIMIT))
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

#[cfg(test)]
mod tests {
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
    }
}
