//! Pure-Rust dialect DDL compiler delegating table DDL to [`crate::ddl::ddl_dialect`]
//! while keeping basic table operations (`rename`, `truncate`, `drop`) driven by [`SqlSyntaxSpec`].

use manta_core::connection::EngineKind;
use manta_core::engine_spec::SqlParserDialectKind;
use manta_drivers::sql_util::{quote_ident, quote_qualified};

use crate::ddl::{DdlDialect, ddl_dialect, table_ident};
use crate::grid::split_object_ref;
use crate::schema_edit::{ChangeSummary, EditorMode, SchemaEditorState, ValidationIssue, validate};

/// Compiled dialect DDL ready for preview and atomic execution via `DriverAdapter::execute_write`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompiledDdl {
    pub statements: Vec<String>,
    pub sql: String,
    pub transactional: bool,
    pub has_drops: bool,
    pub summary: ChangeSummary,
    pub note: &'static str,
}

/// Validates `state` and compiles dialect-specific Create or Alter DDL statements.
pub fn build_ddl(state: &SchemaEditorState) -> Result<CompiledDdl, Vec<ValidationIssue>> {
    let issues = validate(state);
    if !issues.is_empty() {
        return Err(issues);
    }

    let summary = state.summary();
    let Some(dialect) = ddl_dialect(state.engine).as_supported() else {
        return Ok(CompiledDdl {
            statements: Vec::new(),
            sql: String::new(),
            transactional: false,
            has_drops: summary.has_drops(),
            summary,
            note: "",
        });
    };

    let statements = match &state.mode {
        EditorMode::Create { .. } => dialect.build_create_table(state, None),
        EditorMode::Alter { .. } => dialect.build_alter_table(state),
    };

    Ok(wrap_compiled(dialect, statements, summary))
}

/// Renders a live reconstructed `CREATE TABLE` (plus secondary indexes) reflecting `state`'s
/// current non-dropped columns, indexes, and foreign keys for the `DDL` sub-tab.
pub fn build_live_create_ddl(state: &SchemaEditorState) -> String {
    if let EditorMode::Alter { original } = &state.mode
        && state.is_view()
    {
        let table = table_ident(state.engine, original.schema.as_deref(), &original.name);
        let columns: Vec<&str> = state
            .columns
            .iter()
            .filter(|c| !c.dropped)
            .map(|c| c.name.as_str())
            .collect();
        return format!(
            "-- {} {table}: its definition is not available from metadata.\n-- Columns: {}",
            original.kind,
            columns.join(", ")
        );
    }

    ddl_dialect(state.engine)
        .as_supported()
        .map_or_else(String::new, |d| {
            d.build_create_table(state, Some("new_table")).join("\n")
        })
}

/// Builds a dialect-specific table rename statement without `CASCADE`.
pub fn build_rename_table_sql(engine: EngineKind, object: &str, new_name: &str) -> String {
    let (schema, name) = split_object_ref(engine, object.trim());
    let qualified = quote_qualified(engine, schema, name);
    let new_ident = quote_ident(engine, new_name.trim());
    match engine.spec().sql.map(|s| s.parser_dialect) {
        Some(SqlParserDialectKind::MySql) => {
            format!("RENAME TABLE {qualified} TO {new_ident};")
        }
        Some(
            SqlParserDialectKind::Postgres
            | SqlParserDialectKind::Redshift
            | SqlParserDialectKind::Sqlite
            | SqlParserDialectKind::MsSql
            | SqlParserDialectKind::ClickHouse
            | SqlParserDialectKind::DuckDb
            | SqlParserDialectKind::Trino
            | SqlParserDialectKind::Snowflake
            | SqlParserDialectKind::BigQuery
            | SqlParserDialectKind::Databricks
            | SqlParserDialectKind::Generic,
        )
        | None => format!("ALTER TABLE {qualified} RENAME TO {new_ident};"),
    }
}

/// Builds a dialect-specific table truncate statement (`DELETE FROM` when `supports_truncate == false`).
pub fn build_truncate_table_sql(engine: EngineKind, object: &str) -> String {
    let (schema, name) = split_object_ref(engine, object.trim());
    let qualified = quote_qualified(engine, schema, name);
    if engine.spec().sql.is_some_and(|s| !s.supports_truncate) {
        format!("DELETE FROM {qualified};")
    } else {
        format!("TRUNCATE TABLE {qualified};")
    }
}

/// Builds a dialect-specific `DROP TABLE` statement without `CASCADE`.
pub fn build_drop_table_sql(engine: EngineKind, object: &str) -> String {
    let (schema, name) = split_object_ref(engine, object.trim());
    let qualified = quote_qualified(engine, schema, name);
    format!("DROP TABLE {qualified};")
}

fn wrap_compiled(
    dialect: &dyn DdlDialect,
    statements: Vec<String>,
    summary: ChangeSummary,
) -> CompiledDdl {
    let transactional = !statements.is_empty() && dialect.transactional_ddl();
    let sql = if transactional && statements.len() > 1 {
        format!("BEGIN;\n{}\nCOMMIT;", statements.join("\n"))
    } else {
        statements.join("\n")
    };
    CompiledDdl {
        statements,
        sql,
        transactional,
        has_drops: summary.has_drops(),
        summary,
        note: dialect.ddl_note(),
    }
}
