//! Pure-Rust dialect DDL compiler for PostgreSQL, MySQL, MariaDB, and SQLite.
//!
//! All identifiers are escaped through [`manta_drivers::sql_util`] and default
//! expressions are emitted verbatim (trimmed) to guarantee WYSIWYG parity between
//! previewed SQL and executed DDL.

use manta_core::connection::EngineKind;
use manta_core::engine_spec::SqlParserDialectKind;
use manta_drivers::sql_util::{quote_ident, quote_qualified};

use crate::grid::split_object_ref;
use crate::schema_edit::{
    ChangeSummary, ColumnDraft, EditorMode, FkAction, ForeignKeyDraft, IndexDraft,
    SchemaEditorState, ValidationIssue, names_equal, trimmed_non_empty, validate,
};

const NOTE_TRANSACTIONAL: &str = "Runs atomically in one transaction";
const NOTE_MYSQL_IMPLICIT: &str =
    "Combined into one ALTER TABLE statement (MySQL DDL commits implicitly)";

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
    let statements = match &state.mode {
        EditorMode::Create { .. } => compile_create_statements(state, None),
        EditorMode::Alter { .. } => compile_alter_statements(state),
    };

    Ok(wrap_compiled(state.engine, statements, summary))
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

    compile_create_statements(state, Some("new_table")).join("\n")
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
            | SqlParserDialectKind::Sqlite
            | SqlParserDialectKind::MsSql
            | SqlParserDialectKind::ClickHouse
            | SqlParserDialectKind::DuckDb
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
    engine: EngineKind,
    statements: Vec<String>,
    summary: ChangeSummary,
) -> CompiledDdl {
    let transactional =
        !statements.is_empty() && matches!(engine, EngineKind::Postgres | EngineKind::Sqlite);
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
        note: dialect_note(engine),
    }
}

fn dialect_note(engine: EngineKind) -> &'static str {
    match engine {
        EngineKind::Postgres | EngineKind::Sqlite => NOTE_TRANSACTIONAL,
        EngineKind::MySql | EngineKind::MariaDb => NOTE_MYSQL_IMPLICIT,
        _ => "",
    }
}

fn is_supported_sql_engine(engine: EngineKind) -> bool {
    matches!(
        engine,
        EngineKind::Postgres
            | EngineKind::MySql
            | EngineKind::MariaDb
            | EngineKind::Sqlite
            | EngineKind::DuckDb
    )
}

fn pg_schema_name(schema: Option<&str>) -> &str {
    schema
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("public")
}

fn table_ident(engine: EngineKind, schema: Option<&str>, table: &str) -> String {
    let name = table.trim();
    match engine {
        EngineKind::Postgres => quote_qualified(engine, Some(pg_schema_name(schema)), name),
        _ => quote_ident(engine, name),
    }
}

fn referenced_table_ident(engine: EngineKind, referenced_table: &str) -> String {
    let trimmed = referenced_table.trim();
    match engine {
        EngineKind::Postgres => {
            let (schema, name) = split_object_ref(engine, trimmed);
            quote_qualified(engine, schema, name)
        }
        _ => quote_ident(engine, trimmed),
    }
}

fn join_idents(engine: EngineKind, cols: &[String]) -> String {
    cols.iter()
        .map(|c| quote_ident(engine, c.trim()))
        .collect::<Vec<_>>()
        .join(", ")
}

fn is_pg_serial_type(data_type: &str) -> bool {
    let base = data_type
        .trim()
        .split(['(', ' '])
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    matches!(
        base.as_str(),
        "serial" | "bigserial" | "smallserial" | "serial2" | "serial4" | "serial8"
    )
}

fn is_sqlite_autoindex(name: &str) -> bool {
    let bytes = name.as_bytes();
    bytes.len() >= 17 && bytes[..17].eq_ignore_ascii_case(b"sqlite_autoindex_")
}

