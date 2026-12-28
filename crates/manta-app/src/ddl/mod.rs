//! Domain dialect trait and exhaustive 3-state registration for SQL Table DDL,
//! schema editing (`schema_edit`), and schema comparison/sync (`compare`).

pub mod athena;
pub mod bigquery;
pub mod clickhouse;
pub mod databricks;
pub mod duckdb;
pub mod mysql;
pub mod olap_mysql;
pub mod postgres;
pub mod questdb;
pub mod redshift;
pub mod snowflake;
pub mod sqlite;
pub mod trino;

use crate::i18n::{mark, tr};
use crate::trf;
use manta_core::connection::EngineKind;
use manta_core::engine_spec::{DdlSyncGroup, DialectSupport};
use manta_drivers::sql_util::{quote_ident, quote_qualified};

use crate::compare::schema_diff::{DdlObjectKind, SchemaDiff};
use crate::compare::schema_sql::{
    CompiledSyncScript, compile_schema_sync_with, cross_engine_readonly_script,
};
use crate::grid::split_object_ref;
use crate::schema_edit::{
    ColumnDraft, FkAction, ForeignKeyDraft, IndexDraft, SchemaCapabilities, SchemaEditorState,
    names_equal, trimmed_non_empty,
};

pub(crate) const NOTE_TRANSACTIONAL: &str = mark("Runs atomically in one transaction");

/// Engine-specific SQL DDL syntax, schema-editing capabilities, type normalization, and
/// schema synchronization rules.
pub trait DdlDialect: Send + Sync {
    /// Sync compatibility group; `None` when cross-table schema sync is not supported.
    fn sync_group(&self) -> Option<DdlSyncGroup>;

    /// Editing capabilities in Create or Alter mode.
    fn schema_capabilities(&self, is_create: bool) -> SchemaCapabilities;

