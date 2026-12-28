//! QuestDB DDL dialect implementation (double-quoted identifiers, `TIMESTAMP(...) PARTITION BY DAY`,
//! and `ADD`/`DROP`/`RENAME COLUMN`).

use crate::i18n::{mark, tr};
use manta_core::connection::EngineKind;
use manta_core::engine_spec::DdlSyncGroup;
use manta_drivers::sql_util::quote_ident;

use super::{DdlDialect, collapse_type_whitespace, push_rename_column_stmts, table_ident};
use crate::compare::schema_diff::SchemaDiff;
use crate::compare::schema_sql::{CompiledSyncScript, cross_engine_readonly_script};
use crate::schema_edit::{ColumnDraft, SchemaCapabilities, SchemaEditorState};

const NOTE_QUESTDB_DDL: &str = mark("QuestDB DDL commits immediately (non-transactional)");

pub struct QuestDbDdl;

pub(crate) static QUESTDB_DDL: QuestDbDdl = QuestDbDdl;

const TYPE_PRESETS: &[&str] = &[
    "TIMESTAMP",
    "SYMBOL",
    "VARCHAR",
    "STRING",
    "LONG",
    "INT",
    "SHORT",
    "BYTE",
    "DOUBLE",
    "FLOAT",
    "BOOLEAN",
    "DATE",
    "UUID",
    "BINARY",
    "LONG256",
    "GEOHASH(8c)",
];

fn is_questdb_timestamp_type(data_type: &str) -> bool {
    let base = data_type
        .trim()
        .split(['(', ' '])
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    matches!(base.as_str(), "timestamp" | "timestamp_ns")
}

fn designated_timestamp_column<'a>(cols: &[&'a ColumnDraft]) -> Option<&'a str> {
    cols.iter()
        .find(|c| c.is_primary_key && is_questdb_timestamp_type(&c.data_type))
        .or_else(|| cols.iter().find(|c| is_questdb_timestamp_type(&c.data_type)))
        .map(|c| c.name.trim())
        .filter(|n| !n.is_empty())
}

