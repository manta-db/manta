//! Trino and Presto DDL dialect implementation (double-quoted identifiers, schema-qualified
//! `CREATE TABLE` without connector-unsafe constraints, and `ADD`/`DROP`/`RENAME COLUMN`).

use crate::i18n::{mark, tr};
use manta_core::engine_spec::DdlSyncGroup;
use manta_drivers::sql_util::quote_ident;

use super::{
    DdlDialect, collapse_type_whitespace, push_rename_column_stmts, split_type_args, table_ident,
};
use crate::compare::schema_diff::SchemaDiff;
use crate::compare::schema_sql::{CompiledSyncScript, cross_engine_readonly_script};
use crate::schema_edit::{ColumnDraft, SchemaCapabilities, SchemaEditorState};

const NOTE_TRINO_DDL: &str = mark("Trino/Presto DDL commits immediately (connector-dependent)");

pub struct TrinoDdl;

pub(crate) static TRINO_DDL: TrinoDdl = TrinoDdl;

const TYPE_PRESETS: &[&str] = &[
    "VARCHAR",
    "BIGINT",
    "INTEGER",
    "SMALLINT",
    "TINYINT",
    "DOUBLE",
    "REAL",
    "BOOLEAN",
    "DECIMAL(18, 2)",
    "DATE",
    "TIME",
    "TIMESTAMP(3)",
    "TIMESTAMP(3) WITH TIME ZONE",
    "VARBINARY",
    "JSON",
    "UUID",
    "ARRAY(VARCHAR)",
    "MAP(VARCHAR, VARCHAR)",
];

impl DdlDialect for TrinoDdl {
    fn sync_group(&self) -> Option<DdlSyncGroup> {
        None
    }

    fn schema_capabilities(&self, is_create: bool) -> SchemaCapabilities {
        if is_create {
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
        } else {
            SchemaCapabilities {
                can_add_column: true,
                can_rename_column: true,
                can_drop_column: true,
                can_alter_column_def: false,
                can_edit_pk: false,
                can_edit_auto: false,
                can_alter_indexes: false,
                can_alter_foreign_keys: false,
            }
        }
    }

