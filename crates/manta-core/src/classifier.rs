//! Multi-dialect SQL AST classification for bridge read/write policy enforcement.

use std::ops::ControlFlow;

use serde::{Deserialize, Serialize};
use sqlparser::ast::{Select, Statement, Visit, Visitor};
use sqlparser::dialect::{
    ClickHouseDialect, Dialect, DuckDbDialect, MsSqlDialect, MySqlDialect, PostgreSqlDialect,
    SQLiteDialect,
};
use sqlparser::parser::Parser;

use crate::connection::EngineKind;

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
    /// Parses `input` using `engine`'s SQL dialect and classifies the entire batch conservatively.
    ///
    /// Any parse failure, empty statement batch, non-SQL engine, writable CTE, `SELECT ... INTO`,
    /// mutating `EXPLAIN ANALYZE`, or mixed read/write batch promotes the result away from `Read`.
    pub fn classify(engine: EngineKind, input: &str) -> Classification {
        let Some(dialect) = dialect_for_engine(engine) else {
            return Classification {
                kind: StatementKind::Unknown,
                statement_count: 0,
                reason: format!("{engine:?} does not use the SQL query classifier"),
            };
        };

        let statements = match Parser::parse_sql(dialect.as_ref(), input) {
            Ok(stmts) => stmts,
            Err(err) => {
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

        let mut visitor = AstClassifierVisitor::default();
        let _ = statements.visit(&mut visitor);

        Classification {
            kind: visitor.kind,
            statement_count: statements.len(),
            reason: visitor.reason,
        }
    }
}

fn dialect_for_engine(engine: EngineKind) -> Option<Box<dyn Dialect>> {
    match engine {
        EngineKind::Postgres => Some(Box::new(PostgreSqlDialect {})),
        EngineKind::MySql | EngineKind::MariaDb => Some(Box::new(MySqlDialect {})),
        EngineKind::Sqlite => Some(Box::new(SQLiteDialect {})),
        EngineKind::MsSql => Some(Box::new(MsSqlDialect {})),
        EngineKind::ClickHouse => Some(Box::new(ClickHouseDialect {})),
        EngineKind::DuckDb => Some(Box::new(DuckDbDialect {})),
        EngineKind::MongoDb | EngineKind::Redis => None,
    }
}

struct AstClassifierVisitor {
    kind: StatementKind,
    reason: String,
}

impl Default for AstClassifierVisitor {
    fn default() -> Self {
        Self {
            kind: StatementKind::Read,
            reason: "read-only SQL query".to_string(),
        }
    }
}

impl AstClassifierVisitor {
    fn promote(&mut self, candidate: StatementKind, reason: impl Into<String>) {
        if candidate.rank() > self.kind.rank() {
            self.kind = candidate;
            self.reason = reason.into();
        }
    }
}

impl Visitor for AstClassifierVisitor {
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

    fn pre_visit_statement(&mut self, statement: &Statement) -> ControlFlow<Self::Break> {
        let (kind, reason) = classify_single_statement(statement);
        self.promote(kind, reason);
        ControlFlow::Continue(())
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

    #[test]
    fn non_sql_engines_classify_as_unknown() {
        assert_eq!(
            QueryClassifier::classify(EngineKind::MongoDb, "db.users.find()").kind,
            StatementKind::Unknown
        );
        assert_eq!(
            QueryClassifier::classify(EngineKind::Redis, "GET user:1").kind,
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
}