    /// Curated common SQL column types for the Structure Editor type-picker popover.
    fn type_presets(&self) -> &'static [&'static str];

    /// Whether multi-statement DDL runs atomically in a transaction (`BEGIN; ... COMMIT;`).
    fn transactional_ddl(&self) -> bool;

    /// Explanatory execution note for the Structure Editor (`schema_edit`).
    fn ddl_note(&self) -> &'static str;

    /// Explanatory execution note for Schema Sync (`compare`).
    fn sync_note(&self) -> &'static str {
        self.ddl_note()
    }

    /// Normalizes a column SQL data type string to avoid false diffs across dialect aliases.
    fn normalize_type(&self, raw: &str) -> String {
        collapse_type_whitespace(raw)
    }

    /// Compiles `CREATE TABLE` (plus secondary indexes) statements for `state`.
    fn build_create_table(
        &self,
        state: &SchemaEditorState,
        fallback_name: Option<&str>,
    ) -> Vec<String>;

    /// Compiles `ALTER TABLE` / `DROP INDEX` / `CREATE INDEX` statements for `state`.
    fn build_alter_table(&self, state: &SchemaEditorState) -> Vec<String>;

    /// Compiles a checked [`SchemaDiff`] into a 5-phase FK-ordered sync script.
    fn compile_schema_sync(
        &self,
        diff: &SchemaDiff,
        target_schema: Option<&str>,
    ) -> CompiledSyncScript;

    /// Default data type for the pre-seeded `id` primary key column in Create Table mode.
    fn default_pk_type(&self) -> &'static str {
        "bigint"
    }

    /// Returns `true` if `data_type` is an integer type eligible for auto-increment.
    fn is_integer_type(&self, _data_type: &str) -> bool {
        false
    }

    /// Returns `true` when unchecking primary key on a column must clear `is_auto_generated`.
    fn clears_auto_when_pk_unchecked(&self) -> bool {
        false
    }

    /// Returns `None` when auto-increment is valid for `(is_pk, pk_count, data_type)`, or the
    /// reason it is locked/disallowed.
    fn auto_increment_lock_reason(
        &self,
        _is_pk: bool,
        _pk_count: usize,
        data_type: &str,
    ) -> Option<&'static str> {
        if !self.schema_capabilities(true).can_edit_auto {
            Some(tr("Auto-increment is not supported for this engine"))
        } else if self.is_integer_type(data_type) {
            None
        } else {
            Some(tr("Auto-increment requires an integer column type"))
        }
    }

    /// Returns `true` for engine-managed immutable indexes (e.g. SQLite `sqlite_autoindex_*`).
    fn is_engine_managed_index(&self, _name: &str) -> bool {
        false
    }

    /// Returns `Some(reason)` when adding a `NOT NULL` column without a `DEFAULT` is disallowed.
    fn add_not_null_without_default_reason(&self) -> Option<&'static str> {
        None
    }

    /// Optional banner text shown in Structure Editor Alter mode for partial-ALTER engines.
    fn alter_limitation_banner(&self) -> Option<&'static str> {
        None
    }

    /// Optional lock tooltip when existing column definitions cannot be altered natively.
    fn alter_column_def_locked_reason(&self) -> Option<&'static str> {
        None
    }

    /// Optional reason why `ALTER COLUMN` diffs are unsupported in Schema Sync.
    fn alter_column_def_unsupported_reason(&self) -> Option<&'static str> {
        None
    }

    /// Optional lock tooltip when foreign keys cannot be altered via `ALTER TABLE`.
    fn alter_fk_locked_reason(&self) -> Option<&'static str> {
        None
    }

    /// Optional reason why foreign key diffs are unsupported in Schema Sync.
    fn alter_fk_unsupported_reason(&self) -> Option<&'static str> {
        None
    }

    /// Whether `CREATE OR REPLACE VIEW` is supported when updating an existing view.
    fn supports_create_or_replace_view(&self) -> bool {
        true
    }

    /// Whether `CREATE OR REPLACE FUNCTION/PROCEDURE` is supported when updating a routine.
    fn supports_create_or_replace_routine(&self) -> bool {
        false
    }

    /// Builds a `DROP TRIGGER IF EXISTS ...;` statement for schema sync.
    fn build_drop_trigger_sql(
        &self,
        engine: EngineKind,
        schema: Option<&str>,
        name: &str,
        _table: Option<&str>,
    ) -> String {
        format!(
            "DROP TRIGGER IF EXISTS {};",
            quote_qualified(engine, schema, name)
        )
    }

    /// Builds a `DROP FUNCTION/PROCEDURE IF EXISTS ...;` statement for schema sync.
    fn build_drop_routine_sql(
        &self,
        engine: EngineKind,
        kind: DdlObjectKind,
        schema: Option<&str>,
        display_name: &str,
    ) -> String {
        let bare = display_name.split('(').next().unwrap_or(display_name);
        format!(
            "DROP {} IF EXISTS {};",
            kind.sql_keyword(),
            quote_qualified(engine, schema, bare)
        )
    }

    /// Builds an `ALTER TABLE ... DROP ...;` statement for a foreign key constraint.
    fn build_drop_fk_sql(
        &self,
        _engine: EngineKind,
        _table_sql: &str,
        table_name: &str,
        fk_name: &str,
    ) -> Result<String, String> {
        Err(trf!("{table}: Dropping foreign key \"{name}\" is not supported on this engine.", table = table_name, name = fk_name))
    }

    /// Builds an `ALTER TABLE ... ADD ...;` statement for a foreign key constraint.
    fn build_add_fk_sql(
        &self,
        table_sql: &str,
        table_name: &str,
        clause: &str,
    ) -> Result<String, String> {
        if self.schema_capabilities(false).can_alter_foreign_keys {
            Ok(format!("ALTER TABLE {table_sql} ADD {clause};"))
        } else {
            Err(trf!("{table}: Adding foreign key via ALTER TABLE is not supported on this engine.", table = table_name))
        }
    }
}