fn format_on_update(on_update_expr: Option<&str>) -> Option<String> {
    let expr = trimmed_non_empty(on_update_expr)?;
    if expr.len() >= 10 && expr.as_bytes()[..10].eq_ignore_ascii_case(b"on update ") {
        Some(expr.to_string())
    } else {
        Some(format!("ON UPDATE {expr}"))
    }
}

fn fk_clause(engine: EngineKind, fk: &ForeignKeyDraft, local_cols: &[String]) -> String {
    let constraint = trimmed_non_empty(Some(&fk.name))
        .map(|n| format!("CONSTRAINT {} ", quote_ident(engine, n)))
        .unwrap_or_default();
    let referenced = referenced_table_ident(engine, &fk.referenced_table);
    let mut clause = format!(
        "{constraint}FOREIGN KEY ({}) REFERENCES {referenced} ({})",
        join_idents(engine, local_cols),
        join_idents(engine, &fk.referenced_columns)
    );
    if fk.on_delete != FkAction::NoAction {
        clause.push_str(&format!(" ON DELETE {}", fk.on_delete.as_sql()));
    }
    if fk.on_update != FkAction::NoAction {
        clause.push_str(&format!(" ON UPDATE {}", fk.on_update.as_sql()));
    }
    clause
}

fn create_index_stmt(
    engine: EngineKind,
    table_sql: &str,
    idx: &IndexDraft,
    cols: &[String],
) -> String {
    format!(
        "CREATE {}INDEX {} ON {table_sql} ({});",
        if idx.is_unique { "UNIQUE " } else { "" },
        quote_ident(engine, idx.name.trim()),
        join_idents(engine, cols)
    )
}

fn remap_columns(
    engine: EngineKind,
    renames: &[(&str, &str)],
    active_cols: &[&ColumnDraft],
    cols: &[String],
) -> Vec<String> {
    cols.iter()
        .filter_map(|c| {
            let trimmed = c.trim();
            let mapped = renames
                .iter()
                .find(|(old, _)| names_equal(engine, old, trimmed))
                .map(|(_, new_name)| *new_name)
                .unwrap_or(trimmed);
            active_cols
                .iter()
                .find(|col| names_equal(engine, col.name.trim(), mapped))
                .map(|col| col.name.trim().to_string())
        })
        .collect()
}

