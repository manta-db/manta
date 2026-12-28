//! Snowflake DDL dialect (double-quoted identifiers, `AUTOINCREMENT`, `ALTER COLUMN ... SET DATA TYPE`).

use crate::i18n::{mark, tr};
use manta_core::connection::EngineKind;
use manta_core::engine_spec::DdlSyncGroup;
use manta_drivers::sql_util::quote_ident;

use super::{
    DdlDialect, SecondaryIndexPlacement, collapse_type_whitespace, compile_create_table_with,
    format_add_column_clause, format_default_create_column_line, push_rename_column_stmts,
    split_type_args, table_ident,
};
use crate::compare::schema_diff::SchemaDiff;
use crate::compare::schema_sql::{CompiledSyncScript, cross_engine_readonly_script};
use crate::schema_edit::{ColumnDraft, SchemaCapabilities, SchemaEditorState};

const NOTE_SNOWFLAKE_DDL: &str = mark("Snowflake DDL commits automatically (non-transactional)");

pub struct SnowflakeDdl;

pub(crate) static SNOWFLAKE_DDL: SnowflakeDdl = SnowflakeDdl;

const TYPE_PRESETS: &[&str] = &[
    "NUMBER(38, 0)",
    "NUMBER(18, 2)",
    "BIGINT",
    "INTEGER",
    "FLOAT",
    "DOUBLE",
    "BOOLEAN",
    "VARCHAR",
    "VARCHAR(255)",
    "BINARY",
    "DATE",
    "TIME",
    "TIMESTAMP_NTZ",
    "TIMESTAMP_TZ",
    "TIMESTAMP_LTZ",
    "VARIANT",
    "OBJECT",
    "ARRAY",
];

fn format_snowflake_column_line(engine: EngineKind, col: &ColumnDraft, inline_auto_pk: bool) -> String {
    if inline_auto_pk {
        let dt = col.data_type.trim();
        let ty = if dt.is_empty() { "NUMBER(38, 0)" } else { dt };
        return format!(
            "{} {ty} AUTOINCREMENT PRIMARY KEY",
            quote_ident(engine, col.name.trim())
        );
    }
    let mut line = if col.is_auto_generated {
        let mut without_default = col.clone();
        without_default.default_value = None;
        format_default_create_column_line(engine, &without_default)
    } else {
        format_default_create_column_line(engine, col)
    };
    if col.is_auto_generated {
        line.push_str(" AUTOINCREMENT");
    }
    line
}

impl DdlDialect for SnowflakeDdl {
    fn sync_group(&self) -> Option<DdlSyncGroup> {
        None
    }

    fn schema_capabilities(&self, is_create: bool) -> SchemaCapabilities {
        SchemaCapabilities {
            can_add_column: true,
            can_rename_column: true,
            can_drop_column: true,
            can_alter_column_def: true,
            can_edit_pk: is_create,
            can_edit_auto: is_create,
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
        tr(NOTE_SNOWFLAKE_DDL)
    }

    fn default_pk_type(&self) -> &'static str {
        "NUMBER(38, 0)"
    }

    fn normalize_type(&self, raw: &str) -> String {
        let cleaned = collapse_type_whitespace(raw);
        let (head, args) = split_type_args(&cleaned);
        match head {
            "int" | "integer" | "bigint" | "smallint" | "tinyint" | "byteint" => {
                "number(38,0)".to_string()
            }
            "numeric" | "decimal" => match args {
                Some(a) => format!("number{a}"),
                None => "number(38,0)".to_string(),
            },
            "string" | "text" => "varchar".to_string(),
            "bool" => "boolean".to_string(),
            "float8" | "double precision" => "float".to_string(),
            _ => cleaned,
        }
    }

    fn is_integer_type(&self, data_type: &str) -> bool {
        let base = data_type
            .trim()
            .split(['(', ' '])
            .next()
            .unwrap_or("")
            .to_ascii_lowercase();
        matches!(
            base.as_str(),
            "number" | "integer" | "int" | "bigint" | "smallint" | "tinyint" | "byteint"
        )
    }

    fn build_create_table(
        &self,
        state: &SchemaEditorState,
        fallback_name: Option<&str>,
    ) -> Vec<String> {
        compile_create_table_with(
            self,
            state,
            fallback_name,
            true,
            SecondaryIndexPlacement::Omit,
            format_snowflake_column_line,
        )
    }