/// Resolves the [`DdlDialect`] implementation or explicit gap state for `engine`.
pub fn ddl_dialect(engine: EngineKind) -> DialectSupport<dyn DdlDialect> {
    match engine {
        EngineKind::Postgres => DialectSupport::Supported(&postgres::POSTGRES_DDL),
        EngineKind::MySql | EngineKind::MariaDb => DialectSupport::Supported(&mysql::MYSQL_DDL),
        EngineKind::Sqlite => DialectSupport::Supported(&sqlite::SQLITE_DDL),
        EngineKind::DuckDb => DialectSupport::Supported(&duckdb::DUCKDB_DDL),
        EngineKind::MsSql => DialectSupport::Todo("MSSQL table DDL editor and schema sync"),
        EngineKind::ClickHouse => DialectSupport::Supported(&clickhouse::CLICKHOUSE_DDL),
        EngineKind::Redshift => DialectSupport::Supported(&redshift::REDSHIFT_DDL),
        EngineKind::Doris | EngineKind::StarRocks => {
            DialectSupport::Supported(&olap_mysql::OLAP_MYSQL_DDL)
        }
        EngineKind::QuestDb => DialectSupport::Supported(&questdb::QUESTDB_DDL),
        EngineKind::Trino | EngineKind::Presto => DialectSupport::Supported(&trino::TRINO_DDL),
        EngineKind::Druid => DialectSupport::NotApplicable(
            "Apache Druid manages datasource schemas via ingestion specs rather than SQL DDL",
        ),
        EngineKind::Pinot => DialectSupport::NotApplicable(
            "Apache Pinot manages table schemas via controller JSON configs rather than SQL DDL",
        ),
        EngineKind::Snowflake => DialectSupport::Supported(&snowflake::SNOWFLAKE_DDL),
        EngineKind::BigQuery => DialectSupport::Supported(&bigquery::BIGQUERY_DDL),
        EngineKind::Databricks => DialectSupport::Supported(&databricks::DATABRICKS_DDL),
        EngineKind::Athena => DialectSupport::Supported(&athena::ATHENA_DDL),
        EngineKind::MongoDb
        | EngineKind::Redis
        | EngineKind::Valkey
        | EngineKind::KeyDb
        | EngineKind::Dragonfly => {
            DialectSupport::NotApplicable("Non-relational engine has no SQL table DDL")
        }
    }
}

pub(crate) enum SecondaryIndexPlacement {
    InlineInCreate,
    SeparateStatements,
    Omit,
}

pub(crate) fn table_ident(engine: EngineKind, schema: Option<&str>, table: &str) -> String {
    let name = table.trim();
    let spec = engine.spec();
    if spec.uses_schema_namespace {
        let resolved = schema
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or(spec.default_schema);
        quote_qualified(engine, resolved, name)
    } else {
        quote_ident(engine, name)
    }
}

pub(crate) fn referenced_table_ident(engine: EngineKind, referenced_table: &str) -> String {
    let trimmed = referenced_table.trim();
    let (schema, name) = split_object_ref(engine, trimmed);
    quote_qualified(engine, schema, name)
}

pub(crate) fn join_idents(engine: EngineKind, cols: &[String]) -> String {
    cols.iter()
        .map(|c| quote_ident(engine, c.trim()))
        .collect::<Vec<_>>()
        .join(", ")
}

pub(crate) fn format_on_update(on_update_expr: Option<&str>) -> Option<String> {
    let expr = trimmed_non_empty(on_update_expr)?;
    if expr.len() >= 10 && expr.as_bytes()[..10].eq_ignore_ascii_case(b"on update ") {
        Some(expr.to_string())
    } else {
        Some(format!("ON UPDATE {expr}"))
    }
}