fn compile_create_statements(
    state: &SchemaEditorState,
    fallback_table: Option<&str>,
) -> Vec<String> {
    if !is_supported_sql_engine(state.engine) {
        return Vec::new();
    }

    let engine = state.engine;
    let raw_table = state.table_name().trim();
    let table_name = if raw_table.is_empty() {
        fallback_table.unwrap_or("")
    } else {
        raw_table
    };
    let table_sql = table_ident(engine, state.schema_name(), table_name);

    let active_cols: Vec<&ColumnDraft> = state.columns.iter().filter(|c| !c.dropped).collect();
    let renames: Vec<(&str, &str)> = active_cols
        .iter()
        .filter_map(|c| {
            c.original.as_ref().and_then(|orig| {
                let new_name = c.name.trim();
                (orig.name.trim() != new_name).then_some((orig.name.trim(), new_name))
            })
        })
        .collect();

    let primary_idx = state.indexes.iter().find(|i| !i.dropped && i.is_primary);
    let pk_cols: Vec<String> = match primary_idx {
        Some(idx) => remap_columns(engine, &renames, &active_cols, &idx.columns),
        None => active_cols
            .iter()
            .filter(|c| c.is_primary_key)
            .map(|c| c.name.trim().to_string())
            .collect(),
    };

    let inline_sqlite_auto_pk = engine == EngineKind::Sqlite
        && pk_cols.len() == 1
        && active_cols
            .iter()
            .find(|c| names_equal(engine, c.name.trim(), &pk_cols[0]))
            .is_some_and(|c| c.is_auto_generated);

    let mut lines: Vec<String> = active_cols
        .iter()
        .map(|col| {
            format_create_column_line(
                engine,
                col,
                inline_sqlite_auto_pk && names_equal(engine, col.name.trim(), &pk_cols[0]),
            )
        })
        .collect();

    if !pk_cols.is_empty() && !inline_sqlite_auto_pk {
        lines.push(format!("PRIMARY KEY ({})", join_idents(engine, &pk_cols)));
    }

    let secondary_indexes: Vec<(&IndexDraft, Vec<String>)> = state
        .indexes
        .iter()
        .filter(|idx| {
            !idx.dropped
                && !idx.is_primary
                && !(engine == EngineKind::Sqlite && is_sqlite_autoindex(idx.name.trim()))
        })
        .filter_map(|idx| {
            let cols = if idx.original.is_some() {
                remap_columns(engine, &renames, &active_cols, &idx.columns)
            } else {
                idx.columns
                    .iter()
                    .map(|c| c.trim().to_string())
                    .filter(|c| !c.is_empty())
                    .collect()
            };
            (!idx.name.trim().is_empty() && !cols.is_empty()).then_some((idx, cols))
        })
        .collect();

    if matches!(engine, EngineKind::MySql | EngineKind::MariaDb) {
        for (idx, cols) in &secondary_indexes {
            lines.push(format!(
                "{}INDEX {} ({})",
                if idx.is_unique { "UNIQUE " } else { "" },
                quote_ident(engine, idx.name.trim()),
                join_idents(engine, cols)
            ));
        }
    }

    for fk in state.foreign_keys.iter().filter(|f| !f.dropped) {
        let local_cols = if fk.original.is_some() {
            remap_columns(engine, &renames, &active_cols, &fk.columns)
        } else {
            fk.columns
                .iter()
                .map(|c| c.trim().to_string())
                .filter(|c| !c.is_empty())
                .collect()
        };
        if fk.referenced_table.trim().is_empty()
            || local_cols.is_empty()
            || fk.referenced_columns.is_empty()
        {
            continue;
        }
        lines.push(fk_clause(engine, fk, &local_cols));
    }

    let create_stmt = format!("CREATE TABLE {table_sql} (\n  {}\n);", lines.join(",\n  "));
    let mut statements = vec![create_stmt];

    if matches!(engine, EngineKind::Postgres | EngineKind::Sqlite) {
        for (idx, cols) in &secondary_indexes {
            statements.push(create_index_stmt(engine, &table_sql, idx, cols));
        }
    }

    statements
}

fn format_create_column_line(
    engine: EngineKind,
    col: &ColumnDraft,
    inline_sqlite_auto_pk: bool,
) -> String {
    let name_q = quote_ident(engine, col.name.trim());
    if inline_sqlite_auto_pk {
        return format!("{name_q} INTEGER PRIMARY KEY AUTOINCREMENT");
    }

    let dt = col.data_type.trim();
    let mut line = if dt.is_empty() {
        name_q
    } else {
        format!("{name_q} {dt}")
    };

    if !col.nullable {
        line.push_str(" NOT NULL");
    }

    match engine {
        EngineKind::Postgres => {
            if col.is_auto_generated && !is_pg_serial_type(dt) {
                line.push_str(" GENERATED BY DEFAULT AS IDENTITY");
            } else if let Some(def) = trimmed_non_empty(col.default_value.as_deref()) {
                line.push_str(&format!(" DEFAULT {def}"));
            }
        }
        EngineKind::MySql | EngineKind::MariaDb => {
            if let Some(def) = trimmed_non_empty(col.default_value.as_deref()) {
                line.push_str(&format!(" DEFAULT {def}"));
            }
            if let Some(on_update) = format_on_update(col.on_update_expr.as_deref()) {
                line.push_str(&format!(" {on_update}"));
            }
            if col.is_auto_generated {
                line.push_str(" AUTO_INCREMENT");
            }
        }
        _ => {
            if let Some(def) = trimmed_non_empty(col.default_value.as_deref()) {
                line.push_str(&format!(" DEFAULT {def}"));
            }
        }
    }

    line
}

fn compile_alter_statements(state: &SchemaEditorState) -> Vec<String> {
    match state.engine {
        EngineKind::Postgres => compile_pg_alter(state),
        EngineKind::MySql | EngineKind::MariaDb => compile_mysql_alter(state),
        EngineKind::Sqlite => compile_sqlite_alter(state),
        _ => Vec::new(),
    }
}

