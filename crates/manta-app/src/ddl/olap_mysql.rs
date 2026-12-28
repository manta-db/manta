//! Shared MySQL-wire OLAP DDL dialect for Apache Doris and StarRocks (`UNIQUE KEY`,
//! `DISTRIBUTED BY HASH(...) BUCKETS AUTO`, `ADD`/`MODIFY`/`DROP`/`RENAME COLUMN`).

use crate::i18n::{mark, tr};
use manta_core::engine_spec::DdlSyncGroup;
use manta_drivers::sql_util::quote_ident;

use super::{
    DdlDialect, collapse_type_whitespace, join_idents, names_equal, remap_columns, split_type_args,
    table_ident,
};
use crate::compare::schema_diff::SchemaDiff;
use crate::compare::schema_sql::{CompiledSyncScript, cross_engine_readonly_script};
use crate::schema_edit::{
    ColumnDraft, SchemaCapabilities, SchemaEditorState, trimmed_non_empty,
};

const NOTE_OLAP_MYSQL_DDL: &str =
    mark("Doris/StarRocks DDL commits immediately; schema changes run asynchronously");

pub struct OlapMySqlDdl;

pub(crate) static OLAP_MYSQL_DDL: OlapMySqlDdl = OlapMySqlDdl;

const TYPE_PRESETS: &[&str] = &[
    "BIGINT",
    "INT",
    "SMALLINT",
    "TINYINT",
    "LARGEINT",
    "VARCHAR(255)",
    "STRING",
    "BOOLEAN",
    "DECIMAL(18, 4)",
    "DOUBLE",
    "FLOAT",
    "DATE",
    "DATETIME",
    "JSON",
    "ARRAY<STRING>",
];

fn format_olap_col_def(col: &ColumnDraft) -> String {
    let dt = col.data_type.trim();
    if dt.is_empty() {
        return String::new();
    }
    let mut def = dt.to_string();
    def.push_str(if col.nullable { " NULL" } else { " NOT NULL" });
    if let Some(default_expr) = trimmed_non_empty(col.default_value.as_deref()) {
        def.push_str(&format!(" DEFAULT {default_expr}"));
    }
    def
}

fn is_hashable_distribution_type(data_type: &str) -> bool {
    let base = data_type
        .trim()
        .split(['(', '<', ' '])
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    !matches!(
        base.as_str(),
        "" | "float"
            | "double"
            | "real"
            | "string"
            | "text"
            | "json"
            | "jsonb"
            | "array"
            | "map"
            | "struct"
            | "bitmap"
            | "hll"
            | "quantile_state"
    )
}