    fn build_alter_table(&self, state: &SchemaEditorState) -> Vec<String> {
        let engine = state.engine;
        let table_sql = table_ident(engine, state.schema_name(), state.table_name());
        let mut statements = Vec::new();

        // 1. DROP COLUMN before ADD COLUMN so drop + re-add with the same name works.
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

        // 4. ALTER COLUMN ... SET DATA TYPE / nullability.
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
            if col.nullable != orig.nullable {
                let null_kw = if col.nullable {
                    "DROP NOT NULL"
                } else {
                    "SET NOT NULL"
                };
                statements.push(format!(
                    "ALTER TABLE {table_sql} ALTER COLUMN {col_q} {null_kw};"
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
    use manta_core::driver::{ColumnInfo, ObjectSchema};

    #[test]
    fn snowflake_create_and_alter_ddl_classify_as_ddl() {
        let mut create = SchemaEditorState::new_create(EngineKind::Snowflake, Some("PUBLIC".into()));
        create.set_table_name("events");
        create.columns = vec![
            ColumnDraft {
                id: 1,
                original: None,
                name: "id".into(),
                data_type: "NUMBER(38, 0)".into(),
                nullable: false,
                default_value: None,
                is_primary_key: true,
                is_auto_generated: true,
                is_generated: false,
                on_update_expr: None,
                dropped: false,
            },
            ColumnDraft {
                id: 2,
                original: None,
                name: "payload".into(),
                data_type: "VARIANT".into(),
                nullable: true,
                default_value: None,
                is_primary_key: false,
                is_auto_generated: false,
                is_generated: false,
                on_update_expr: None,
                dropped: false,
            },
        ];
        let stmts = SNOWFLAKE_DDL.build_create_table(&create, None);
        assert_eq!(stmts.len(), 1);
        assert!(stmts[0].contains(r#"CREATE TABLE "PUBLIC"."events""#));
        assert!(stmts[0].contains("AUTOINCREMENT PRIMARY KEY"));
        assert_eq!(
            QueryClassifier::classify(EngineKind::Snowflake, &stmts[0]).kind,
            StatementKind::Ddl
        );

        let orig = ObjectSchema {
            name: "events".into(),
            schema: Some("PUBLIC".into()),
            kind: "table".into(),
            columns: vec![
                ColumnInfo {
                    name: "old_name".into(),
                    data_type: "VARCHAR(50)".into(),
                    nullable: true,
                    ..Default::default()
                },
                ColumnInfo {
                    name: "legacy".into(),
                    data_type: "NUMBER(38,0)".into(),
                    nullable: true,
                    ..Default::default()
                },
            ],
            indexes: Vec::new(),
            foreign_keys: Vec::new(),
        };
        let mut alter = SchemaEditorState::new_alter(EngineKind::Snowflake, orig);
        alter.columns[0].name = "new_name".into();
        alter.columns[0].data_type = "VARCHAR(200)".into();
        alter.columns[1].dropped = true;
        let added = alter.add_column();
        alter.update_column_name(added, "legacy");
        alter.update_column_type(added, "VARIANT");

        let alter_stmts = SNOWFLAKE_DDL.build_alter_table(&alter);
        assert_eq!(
            alter_stmts[0],
            r#"ALTER TABLE "PUBLIC"."events" DROP COLUMN "legacy";"#
        );
        assert_eq!(
            alter_stmts[1],
            r#"ALTER TABLE "PUBLIC"."events" ADD COLUMN "legacy" VARIANT;"#
        );
        for s in &alter_stmts {
            assert_eq!(
                QueryClassifier::classify(EngineKind::Snowflake, s).kind,
                StatementKind::Ddl,
                "{s}"
            );
        }
    }

    #[test]
    fn snowflake_autoincrement_strips_default_and_alter_normalizes_types() {
        let mut create = SchemaEditorState::new_create(EngineKind::Snowflake, Some("PUBLIC".into()));
        create.set_table_name("items");
        create.columns = vec![ColumnDraft {
            id: 1,
            original: None,
            name: "seq".into(),
            data_type: "NUMBER(38, 0)".into(),
            nullable: false,
            default_value: Some("0".into()),
            is_primary_key: false,
            is_auto_generated: true,
            is_generated: false,
            on_update_expr: None,
            dropped: false,
        }];
        let stmts = SNOWFLAKE_DDL.build_create_table(&create, None);
        assert_eq!(stmts.len(), 1);
        assert!(stmts[0].contains("AUTOINCREMENT"), "{}", stmts[0]);
        assert!(!stmts[0].contains("DEFAULT"), "{}", stmts[0]);

        let orig = ObjectSchema {
            name: "items".into(),
            schema: Some("PUBLIC".into()),
            kind: "table".into(),
            columns: vec![ColumnInfo {
                name: "qty".into(),
                data_type: "NUMBER(38,0)".into(),
                nullable: true,
                ..Default::default()
            }],
            indexes: Vec::new(),
            foreign_keys: Vec::new(),
        };
        let mut alter = SchemaEditorState::new_alter(EngineKind::Snowflake, orig);
        alter.columns[0].data_type = "NUMBER(38, 0)".into();
        assert!(
            SNOWFLAKE_DDL.build_alter_table(&alter).is_empty(),
            "equivalent NUMBER(38,0) vs NUMBER(38, 0) must not emit SET DATA TYPE"
        );
    }
}