fn format_add_column_clause(engine: EngineKind, col: &ColumnDraft) -> String {
    let mut clause = format!(
        "ADD COLUMN {} {}",
        quote_ident(engine, col.name.trim()),
        col.data_type.trim()
    );
    if !col.nullable {
        clause.push_str(" NOT NULL");
    }
    if let Some(def) = trimmed_non_empty(col.default_value.as_deref()) {
        clause.push_str(&format!(" DEFAULT {def}"));
    }
    clause
}

fn push_rename_column_stmts(
    engine: EngineKind,
    table_sql: &str,
    state: &SchemaEditorState,
    statements: &mut Vec<String>,
) {
    for col in state.columns.iter().filter(|c| !c.dropped) {
        if let Some(orig) = &col.original {
            let old_name = orig.name.trim();
            let new_name = col.name.trim();
            if old_name != new_name {
                statements.push(format!(
                    "ALTER TABLE {table_sql} RENAME COLUMN {} TO {};",
                    quote_ident(engine, old_name),
                    quote_ident(engine, new_name)
                ));
            }
        }
    }
}

fn compile_pg_alter(state: &SchemaEditorState) -> Vec<String> {
    let pg_schema = pg_schema_name(state.schema_name());
    let table_sql = table_ident(
        EngineKind::Postgres,
        state.schema_name(),
        state.table_name(),
    );
    let mut statements = Vec::new();

    // 1. Dropped standalone indexes (constraint-backed UNIQUE indexes go into ALTER TABLE).
    for idx in state
        .indexes
        .iter()
        .filter(|i| i.dropped && i.original.is_some() && !i.is_primary && !i.is_immutable)
    {
        if idx.constraint_name.is_none() {
            let idx_name = idx
                .original
                .as_ref()
                .map(|o| o.name.trim())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| idx.name.trim());
            statements.push(format!(
                "DROP INDEX {};",
                quote_qualified(EngineKind::Postgres, Some(pg_schema), idx_name)
            ));
        }
    }

    // 2. Column renames (PostgreSQL forbids combining RENAME COLUMN with other ALTER actions).
    push_rename_column_stmts(EngineKind::Postgres, &table_sql, state, &mut statements);

    // 3. Combined ALTER TABLE actions (referencing post-rename column names).
    let mut actions: Vec<String> = Vec::new();

    for fk in state
        .foreign_keys
        .iter()
        .filter(|f| f.dropped && f.original.is_some())
    {
        let name = fk
            .original
            .as_ref()
            .and_then(|o| trimmed_non_empty(o.name.as_deref()))
            .or_else(|| trimmed_non_empty(Some(&fk.name)));
        if let Some(name) = name {
            actions.push(format!(
                "DROP CONSTRAINT {}",
                quote_ident(EngineKind::Postgres, name)
            ));
        }
    }

    for idx in state
        .indexes
        .iter()
        .filter(|i| i.dropped && i.original.is_some() && !i.is_primary && !i.is_immutable)
    {
        if let Some(cname) = trimmed_non_empty(idx.constraint_name.as_deref()) {
            actions.push(format!(
                "DROP CONSTRAINT {}",
                quote_ident(EngineKind::Postgres, cname)
            ));
        }
    }

    for col in state.columns.iter().filter(|c| !c.dropped) {
        let Some(orig) = &col.original else {
            continue;
        };
        if col.is_generated {
            continue;
        }
        let col_q = quote_ident(EngineKind::Postgres, col.name.trim());
        let new_type = col.data_type.trim();
        if new_type != orig.data_type.trim() {
            actions.push(format!("ALTER COLUMN {col_q} TYPE {new_type}"));
        }
        if col.nullable != orig.nullable {
            let action = if col.nullable {
                "DROP NOT NULL"
            } else {
                "SET NOT NULL"
            };
            actions.push(format!("ALTER COLUMN {col_q} {action}"));
        }
        let new_def = trimmed_non_empty(col.default_value.as_deref());
        let old_def = trimmed_non_empty(orig.default_value.as_deref());
        if new_def != old_def {
            match new_def {
                Some(def) => actions.push(format!("ALTER COLUMN {col_q} SET DEFAULT {def}")),
                None => actions.push(format!("ALTER COLUMN {col_q} DROP DEFAULT")),
            }
        }
    }

    for col in state
        .columns
        .iter()
        .filter(|c| !c.dropped && c.original.is_none())
    {
        actions.push(format_add_column_clause(EngineKind::Postgres, col));
    }

    for col in state.columns.iter().filter(|c| c.dropped) {
        if let Some(orig) = &col.original {
            actions.push(format!(
                "DROP COLUMN {}",
                quote_ident(EngineKind::Postgres, orig.name.trim())
            ));
        }
    }

    for fk in state
        .foreign_keys
        .iter()
        .filter(|f| !f.dropped && f.original.is_none())
    {
        actions.push(format!(
            "ADD {}",
            fk_clause(EngineKind::Postgres, fk, &fk.columns)
        ));
    }

    if !actions.is_empty() {
        statements.push(format!(
            "ALTER TABLE {table_sql}\n  {};",
            actions.join(",\n  ")
        ));
    }

    // 4. Added indexes.
    for idx in state
        .indexes
        .iter()
        .filter(|i| !i.dropped && i.original.is_none())
    {
        statements.push(create_index_stmt(
            EngineKind::Postgres,
            &table_sql,
            idx,
            &idx.columns,
        ));
    }

    statements
}