impl DdlDialect for OlapMySqlDdl {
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
                can_edit_pk: true,
                can_edit_auto: false,
                can_alter_indexes: false,
                can_alter_foreign_keys: false,
            }
        } else {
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
    }

    fn type_presets(&self) -> &'static [&'static str] {
        TYPE_PRESETS
    }

    fn transactional_ddl(&self) -> bool {
        false
    }

    fn ddl_note(&self) -> &'static str {
        tr(NOTE_OLAP_MYSQL_DDL)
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
            "bool" | "boolean" => "boolean".to_string(),
            "tinyint" if args == Some("(1)") => "boolean".to_string(),
            "integer" => "int".to_string(),
            "numeric" | "dec" | "decimalv3" => match args {
                Some(a) => format!("decimal{a}"),
                None => "decimal".to_string(),
            },
            "datev2" => "date".to_string(),
            "datetimev2" => "datetime".to_string(),
            "text" => "string".to_string(),
            _ => cleaned,
        }
    }

    fn is_integer_type(&self, data_type: &str) -> bool {
        let lower = data_type.trim().to_ascii_lowercase();
        if lower.starts_with("tinyint(1)") {
            return false;
        }
        let base = lower.split(['(', ' ']).next().unwrap_or("");
        matches!(
            base,
            "tinyint" | "smallint" | "int" | "integer" | "bigint" | "largeint"
        )
    }

    fn alter_fk_locked_reason(&self) -> Option<&'static str> {
        Some(tr("Doris and StarRocks do not support foreign key constraints"))
    }

    fn alter_fk_unsupported_reason(&self) -> Option<&'static str> {
        Some(tr("Doris and StarRocks do not support foreign key constraints"))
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

        // Doris & StarRocks require key columns to precede non-key value columns.
        let mut ordered_cols: Vec<&ColumnDraft> = Vec::with_capacity(active_cols.len());
        for pk_name in &pk_cols {
            if let Some(&col) = active_cols
                .iter()
                .find(|c| names_equal(engine, c.name.trim(), pk_name))
            {
                ordered_cols.push(col);
            }
        }
        for col in &active_cols {
            if !pk_cols
                .iter()
                .any(|pk| names_equal(engine, col.name.trim(), pk))
            {
                ordered_cols.push(col);
            }
        }

        let lines: Vec<String> = ordered_cols
            .iter()
            .map(|col| {
                let name_q = quote_ident(engine, col.name.trim());
                let def = format_olap_col_def(col);
                if def.is_empty() {
                    name_q
                } else {
                    format!("{name_q} {def}")
                }
            })
            .collect();

        let mut clauses = Vec::new();
        if !pk_cols.is_empty() {
            let pk_list = join_idents(engine, &pk_cols);
            clauses.push(format!("UNIQUE KEY ({pk_list})"));
            clauses.push(format!("DISTRIBUTED BY HASH({pk_list}) BUCKETS AUTO"));
        } else if let Some(hash_col) = active_cols
            .iter()
            .find(|c| is_hashable_distribution_type(&c.data_type))
        {
            clauses.push(format!(
                "DISTRIBUTED BY HASH({}) BUCKETS AUTO",
                quote_ident(engine, hash_col.name.trim())
            ));
        } else {
            clauses.push("DISTRIBUTED BY RANDOM BUCKETS AUTO".to_string());
        }

        vec![format!(
            "CREATE TABLE {table_sql} (\n  {}\n)\n{};",
            lines.join(",\n  "),
            clauses.join("\n")
        )]
    }

    fn build_alter_table(&self, state: &SchemaEditorState) -> Vec<String> {
        let engine = state.engine;
        let table_sql = table_ident(engine, state.schema_name(), state.table_name());
        let mut statements = Vec::new();
        let mut clauses = Vec::new();

        // 1. RENAME COLUMN (Doris/StarRocks syntax omits `TO` and runs as its own metadata statement).
        for col in state.columns.iter().filter(|c| !c.dropped) {
            if let Some(orig) = &col.original {
                let old_name = orig.name.trim();
                let new_name = col.name.trim();
                if old_name != new_name {
                    statements.push(format!(
                        "ALTER TABLE {table_sql} RENAME COLUMN {} {};",
                        quote_ident(engine, old_name),
                        quote_ident(engine, new_name)
                    ));
                }
            }
        }

        // 2. MODIFY COLUMN.
        for col in state.columns.iter().filter(|c| !c.dropped) {
            let Some(orig) = &col.original else {
                continue;
            };
            if col.is_generated {
                continue;
            }
            let def_changed = col.data_type.trim() != orig.data_type.trim()
                || col.nullable != orig.nullable
                || trimmed_non_empty(col.default_value.as_deref())
                    != trimmed_non_empty(orig.default_value.as_deref());
            if def_changed {
                let def = format_olap_col_def(col);
                if !def.is_empty() {
                    clauses.push(format!(
                        "MODIFY COLUMN {} {def}",
                        quote_ident(engine, col.name.trim())
                    ));
                }
            }
        }

        // 3. DROP COLUMN.
        for col in state.columns.iter().filter(|c| c.dropped) {
            if let Some(orig) = &col.original {
                clauses.push(format!(
                    "DROP COLUMN {}",
                    quote_ident(engine, orig.name.trim())
                ));
            }
        }

        // 4. ADD COLUMN.
        for col in state
            .columns
            .iter()
            .filter(|c| !c.dropped && c.original.is_none())
        {
            let col_q = quote_ident(engine, col.name.trim());
            let def = format_olap_col_def(col);
            if def.is_empty() {
                clauses.push(format!("ADD COLUMN {col_q}"));
            } else {
                clauses.push(format!("ADD COLUMN {col_q} {def}"));
            }
        }

        if !clauses.is_empty() {
            statements.push(format!(
                "ALTER TABLE {table_sql}\n  {};",
                clauses.join(",\n  ")
            ));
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

    fn col(
        id: u64,
        name: &str,
        data_type: &str,
        nullable: bool,
        default_value: Option<&str>,
        is_primary_key: bool,
    ) -> ColumnDraft {
        ColumnDraft {
            id,
            original: None,
            name: name.into(),
            data_type: data_type.into(),
            nullable,
            default_value: default_value.map(str::to_string),
            is_primary_key,
            is_auto_generated: false,
            is_generated: false,
            on_update_expr: None,
            dropped: false,
        }
    }

    #[test]
    fn olap_mysql_ddl_emits_distributed_by_hash_and_key_ordering() {
        for engine in [EngineKind::Doris, EngineKind::StarRocks] {
            let mut create = SchemaEditorState::new_create(engine, None);
            create.set_table_name("orders");
            create.columns = vec![
                col(1, "payload", "JSON", true, None, false),
                col(2, "order_id", "BIGINT", false, None, true),
                col(3, "total", "DECIMAL(18, 4)", false, Some("0"), false),
            ];
            let stmts = OLAP_MYSQL_DDL.build_create_table(&create, None);
            assert_eq!(stmts.len(), 1);
            let sql = &stmts[0];
            assert!(sql.contains("CREATE TABLE `orders`"), "{sql}");
            assert!(sql.contains("UNIQUE KEY (`order_id`)"), "{sql}");
            assert!(
                sql.contains("DISTRIBUTED BY HASH(`order_id`) BUCKETS AUTO"),
                "{sql}"
            );
            // Key column `order_id` must precede non-key `payload`.
            let pos_key = sql.find("`order_id`").unwrap();
            let pos_payload = sql.find("`payload`").unwrap();
            assert!(pos_key < pos_payload, "{sql}");

            // Keyless table picks a hashable column for DISTRIBUTED BY HASH.
            let mut keyless = SchemaEditorState::new_create(engine, None);
            keyless.set_table_name("logs");
            keyless.columns = vec![
                col(1, "ts", "DATETIME", false, None, false),
                col(2, "msg", "STRING", true, None, false),
            ];
            let keyless_sql = &OLAP_MYSQL_DDL.build_create_table(&keyless, None)[0];
            assert!(!keyless_sql.contains("UNIQUE KEY"), "{keyless_sql}");
            assert!(
                keyless_sql.contains("DISTRIBUTED BY HASH(`ts`) BUCKETS AUTO"),
                "{keyless_sql}"
            );

            // Keyless table with only STRING/JSON columns falls back to RANDOM buckets.
            let mut unhashable = SchemaEditorState::new_create(engine, None);
            unhashable.set_table_name("raw_events");
            unhashable.columns = vec![col(1, "body", "STRING", true, None, false)];
            let unhashable_sql = &OLAP_MYSQL_DDL.build_create_table(&unhashable, None)[0];
            assert!(
                unhashable_sql.contains("DISTRIBUTED BY RANDOM BUCKETS AUTO"),
                "{unhashable_sql}"
            );
        }
    }

    #[test]
    fn olap_mysql_ddl_emits_doris_starrocks_alter_syntax() {
        let orig = ObjectSchema {
            name: "orders".into(),
            schema: None,
            kind: "table".into(),
            columns: vec![
                ColumnInfo {
                    name: "id".into(),
                    data_type: "BIGINT".into(),
                    nullable: false,
                    is_primary_key: true,
                    ..Default::default()
                },
                ColumnInfo {
                    name: "old_note".into(),
                    data_type: "VARCHAR(64)".into(),
                    nullable: true,
                    ..Default::default()
                },
                ColumnInfo {
                    name: "drop_me".into(),
                    data_type: "INT".into(),
                    nullable: true,
                    ..Default::default()
                },
            ],
            indexes: Vec::new(),
            foreign_keys: Vec::new(),
        };
        let mut alter = SchemaEditorState::new_alter(EngineKind::Doris, orig);
        alter.columns[1].name = "note".into();
        alter.columns[1].data_type = "VARCHAR(255)".into();
        alter.columns[2].dropped = true;
        let added = alter.add_column();
        alter.update_column_name(added, "region");
        alter.update_column_type(added, "STRING");

        let stmts = OLAP_MYSQL_DDL.build_alter_table(&alter);
        assert_eq!(stmts.len(), 2, "{stmts:?}");
        assert_eq!(
            stmts[0],
            "ALTER TABLE `orders` RENAME COLUMN `old_note` `note`;"
        );
        assert!(
            stmts[1].contains("MODIFY COLUMN `note` VARCHAR(255) NULL"),
            "{}",
            stmts[1]
        );
        assert!(stmts[1].contains("DROP COLUMN `drop_me`"), "{}", stmts[1]);
        assert!(
            stmts[1].contains("ADD COLUMN `region` STRING NULL"),
            "{}",
            stmts[1]
        );
        assert_eq!(
            QueryClassifier::classify(EngineKind::Doris, &stmts[1]).kind,
            StatementKind::Ddl
        );
    }
}