    fn type_presets(&self) -> &'static [&'static str] {
        TYPE_PRESETS
    }

    fn transactional_ddl(&self) -> bool {
        false
    }

    fn ddl_note(&self) -> &'static str {
        tr(NOTE_TRINO_DDL)
    }

    fn default_pk_type(&self) -> &'static str {
        "BIGINT"
    }

    fn normalize_type(&self, raw: &str) -> String {
        let cleaned = collapse_type_whitespace(raw);
        if cleaned.is_empty() {
            return cleaned;
        }
        let (head, args) = split_type_args(&cleaned);
        match head {
            "int" | "int4" => "integer".to_string(),
            "int2" => "smallint".to_string(),
            "int8" => "bigint".to_string(),
            "bool" => "boolean".to_string(),
            "float" | "float4" => "real".to_string(),
            "float8" | "double precision" => "double".to_string(),
            "string" | "text" => "varchar".to_string(),
            "character varying" => match args {
                Some(a) => format!("varchar{a}"),
                None => "varchar".to_string(),
            },
            "numeric" => match args {
                Some(a) => format!("decimal{a}"),
                None => "decimal".to_string(),
            },
            "timestamptz" => "timestamp with time zone".to_string(),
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
            "tinyint" | "smallint" | "int" | "integer" | "bigint"
        )
    }

    fn alter_limitation_banner(&self) -> Option<&'static str> {
        Some(tr("Trino/Presto ALTER TABLE supports ADD COLUMN, DROP COLUMN, and RENAME COLUMN."))
    }

    fn alter_column_def_locked_reason(&self) -> Option<&'static str> {
        Some(tr("Trino/Presto connectors do not uniformly support in-place column definition edits"))
    }

    fn alter_column_def_unsupported_reason(&self) -> Option<&'static str> {
        Some(tr("Trino/Presto does not uniformly support altering column definitions"))
    }

    fn alter_fk_locked_reason(&self) -> Option<&'static str> {
        Some(tr("Trino/Presto does not support foreign key constraints"))
    }

    fn alter_fk_unsupported_reason(&self) -> Option<&'static str> {
        Some(tr("Trino/Presto does not support foreign key constraints"))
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

        // Emit clean connector-portable column lines (no PRIMARY KEY, AUTO_INCREMENT, NOT NULL,
        // INDEX, or FOREIGN KEY clauses that many Trino/Presto connectors reject).
        let active_cols: Vec<&ColumnDraft> = state.columns.iter().filter(|c| !c.dropped).collect();
        let lines: Vec<String> = active_cols
            .iter()
            .map(|col| {
                let name_q = quote_ident(engine, col.name.trim());
                let dt = col.data_type.trim();
                if dt.is_empty() {
                    name_q
                } else {
                    format!("{name_q} {dt}")
                }
            })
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

        // 1. RENAME COLUMN.
        push_rename_column_stmts(engine, &table_sql, state, &mut statements);

        // 2. DROP COLUMN (emitted before ADD COLUMN so drop + re-add with the same name works).
        for col in state.columns.iter().filter(|c| c.dropped) {
            if let Some(orig) = &col.original {
                statements.push(format!(
                    "ALTER TABLE {table_sql} DROP COLUMN {};",
                    quote_ident(engine, orig.name.trim())
                ));
            }
        }

        // 3. ADD COLUMN (nullable-by-default for cross-connector compatibility).
        for col in state
            .columns
            .iter()
            .filter(|c| !c.dropped && c.original.is_none())
        {
            let col_q = quote_ident(engine, col.name.trim());
            let dt = col.data_type.trim();
            if dt.is_empty() {
                statements.push(format!("ALTER TABLE {table_sql} ADD COLUMN {col_q};"));
            } else {
                statements.push(format!("ALTER TABLE {table_sql} ADD COLUMN {col_q} {dt};"));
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
    use crate::schema_edit::ColumnDraft;
    use manta_core::classifier::{QueryClassifier, StatementKind};
    use manta_core::connection::EngineKind;
    use manta_core::driver::{ColumnInfo, ObjectSchema};

    fn col(id: u64, name: &str, data_type: &str) -> ColumnDraft {
        ColumnDraft {
            id,
            original: None,
            name: name.into(),
            data_type: data_type.into(),
            nullable: false,
            default_value: Some("0".into()),
            is_primary_key: id == 1,
            is_auto_generated: id == 1,
            is_generated: false,
            on_update_expr: None,
            dropped: false,
        }
    }

    #[test]
    fn trino_and_presto_create_and_alter_ddl_are_clean_and_classified_as_ddl() {
        for engine in [EngineKind::Trino, EngineKind::Presto] {
            let mut create = SchemaEditorState::new_create(engine, Some("analytics".into()));
            create.set_table_name("events");
            create.columns = vec![
                col(1, "id", "BIGINT"),
                col(2, "payload", "JSON"),
                col(3, "amount", "DECIMAL(18, 2)"),
                col(4, "raw", "VARBINARY"),
            ];
            let stmts = TRINO_DDL.build_create_table(&create, None);
            assert_eq!(stmts.len(), 1);
            let sql = &stmts[0];
            assert!(sql.contains(r#"CREATE TABLE "analytics"."events""#), "{sql}");
            assert!(sql.contains(r#""id" BIGINT"#), "{sql}");
            assert!(sql.contains(r#""payload" JSON"#), "{sql}");
            assert!(sql.contains(r#""amount" DECIMAL(18, 2)"#), "{sql}");
            assert!(sql.contains(r#""raw" VARBINARY"#), "{sql}");
            assert!(!sql.contains("PRIMARY KEY"), "{sql}");
            assert!(!sql.contains("AUTO_INCREMENT"), "{sql}");
            assert!(!sql.contains("NOT NULL"), "{sql}");
            assert!(!sql.contains("DEFAULT"), "{sql}");
            assert_eq!(
                QueryClassifier::classify(engine, sql).kind,
                StatementKind::Ddl,
                "{engine:?}: {sql}"
            );

            // Alter: rename, drop (before add, including same-name replacement), and add.
            let orig = ObjectSchema {
                name: "events".into(),
                schema: Some("analytics".into()),
                kind: "table".into(),
                columns: vec![
                    ColumnInfo {
                        name: "id".into(),
                        data_type: "bigint".into(),
                        nullable: true,
                        ..Default::default()
                    },
                    ColumnInfo {
                        name: "old_label".into(),
                        data_type: "varchar".into(),
                        nullable: true,
                        ..Default::default()
                    },
                    ColumnInfo {
                        name: "legacy".into(),
                        data_type: "double".into(),
                        nullable: true,
                        ..Default::default()
                    },
                ],
                indexes: Vec::new(),
                foreign_keys: Vec::new(),
            };
            let mut alter = SchemaEditorState::new_alter(engine, orig);
            alter.columns[1].name = "label".into();
            alter.columns[1].data_type = "bigint".into(); // Unsupported in-place type change is ignored.
            alter.columns[2].dropped = true;
            let added = alter.add_column();
            alter.update_column_name(added, "legacy");
            alter.update_column_type(added, "VARCHAR");

            let alter_stmts = TRINO_DDL.build_alter_table(&alter);
            assert_eq!(
                alter_stmts,
                vec![
                    r#"ALTER TABLE "analytics"."events" RENAME COLUMN "old_label" TO "label";"#,
                    r#"ALTER TABLE "analytics"."events" DROP COLUMN "legacy";"#,
                    r#"ALTER TABLE "analytics"."events" ADD COLUMN "legacy" VARCHAR;"#,
                ]
            );
            for s in &alter_stmts {
                assert_eq!(
                    QueryClassifier::classify(engine, s).kind,
                    StatementKind::Ddl,
                    "{engine:?}: {s}"
                );
            }
        }

        // Type normalization and unsupported FK errors.
        assert_eq!(TRINO_DDL.normalize_type("INT"), "integer");
        assert_eq!(TRINO_DDL.normalize_type("bool"), "boolean");
        assert_eq!(TRINO_DDL.normalize_type("numeric(10, 2)"), "decimal(10,2)");
        assert_eq!(
            TRINO_DDL.normalize_type("timestamptz"),
            "timestamp with time zone"
        );
        assert!(
            TRINO_DDL
                .build_add_fk_sql(
                    r#""default"."events""#,
                    "events",
                    "FOREIGN KEY (x) REFERENCES y(id)"
                )
                .is_err()
        );
        assert!(
            TRINO_DDL
                .build_drop_fk_sql(EngineKind::Trino, r#""default"."events""#, "events", "fk_1")
                .is_err()
        );
    }
}
