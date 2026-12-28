//! Google BigQuery DDL dialect (backtick-quoted identifiers, Standard SQL types, honest
//! `SchemaCapabilities`: no enforced PKs, auto-increment, indexes, or foreign keys).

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

const NOTE_BIGQUERY_DDL: &str = mark("BigQuery DDL runs immediately (no transactional DDL)");

pub struct BigQueryDdl;

pub(crate) static BIGQUERY_DDL: BigQueryDdl = BigQueryDdl;

const TYPE_PRESETS: &[&str] = &[
    "INT64",
    "FLOAT64",
    "NUMERIC",
    "BIGNUMERIC",
    "BOOL",
    "STRING",
    "BYTES",
    "DATE",
    "DATETIME",
    "TIME",
    "TIMESTAMP",
    "JSON",
    "GEOGRAPHY",
    "ARRAY<STRING>",
];

impl DdlDialect for BigQueryDdl {
    fn sync_group(&self) -> Option<DdlSyncGroup> {
        None
    }

    fn schema_capabilities(&self, _is_create: bool) -> SchemaCapabilities {
        SchemaCapabilities {
            can_add_column: true,
            can_rename_column: true,
            can_drop_column: true,
            can_alter_column_def: true,
            can_edit_pk: false,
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
        tr(NOTE_BIGQUERY_DDL)
    }

    fn default_pk_type(&self) -> &'static str {
        "INT64"
    }

    fn normalize_type(&self, raw: &str) -> String {
        let cleaned = collapse_type_whitespace(raw);
        match cleaned.as_str() {
            "int" | "integer" | "bigint" | "smallint" | "tinyint" => "int64".to_string(),
            "float" | "double" | "float8" | "double precision" => "float64".to_string(),
            "boolean" => "bool".to_string(),
            "varchar" | "text" => "string".to_string(),
            "decimal" => "numeric".to_string(),
            "varbinary" | "bytea" | "blob" => "bytes".to_string(),
            _ => cleaned,
        }
    }

    fn is_integer_type(&self, data_type: &str) -> bool {
        matches!(
            data_type.trim().to_ascii_lowercase().as_str(),
            "int64" | "integer" | "int" | "bigint" | "smallint" | "tinyint"
        )
    }

    fn alter_fk_locked_reason(&self) -> Option<&'static str> {
        Some(tr("BigQuery does not enforce foreign key constraints"))
    }

    fn alter_fk_unsupported_reason(&self) -> Option<&'static str> {
        Some(tr("BigQuery does not enforce foreign key constraints"))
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

        // 4. ALTER COLUMN ... SET DATA TYPE / DROP NOT NULL.
        for col in state.columns.iter().filter(|c| !c.dropped) {
            let Some(orig) = &col.original else {
                continue;
            };
            let col_q = quote_ident(engine, col.name.trim());
            let new_ty = col.data_type.trim();
            if !new_ty.is_empty() && self.normalize_type(new_ty) != self.normalize_type(&orig.data_type) {
                statements.push(format!(
                    "ALTER TABLE {table_sql} ALTER COLUMN {col_q} SET DATA TYPE {new_ty};"
                ));
            }
            if col.nullable && !orig.nullable {
                statements.push(format!(
                    "ALTER TABLE {table_sql} ALTER COLUMN {col_q} DROP NOT NULL;"
                ));
            }
        }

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
    fn bigquery_create_and_alter_ddl_classify_as_ddl() {
        let mut create = SchemaEditorState::new_create(EngineKind::BigQuery, None);
        create.set_table_name("events");
        create.columns = vec![
            ColumnDraft {
                id: 1,
                original: None,
                name: "id".into(),
                data_type: "INT64".into(),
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
                name: "payload".into(),
                data_type: "JSON".into(),
                nullable: true,
                default_value: None,
                is_primary_key: false,
                is_auto_generated: false,
                is_generated: false,
                on_update_expr: None,
                dropped: false,
            },
        ];
        let stmts = BIGQUERY_DDL.build_create_table(&create, None);
        assert_eq!(stmts.len(), 1);
        assert!(stmts[0].contains("CREATE TABLE `events`"));
        assert!(stmts[0].contains("`id` INT64 NOT NULL"));
        assert!(!stmts[0].contains("PRIMARY KEY"));
        assert_eq!(
            QueryClassifier::classify(EngineKind::BigQuery, &stmts[0]).kind,
            StatementKind::Ddl
        );

        let orig = ObjectSchema {
            name: "events".into(),
            schema: None,
            kind: "table".into(),
            columns: vec![
                ColumnInfo {
                    name: "old_col".into(),
                    data_type: "INT64".into(),
                    nullable: false,
                    ..Default::default()
                },
                ColumnInfo {
                    name: "legacy".into(),
                    data_type: "STRING".into(),
                    nullable: true,
                    ..Default::default()
                },
            ],
            indexes: Vec::new(),
            foreign_keys: Vec::new(),
        };
        let mut alter = SchemaEditorState::new_alter(EngineKind::BigQuery, orig);
        alter.columns[0].name = "new_col".into();
        alter.columns[0].data_type = "FLOAT64".into();
        alter.columns[0].nullable = true;
        alter.columns[1].dropped = true;
        let added = alter.add_column();
        alter.update_column_name(added, "legacy");
        alter.update_column_type(added, "BYTES");

        let alter_stmts = BIGQUERY_DDL.build_alter_table(&alter);
        assert_eq!(alter_stmts[0], "ALTER TABLE `events` DROP COLUMN `legacy`;");
        assert_eq!(alter_stmts[1], "ALTER TABLE `events` ADD COLUMN `legacy` BYTES;");
        for s in &alter_stmts {
            assert_eq!(
                QueryClassifier::classify(EngineKind::BigQuery, s).kind,
                StatementKind::Ddl,
                "{s}"
            );
        }
    }

    #[test]
    fn bigquery_alter_normalizes_equivalent_type_spellings() {
        let orig = ObjectSchema {
            name: "items".into(),
            schema: None,
            kind: "table".into(),
            columns: vec![ColumnInfo {
                name: "count".into(),
                data_type: "INT64".into(),
                nullable: true,
                ..Default::default()
            }],
            indexes: Vec::new(),
            foreign_keys: Vec::new(),
        };
        let mut alter = SchemaEditorState::new_alter(EngineKind::BigQuery, orig);
        alter.columns[0].data_type = "INT".into();
        assert!(
            BIGQUERY_DDL.build_alter_table(&alter).is_empty(),
            "equivalent INT vs INT64 must not emit SET DATA TYPE"
        );
    }
}
