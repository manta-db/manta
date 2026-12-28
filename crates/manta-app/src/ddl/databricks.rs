//! Databricks SQL (Delta Lake / Unity Catalog) DDL dialect (backtick-quoted identifiers,
//! `CREATE TABLE` omitting `USING DELTA`, and `DROP`/`ADD`/`RENAME COLUMN`).

use crate::i18n::{mark, tr};
use manta_core::engine_spec::DdlSyncGroup;
use manta_drivers::sql_util::quote_ident;

use super::{
    DdlDialect, collapse_type_whitespace, format_add_column_clause,
    format_default_create_column_line, push_rename_column_stmts, table_ident,
};
use crate::compare::schema_diff::SchemaDiff;
use crate::compare::schema_sql::{CompiledSyncScript, cross_engine_readonly_script};
use crate::schema_edit::{ColumnDraft, SchemaCapabilities, SchemaEditorState};

const NOTE_DATABRICKS_DDL: &str = mark("Databricks Delta Lake DDL commits immediately");

pub struct DatabricksDdl;

pub(crate) static DATABRICKS_DDL: DatabricksDdl = DatabricksDdl;

const TYPE_PRESETS: &[&str] = &[
    "BIGINT",
    "INT",
    "SMALLINT",
    "TINYINT",
    "FLOAT",
    "DOUBLE",
    "DECIMAL(18, 2)",
    "BOOLEAN",
    "STRING",
    "BINARY",
    "DATE",
    "TIMESTAMP",
    "TIMESTAMP_NTZ",
    "VARIANT",
    "ARRAY<STRING>",
    "MAP<STRING, STRING>",
];

impl DdlDialect for DatabricksDdl {
    fn sync_group(&self) -> Option<DdlSyncGroup> {
        None
    }

    fn schema_capabilities(&self, is_create: bool) -> SchemaCapabilities {
        SchemaCapabilities {
            can_add_column: true,
            can_rename_column: true,
            can_drop_column: true,
            can_alter_column_def: is_create,
            can_edit_pk: is_create,
            can_edit_auto: false,
            can_alter_indexes: false,
            can_alter_foreign_keys: false,
        }
    }