pub(crate) fn fk_clause(
    engine: EngineKind,
    fk: &ForeignKeyDraft,
    local_cols: &[String],
) -> String {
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

pub(crate) fn create_index_stmt(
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

pub(crate) fn format_add_column_clause(engine: EngineKind, col: &ColumnDraft) -> String {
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

pub(crate) fn push_rename_column_stmts(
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

pub(crate) fn format_default_create_column_line(
    engine: EngineKind,
    col: &ColumnDraft,
) -> String {
    let name_q = quote_ident(engine, col.name.trim());
    let dt = col.data_type.trim();
    let mut line = if dt.is_empty() {
        name_q
    } else {
        format!("{name_q} {dt}")
    };

    if !col.nullable {
        line.push_str(" NOT NULL");
    }

    if let Some(def) = trimmed_non_empty(col.default_value.as_deref()) {
        line.push_str(&format!(" DEFAULT {def}"));
    }

    line
}

pub(crate) fn remap_columns(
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

pub(crate) fn compile_create_table_with<F>(
    dialect: &dyn DdlDialect,
    state: &SchemaEditorState,
    fallback_table: Option<&str>,
    inline_auto_pk_enabled: bool,
    index_placement: SecondaryIndexPlacement,
    format_col: F,
) -> Vec<String>
where
    F: Fn(EngineKind, &ColumnDraft, bool) -> String,
{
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

    let inline_auto_pk = inline_auto_pk_enabled
        && pk_cols.len() == 1
        && active_cols
            .iter()
            .find(|c| names_equal(engine, c.name.trim(), &pk_cols[0]))
            .is_some_and(|c| c.is_auto_generated);

    let mut lines: Vec<String> = active_cols
        .iter()
        .map(|col| {
            format_col(
                engine,
                col,
                inline_auto_pk && names_equal(engine, col.name.trim(), &pk_cols[0]),
            )
        })
        .collect();

    if !pk_cols.is_empty() && !inline_auto_pk {
        lines.push(format!("PRIMARY KEY ({})", join_idents(engine, &pk_cols)));
    }

    let secondary_indexes: Vec<(&IndexDraft, Vec<String>)> = state
        .indexes
        .iter()
        .filter(|idx| {
            !idx.dropped && !idx.is_primary && !dialect.is_engine_managed_index(idx.name.trim())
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

    if matches!(index_placement, SecondaryIndexPlacement::InlineInCreate) {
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

    if matches!(index_placement, SecondaryIndexPlacement::SeparateStatements) {
        for (idx, cols) in &secondary_indexes {
            statements.push(create_index_stmt(engine, &table_sql, idx, cols));
        }
    }

    statements
}

pub(crate) fn compile_dialect_schema_sync(
    dialect: &dyn DdlDialect,
    diff: &SchemaDiff,
    target_schema: Option<&str>,
) -> CompiledSyncScript {
    if dialect.sync_group().is_none()
        || !crate::compare::engines_schema_sync_compatible(diff.source_engine, diff.target_engine)
        || diff.target_engine.spec().sql.and_then(|s| s.ddl_sync_group) != dialect.sync_group()
    {
        return cross_engine_readonly_script();
    }
    compile_schema_sync_with(dialect, diff, diff.target_engine, target_schema)
}

pub(crate) fn collapse_type_whitespace(raw: &str) -> String {
    let mut collapsed = String::with_capacity(raw.len());
    let mut prev_space = false;
    for ch in raw.trim().chars() {
        if ch.is_whitespace() {
            if !prev_space {
                collapsed.push(' ');
                prev_space = true;
            }
        } else {
            collapsed.push(ch.to_ascii_lowercase());
            prev_space = false;
        }
    }
    let mut out = String::with_capacity(collapsed.len());
    let chars: Vec<char> = collapsed.chars().collect();
    for (i, &ch) in chars.iter().enumerate() {
        let prev = i.checked_sub(1).and_then(|j| chars.get(j)).copied();
        let next = chars.get(i + 1).copied();
        if ch == ' ' {
            let drop_for_paren = matches!(next, Some('(' | ')' | ',' | '['))
                || matches!(prev, Some('(' | ','));
            if drop_for_paren {
                continue;
            }
        }
        out.push(ch);
    }
    out
}

pub(crate) fn split_type_args(s: &str) -> (&str, Option<&str>) {
    if let Some(open) = s.find('(')
        && s.ends_with(')')
    {
        return (&s[..open], Some(&s[open..]));
    }
    (s, None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compare::engines_schema_sync_compatible;

    #[test]
    fn ddl_dialect_returns_expected_support_states() {
        for engine in [
            EngineKind::Postgres,
            EngineKind::MySql,
            EngineKind::MariaDb,
            EngineKind::Sqlite,
        ] {
            let dialect = ddl_dialect(engine)
                .as_supported()
                .unwrap_or_else(|| panic!("{engine:?} should be Supported"));
            assert!(
                dialect.sync_group().is_some(),
                "{engine:?} should have a sync group"
            );
        }

        // MySQL and MariaDB share the exact same MySqlDdl dialect singleton.
        let mysql = ddl_dialect(EngineKind::MySql).as_supported().unwrap();
        let mariadb = ddl_dialect(EngineKind::MariaDb).as_supported().unwrap();
        assert!(std::ptr::addr_eq(mysql, mariadb));
        assert_eq!(mysql.sync_group(), Some(DdlSyncGroup::MySql));
        assert_eq!(mariadb.sync_group(), Some(DdlSyncGroup::MySql));
        assert_eq!(mysql.type_presets(), mariadb.type_presets());
        assert_eq!(mysql.normalize_type("int(11)"), "int");
        assert_eq!(
            ddl_dialect(EngineKind::Postgres)
                .as_supported()
                .unwrap()
                .normalize_type("int4"),
            "integer"
        );

        // DuckDB is Supported (create-only) with sync_group() == None.
        let duckdb = ddl_dialect(EngineKind::DuckDb)
            .as_supported()
            .expect("DuckDb should be Supported");
        assert_eq!(duckdb.sync_group(), None);
        assert!(duckdb.schema_capabilities(true).can_add_column);
        assert!(!duckdb.schema_capabilities(true).can_edit_auto);
        assert!(!duckdb.schema_capabilities(false).can_add_column);
        let duck_diff = crate::compare::schema_diff::diff_schemas(
            EngineKind::DuckDb,
            EngineKind::DuckDb,
            &[],
            &[],
            None,
            None,
        );
        assert!(duckdb.compile_schema_sync(&duck_diff, None).is_empty());

        // ClickHouse is Supported (create + alter) with sync_group() == None.
        let clickhouse = ddl_dialect(EngineKind::ClickHouse)
            .as_supported()
            .expect("ClickHouse should be Supported");
        assert_eq!(clickhouse.sync_group(), None);
        assert!(clickhouse.schema_capabilities(true).can_edit_pk);
        assert!(!clickhouse.schema_capabilities(true).can_edit_auto);
        assert!(!clickhouse.schema_capabilities(true).can_alter_indexes);
        assert!(!clickhouse.schema_capabilities(true).can_alter_foreign_keys);
        assert!(clickhouse.schema_capabilities(false).can_alter_column_def);

        // Basic table ops remain available on ClickHouse and MsSql via SqlSyntaxSpec.
        assert_eq!(
            crate::schema_edit::build_rename_table_sql(EngineKind::ClickHouse, "events", "ev2"),
            "ALTER TABLE `events` RENAME TO `ev2`;"
        );
        assert_eq!(
            crate::schema_edit::build_drop_table_sql(EngineKind::MsSql, "dbo.orders"),
            "DROP TABLE [dbo].[orders];"
        );
        assert_eq!(
            crate::schema_edit::build_truncate_table_sql(EngineKind::ClickHouse, "events"),
            "TRUNCATE TABLE `events`;"
        );

        // Wave 1 OLAP DDL dialects are Supported with sync_group() == None.
        let redshift = ddl_dialect(EngineKind::Redshift)
            .as_supported()
            .expect("Redshift should be Supported");
        assert_eq!(redshift.sync_group(), None);
        assert!(redshift.transactional_ddl());
        assert!(!redshift.schema_capabilities(true).can_alter_foreign_keys);
        assert!(!redshift.schema_capabilities(true).can_alter_indexes);

        let doris = ddl_dialect(EngineKind::Doris)
            .as_supported()
            .expect("Doris should be Supported");
        let starrocks = ddl_dialect(EngineKind::StarRocks)
            .as_supported()
            .expect("StarRocks should be Supported");
        assert!(std::ptr::addr_eq(doris, starrocks));
        assert_eq!(doris.sync_group(), None);
        assert!(!doris.transactional_ddl());

        let questdb = ddl_dialect(EngineKind::QuestDb)
            .as_supported()
            .expect("QuestDb should be Supported");
        assert_eq!(questdb.sync_group(), None);
        assert!(!questdb.transactional_ddl());
        assert!(!questdb.schema_capabilities(false).can_alter_column_def);

        let trino = ddl_dialect(EngineKind::Trino)
            .as_supported()
            .expect("Trino should be Supported");
        let presto = ddl_dialect(EngineKind::Presto)
            .as_supported()
            .expect("Presto should be Supported");
        assert!(std::ptr::addr_eq(trino, presto));
        assert_eq!(trino.sync_group(), None);
        assert!(!trino.transactional_ddl());
        assert!(!trino.schema_capabilities(true).can_edit_pk);
        assert!(!trino.schema_capabilities(true).can_edit_auto);
        assert!(!trino.schema_capabilities(true).can_alter_indexes);
        assert!(!trino.schema_capabilities(true).can_alter_foreign_keys);
        assert!(!trino.schema_capabilities(false).can_alter_column_def);

        for engine in [EngineKind::Druid, EngineKind::Pinot] {
            assert!(
                matches!(ddl_dialect(engine), DialectSupport::NotApplicable(_)),
                "{engine:?} should be NotApplicable"
            );
        }

        assert!(
            matches!(ddl_dialect(EngineKind::MsSql), DialectSupport::Todo(_)),
            "MsSql should be Todo"
        );

        for engine in [
            EngineKind::MongoDb,
            EngineKind::Redis,
            EngineKind::Valkey,
            EngineKind::KeyDb,
            EngineKind::Dragonfly,
        ] {
            assert!(
                matches!(ddl_dialect(engine), DialectSupport::NotApplicable(_)),
                "{engine:?} should be NotApplicable"
            );
        }

        for &engine in EngineKind::ALL {
            let spec = engine.spec();
            let support = ddl_dialect(engine);
            assert_eq!(
                support.is_supported(),
                spec.features.supports_ddl_editor,
                "{engine:?} supports_ddl_editor mismatch"
            );
            assert_eq!(
                support.as_supported().and_then(|d| d.sync_group()),
                spec.sql.and_then(|s| s.ddl_sync_group),
                "{engine:?} ddl_sync_group mismatch"
            );
            assert_eq!(
                support
                    .as_supported()
                    .is_some_and(|d| d.sync_group().is_some()),
                spec.features.supports_schema_sync,
                "{engine:?} supports_schema_sync mismatch"
            );
        }
    }

    #[test]
    fn schema_sync_compatibility_uses_ddl_sync_group() {
        assert!(engines_schema_sync_compatible(
            EngineKind::MySql,
            EngineKind::MariaDb
        ));
        assert!(engines_schema_sync_compatible(
            EngineKind::MariaDb,
            EngineKind::MySql
        ));
        assert!(engines_schema_sync_compatible(
            EngineKind::MySql,
            EngineKind::MySql
        ));
        assert!(engines_schema_sync_compatible(
            EngineKind::MariaDb,
            EngineKind::MariaDb
        ));
        assert!(engines_schema_sync_compatible(
            EngineKind::Postgres,
            EngineKind::Postgres
        ));
        assert!(engines_schema_sync_compatible(
            EngineKind::Sqlite,
            EngineKind::Sqlite
        ));

        assert!(!engines_schema_sync_compatible(
            EngineKind::Postgres,
            EngineKind::MySql
        ));
        assert!(!engines_schema_sync_compatible(
            EngineKind::Postgres,
            EngineKind::Sqlite
        ));
        assert!(!engines_schema_sync_compatible(
            EngineKind::MySql,
            EngineKind::Sqlite
        ));
        assert!(!engines_schema_sync_compatible(
            EngineKind::DuckDb,
            EngineKind::DuckDb
        ));
        assert!(!engines_schema_sync_compatible(
            EngineKind::MsSql,
            EngineKind::MsSql
        ));
        assert!(!engines_schema_sync_compatible(
            EngineKind::ClickHouse,
            EngineKind::ClickHouse
        ));
        assert!(!engines_schema_sync_compatible(
            EngineKind::MongoDb,
            EngineKind::MongoDb
        ));
        assert!(!engines_schema_sync_compatible(
            EngineKind::Redis,
            EngineKind::Redis
        ));
    }

    #[test]
    fn wave1_default_create_states_validate_and_compile_cleanly() {
        for engine in [
            EngineKind::Redshift,
            EngineKind::Doris,
            EngineKind::StarRocks,
            EngineKind::QuestDb,
            EngineKind::Trino,
            EngineKind::Presto,
        ] {
            let mut state = SchemaEditorState::new_create(engine, None);
            state.set_table_name("events");
            let compiled = crate::schema_edit::ddl::build_ddl(&state)
                .unwrap_or_else(|issues| panic!("{engine:?} validation failed: {issues:?}"));
            assert_eq!(compiled.statements.len(), 1, "{engine:?}: {compiled:?}");
            assert!(!compiled.sql.trim().is_empty(), "{engine:?}");
        }
    }
}