impl DdlDialect for QuestDbDdl {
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
        tr(NOTE_QUESTDB_DDL)
    }

    fn default_pk_type(&self) -> &'static str {
        "LONG"
    }

    fn normalize_type(&self, raw: &str) -> String {
        collapse_type_whitespace(raw)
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
            "byte" | "short" | "int" | "integer" | "long" | "bigint" | "smallint" | "long256"
        )
    }

    fn alter_limitation_banner(&self) -> Option<&'static str> {
        Some(tr("QuestDB ALTER TABLE supports ADD COLUMN, DROP COLUMN, and RENAME COLUMN only."))
    }

    fn alter_column_def_locked_reason(&self) -> Option<&'static str> {
        Some(tr("QuestDB does not support altering column definitions in-place"))
    }

    fn alter_column_def_unsupported_reason(&self) -> Option<&'static str> {
        Some(tr("QuestDB does not support altering column definitions"))
    }

    fn alter_fk_locked_reason(&self) -> Option<&'static str> {
        Some(tr("QuestDB does not support foreign key constraints"))
    }

    fn alter_fk_unsupported_reason(&self) -> Option<&'static str> {
        Some(tr("QuestDB does not support foreign key constraints"))
    }

    fn build_create_table(
        &self,
        state: &SchemaEditorState,
        fallback_name: Option<&str>,
    ) -> Vec<String> {
        let engine = EngineKind::QuestDb;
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

        let ts_clause = designated_timestamp_column(&active_cols)
            .map(|col_name| {
                format!(
                    "\nTIMESTAMP({}) PARTITION BY DAY",
                    quote_ident(engine, col_name)
                )
            })
            .unwrap_or_default();

        vec![format!(
            "CREATE TABLE {table_sql} (\n  {}\n){ts_clause};",
            lines.join(",\n  ")
        )]
    }

    fn build_alter_table(&self, state: &SchemaEditorState) -> Vec<String> {
        let engine = EngineKind::QuestDb;
        let table_sql = table_ident(engine, state.schema_name(), state.table_name());
        let mut statements = Vec::new();

        // 1. RENAME COLUMN.
        push_rename_column_stmts(engine, &table_sql, state, &mut statements);

        // 2. DROP COLUMN.
        for col in state.columns.iter().filter(|c| c.dropped) {
            if let Some(orig) = &col.original {
                statements.push(format!(
                    "ALTER TABLE {table_sql} DROP COLUMN {};",
                    quote_ident(engine, orig.name.trim())
                ));
            }
        }

        // 3. ADD COLUMN (QuestDB does not support NOT NULL or DEFAULT clauses).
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

    fn col(id: u64, name: &str, data_type: &str, is_primary_key: bool) -> ColumnDraft {
        ColumnDraft {
            id,
            original: None,
            name: name.into(),
            data_type: data_type.into(),
            nullable: true,
            default_value: None,
            is_primary_key,
            is_auto_generated: false,
            is_generated: false,
            on_update_expr: None,
            dropped: false,
        }
    }

    #[test]
    fn questdb_ddl_emits_timestamp_partition_by_and_safe_alters() {
        let mut ts_state = SchemaEditorState::new_create(EngineKind::QuestDb, None);
        ts_state.set_table_name("trades");
        ts_state.columns = vec![
            col(1, "symbol", "SYMBOL", false),
            col(2, "price", "DOUBLE", false),
            col(3, "ts", "TIMESTAMP", false),
        ];
        let stmts = QUESTDB_DDL.build_create_table(&ts_state, None);
        assert_eq!(stmts.len(), 1);
        let sql = &stmts[0];
        assert!(sql.contains(r#"CREATE TABLE "trades""#), "{sql}");
        assert!(sql.contains(r#""symbol" SYMBOL"#), "{sql}");
        assert!(sql.contains(r#"TIMESTAMP("ts") PARTITION BY DAY;"#), "{sql}");
        assert!(!sql.contains("PRIMARY KEY"), "{sql}");
        assert!(!sql.contains("NOT NULL"), "{sql}");

        // Table without a TIMESTAMP column omits TIMESTAMP/PARTITION BY.
        let mut dim_state = SchemaEditorState::new_create(EngineKind::QuestDb, None);
        dim_state.set_table_name("venues");
        dim_state.columns = vec![col(1, "id", "LONG", true), col(2, "name", "VARCHAR", false)];
        let dim_sql = &QUESTDB_DDL.build_create_table(&dim_state, None)[0];
        assert!(!dim_sql.contains("PARTITION BY"), "{dim_sql}");
        assert_eq!(
            QueryClassifier::classify(EngineKind::QuestDb, dim_sql).kind,
            StatementKind::Ddl
        );

        let orig = ObjectSchema {
            name: "trades".into(),
            schema: None,
            kind: "table".into(),
            columns: vec![
                ColumnInfo {
                    name: "ts".into(),
                    data_type: "TIMESTAMP".into(),
                    nullable: false,
                    ..Default::default()
                },
                ColumnInfo {
                    name: "sym".into(),
                    data_type: "SYMBOL".into(),
                    nullable: true,
                    ..Default::default()
                },
                ColumnInfo {
                    name: "legacy".into(),
                    data_type: "VARCHAR".into(),
                    nullable: true,
                    ..Default::default()
                },
            ],
            indexes: Vec::new(),
            foreign_keys: Vec::new(),
        };
        let mut alter = SchemaEditorState::new_alter(EngineKind::QuestDb, orig);
        alter.columns[1].name = "ticker".into();
        alter.columns[1].data_type = "VARCHAR".into(); // Unsupported in-place type change is ignored.
        alter.columns[2].dropped = true;
        let added = alter.add_column();
        alter.update_column_name(added, "qty");
        alter.update_column_type(added, "LONG");

        let alter_stmts = QUESTDB_DDL.build_alter_table(&alter);
        assert_eq!(
            alter_stmts,
            vec![
                r#"ALTER TABLE "trades" RENAME COLUMN "sym" TO "ticker";"#,
                r#"ALTER TABLE "trades" DROP COLUMN "legacy";"#,
                r#"ALTER TABLE "trades" ADD COLUMN "qty" LONG;"#,
            ]
        );
        for s in &alter_stmts {
            assert_eq!(
                QueryClassifier::classify(EngineKind::QuestDb, s).kind,
                StatementKind::Ddl,
                "{s}"
            );
        }

        // Unsupported FK operations fail cleanly.
        assert!(
            QUESTDB_DDL
                .build_add_fk_sql(r#""trades""#, "trades", "FOREIGN KEY (x) REFERENCES y(id)")
                .is_err()
        );
        assert!(
            QUESTDB_DDL
                .build_drop_fk_sql(EngineKind::QuestDb, r#""trades""#, "trades", "fk_1")
                .is_err()
        );
    }
}