fn compile_mysql_alter(state: &SchemaEditorState) -> Vec<String> {
    let engine = state.engine;
    let table_sql = table_ident(engine, state.schema_name(), state.table_name());
    let mut clauses: Vec<String> = Vec::new();

    // 1. DROP FOREIGN KEY
    for fk in state
        .foreign_keys
        .iter()
        .filter(|f| f.dropped && f.original.is_some())
    {
        let name = fk
            .original
            .as_ref()
            .and_then(|o| trimmed_non_empty(o.name.as_deref()))
            .or_else(|| trimmed_non_empty(Some(&fk.name)));
        if let Some(name) = name {
            clauses.push(format!("DROP FOREIGN KEY {}", quote_ident(engine, name)));
        }
    }

    // 2. DROP INDEX
    for idx in state
        .indexes
        .iter()
        .filter(|i| i.dropped && i.original.is_some() && !i.is_primary && !i.is_immutable)
    {
        let name = idx
            .original
            .as_ref()
            .map(|o| o.name.trim())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| idx.name.trim());
        clauses.push(format!("DROP INDEX {}", quote_ident(engine, name)));
    }

    // 3. Column edits (RENAME COLUMN / CHANGE COLUMN / MODIFY COLUMN)
    for col in state.columns.iter().filter(|c| !c.dropped) {
        let Some(orig) = &col.original else {
            continue;
        };
        let old_name = orig.name.trim();
        let new_name = col.name.trim();
        let name_changed = old_name != new_name;
        let def_changed = !col.is_generated
            && (col.data_type.trim() != orig.data_type.trim()
                || col.nullable != orig.nullable
                || trimmed_non_empty(col.default_value.as_deref())
                    != trimmed_non_empty(orig.default_value.as_deref()));

        match (name_changed, def_changed) {
            (true, false) => {
                clauses.push(format!(
                    "RENAME COLUMN {} TO {}",
                    quote_ident(engine, old_name),
                    quote_ident(engine, new_name)
                ));
            }
            (true, true) => {
                clauses.push(format!(
                    "CHANGE COLUMN {} {} {}",
                    quote_ident(engine, old_name),
                    quote_ident(engine, new_name),
                    mysql_full_col_def(col)
                ));
            }
            (false, true) => {
                clauses.push(format!(
                    "MODIFY COLUMN {} {}",
                    quote_ident(engine, new_name),
                    mysql_full_col_def(col)
                ));
            }
            (false, false) => {}
        }
    }

    // 4. ADD COLUMN
    for col in state
        .columns
        .iter()
        .filter(|c| !c.dropped && c.original.is_none())
    {
        clauses.push(format!(
            "ADD COLUMN {} {}",
            quote_ident(engine, col.name.trim()),
            mysql_full_col_def(col)
        ));
    }

    // 5. DROP COLUMN
    for col in state.columns.iter().filter(|c| c.dropped) {
        if let Some(orig) = &col.original {
            clauses.push(format!(
                "DROP COLUMN {}",
                quote_ident(engine, orig.name.trim())
            ));
        }
    }

    // 6. ADD [UNIQUE] INDEX
    for idx in state
        .indexes
        .iter()
        .filter(|i| !i.dropped && i.original.is_none())
    {
        clauses.push(format!(
            "ADD {}INDEX {} ({})",
            if idx.is_unique { "UNIQUE " } else { "" },
            quote_ident(engine, idx.name.trim()),
            join_idents(engine, &idx.columns)
        ));
    }

    // 7. ADD [CONSTRAINT] FOREIGN KEY
    for fk in state
        .foreign_keys
        .iter()
        .filter(|f| !f.dropped && f.original.is_none())
    {
        clauses.push(format!("ADD {}", fk_clause(engine, fk, &fk.columns)));
    }

    if clauses.is_empty() {
        Vec::new()
    } else {
        vec![format!(
            "ALTER TABLE {table_sql}\n  {};",
            clauses.join(",\n  ")
        )]
    }
}