    fn type_presets(&self) -> &'static [&'static str] {
        TYPE_PRESETS
    }

    fn transactional_ddl(&self) -> bool {
        false
    }

    fn ddl_note(&self) -> &'static str {
        tr(NOTE_DATABRICKS_DDL)
    }

    fn default_pk_type(&self) -> &'static str {
        "BIGINT"
    }

    fn normalize_type(&self, raw: &str) -> String {
        let cleaned = collapse_type_whitespace(raw);
        match cleaned.as_str() {
            "integer" | "int4" => "int".to_string(),
            "int8" | "int64" => "bigint".to_string(),
            "float8" | "double precision" | "float64" => "double".to_string(),
            "bool" => "boolean".to_string(),
            "varchar" | "text" => "string".to_string(),
            _ => cleaned,
        }
    }

    fn is_integer_type(&self, data_type: &str) -> bool {
        matches!(
            data_type.trim().to_ascii_lowercase().as_str(),
            "tinyint" | "smallint" | "int" | "integer" | "bigint"
        )
    }

    fn alter_column_def_locked_reason(&self) -> Option<&'static str> {
        Some(tr("Delta Lake does not allow arbitrary in-place column type changes"))
    }

    fn alter_column_def_unsupported_reason(&self) -> Option<&'static str> {
        Some(tr("Delta Lake does not allow arbitrary in-place column type changes"))
    }

    fn alter_fk_locked_reason(&self) -> Option<&'static str> {
        Some(tr("Databricks foreign key constraints are informational only"))
    }

    fn alter_fk_unsupported_reason(&self) -> Option<&'static str> {
        Some(tr("Databricks foreign key constraints are informational only"))
    }

    fn build_create_table(
        &self,
        state: &SchemaEditorState,
        fallback_name: Option<&str>,
    ) -> Vec<String> {
        let engine = state.engine;
        let raw_table = state.table_name().trim();
        let table_name = if raw_table.is_empty() {
            fallback_name.unwrap_or("")
        } else {
            raw_table
        };
        let table_sql = table_ident(engine, state.schema_name(), table_name);
        let active_cols: Vec<&ColumnDraft> = state.columns.iter().filter(|c| !c.dropped).collect();
        let lines: Vec<String> = active_cols
            .iter()
            .map(|col| format_default_create_column_line(engine, col))
            .collect();
        vec![format!(
            "CREATE TABLE {table_sql} (\n  {}\n);",
            lines.join(",\n  ")
        )]
    }

    fn build_alter_table(&self, state: &SchemaEditorState) -> Vec<String> {
        let engine = state.engine;
        let table_sql = table_ident(engine, state.schema_name(), state.table_name());
        let mut statements = Vec::new();

        // 1. DROP COLUMN before ADD COLUMN.
        for col in state.columns.iter().filter(|c| c.dropped) {
            if let Some(orig) = &col.original {
                statements.push(format!(
                    "ALTER TABLE {table_sql} DROP COLUMN {};",
                    quote_ident(engine, orig.name.trim())
                ));
            }
        }

        // 2. ADD COLUMN.
        for col in state
            .columns
            .iter()
            .filter(|c| !c.dropped && c.original.is_none())
        {
            statements.push(format!(
                "ALTER TABLE {table_sql} {};",
                format_add_column_clause(engine, col)
            ));
        }

        // 3. RENAME COLUMN.
        push_rename_column_stmts(engine, &table_sql, state, &mut statements);

        statements
    }

    fn compile_schema_sync(
        &self,
        _diff: &SchemaDiff,
        _target_schema: Option<&str>,
    ) -> CompiledSyncScript {
        cross_engine_readonly_script()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use manta_core::classifier::{QueryClassifier, StatementKind};
    use manta_core::connection::EngineKind;
    use manta_core::driver::{ColumnInfo, ObjectSchema};

    #[test]
    fn databricks_delta_create_and_alter_ddl_classify_as_ddl() {
        let mut create =
            SchemaEditorState::new_create(EngineKind::Databricks, Some("default".into()));
        create.set_table_name("events");
        create.columns = vec![
            ColumnDraft {
                id: 1,
                original: None,
                name: "id".into(),
                data_type: "BIGINT".into(),
                nullable: false,
                default_value: None,
                is_primary_key: true,
                is_auto_generated: false,
                is_generated: false,
                on_update_expr: None,
                dropped: false,
            },
            ColumnDraft {
                id: 2,
                original: None,
                name: "ts".into(),
                data_type: "TIMESTAMP_NTZ".into(),
                nullable: true,
                default_value: None,
                is_primary_key: false,
                is_auto_generated: false,
                is_generated: false,
                on_update_expr: None,
                dropped: false,
            },
        ];
        let stmts = DATABRICKS_DDL.build_create_table(&create, None);
        assert_eq!(stmts.len(), 1);
        assert!(stmts[0].contains("CREATE TABLE `default`.`events`"));
        assert!(stmts[0].ends_with(");"));
        assert_eq!(
            QueryClassifier::classify(EngineKind::Databricks, &stmts[0]).kind,
            StatementKind::Ddl
        );

        let orig = ObjectSchema {
            name: "events".into(),
            schema: Some("default".into()),
            kind: "table".into(),
            columns: vec![
                ColumnInfo {
                    name: "old_col".into(),
                    data_type: "STRING".into(),
                    nullable: true,
                    ..Default::default()
                },
                ColumnInfo {
                    name: "legacy".into(),
                    data_type: "DOUBLE".into(),
                    nullable: true,
                    ..Default::default()
                },
            ],
            indexes: Vec::new(),
            foreign_keys: Vec::new(),
        };
        let mut alter = SchemaEditorState::new_alter(EngineKind::Databricks, orig);
        alter.columns[0].name = "new_col".into();
        alter.columns[1].dropped = true;
        let added = alter.add_column();
        alter.update_column_name(added, "legacy");
        alter.update_column_type(added, "STRING");

        let alter_stmts = DATABRICKS_DDL.build_alter_table(&alter);
        assert_eq!(
            alter_stmts,
            vec![
                "ALTER TABLE `default`.`events` DROP COLUMN `legacy`;",
                "ALTER TABLE `default`.`events` ADD COLUMN `legacy` STRING;",
                "ALTER TABLE `default`.`events` RENAME COLUMN `old_col` TO `new_col`;",
            ]
        );
        for s in &alter_stmts {
            assert_eq!(
                QueryClassifier::classify(EngineKind::Databricks, s).kind,
                StatementKind::Ddl,
                "{s}"
            );
        }
    }
}