fn mysql_full_col_def(col: &ColumnDraft) -> String {
    let mut def = col.data_type.trim().to_string();
    def.push_str(if col.nullable { " NULL" } else { " NOT NULL" });
    if let Some(default_expr) = trimmed_non_empty(col.default_value.as_deref()) {
        def.push_str(&format!(" DEFAULT {default_expr}"));
    }
    if let Some(on_update) = format_on_update(col.on_update_expr.as_deref()) {
        def.push_str(&format!(" {on_update}"));
    }
    if col.is_auto_generated {
        def.push_str(" AUTO_INCREMENT");
    }
    def
}

fn compile_sqlite_alter(state: &SchemaEditorState) -> Vec<String> {
    let table_sql = table_ident(EngineKind::Sqlite, state.schema_name(), state.table_name());
    let mut statements = Vec::new();

    // 1. DROP INDEX (before DROP COLUMN in case an index references a dropped column).
    for idx in state
        .indexes
        .iter()
        .filter(|i| i.dropped && i.original.is_some() && !i.is_primary && !i.is_immutable)
    {
        let name = idx
            .original
            .as_ref()
            .map(|o| o.name.trim())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| idx.name.trim());
        if !is_sqlite_autoindex(name) {
            statements.push(format!(
                "DROP INDEX {};",
                quote_ident(EngineKind::Sqlite, name)
            ));
        }
    }

    // 2. RENAME COLUMN
    push_rename_column_stmts(EngineKind::Sqlite, &table_sql, state, &mut statements);

    // 3. ADD COLUMN
    for col in state
        .columns
        .iter()
        .filter(|c| !c.dropped && c.original.is_none())
    {
        let clause = format_add_column_clause(EngineKind::Sqlite, col);
        statements.push(format!("ALTER TABLE {table_sql} {clause};"));
    }

    // 4. DROP COLUMN
    for col in state.columns.iter().filter(|c| c.dropped) {
        if let Some(orig) = &col.original {
            statements.push(format!(
                "ALTER TABLE {table_sql} DROP COLUMN {};",
                quote_ident(EngineKind::Sqlite, orig.name.trim())
            ));
        }
    }

    // 5. CREATE [UNIQUE] INDEX
    for idx in state
        .indexes
        .iter()
        .filter(|i| !i.dropped && i.original.is_none())
    {
        statements.push(create_index_stmt(
            EngineKind::Sqlite,
            &table_sql,
            idx,
            &idx.columns,
        ));
    }

    statements
}
