//! ClickHouse DDL dialect implementation (`MergeTree` `ORDER BY`, `Nullable(...)`, and column `ALTER`s).

use crate::i18n::{mark, tr};
use manta_core::connection::EngineKind;
use manta_core::engine_spec::DdlSyncGroup;
use manta_drivers::sql_util::quote_ident;

use super::{DdlDialect, join_idents, remap_columns, table_ident};
use crate::compare::schema_diff::SchemaDiff;
use crate::compare::schema_sql::{CompiledSyncScript, cross_engine_readonly_script};
use crate::schema_edit::{
    ColumnDraft, SchemaCapabilities, SchemaEditorState, trimmed_non_empty,
};

const NOTE_CLICKHOUSE_DDL: &str =
    mark("Combined into one ALTER TABLE statement when possible (ClickHouse DDL commits immediately)");

pub struct ClickHouseDdl;

pub(crate) static CLICKHOUSE_DDL: ClickHouseDdl = ClickHouseDdl;

const TYPE_PRESETS: &[&str] = &[
    "UInt64",
    "UInt32",
    "Int64",
    "Int32",
    "Float64",
    "Decimal(18, 4)",
    "String",
    "LowCardinality(String)",
    "Bool",
    "Date",
    "Date32",
    "DateTime",
    "DateTime64(3)",
    "UUID",
    "Array(String)",
    "Map(String, String)",
];

fn unwrap_balanced_wrapper<'a>(ty: &'a str, wrapper_name: &str) -> Option<&'a str> {
    let trimmed = ty.trim();
    let prefix_len = wrapper_name.len();
    let head = trimmed.get(..prefix_len)?;
    if !head.eq_ignore_ascii_case(wrapper_name)
        || trimmed.as_bytes().get(prefix_len) != Some(&b'(')
        || !trimmed.ends_with(')')
    {
        return None;
    }
    let mut depth = 0usize;
    for (idx, ch) in trimmed[prefix_len..].char_indices() {
        match ch {
            '(' => depth += 1,
            ')' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    // Only unwrap when the matching ')' is the very last byte of `trimmed`.
                    let close_pos = prefix_len + idx;
                    return (close_pos + 1 == trimmed.len())
                        .then_some(trimmed[prefix_len + 1..close_pos].trim());
                }
            }
            _ => {}
        }
    }
    None
}

fn is_non_nullable_clickhouse_type(ty: &str) -> bool {
    let base = ty
        .trim()
        .split(['(', ' ', '<'])
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    matches!(
        base.as_str(),
        "array"
            | "map"
            | "tuple"
            | "nested"
            | "aggregatefunction"
            | "simpleaggregatefunction"
            | "json"
            | "dynamic"
            | "variant"
            | "nothing"
    )
}

pub(crate) fn format_clickhouse_type(raw_type: &str, nullable: bool) -> String {
    let ty = raw_type.trim();
    if ty.is_empty() {
        return String::new();
    }

    if let Some(inner) = unwrap_balanced_wrapper(ty, "lowcardinality") {
        if nullable {
            if unwrap_balanced_wrapper(inner, "nullable").is_some()
                || is_non_nullable_clickhouse_type(inner)
            {
                return ty.to_string();
            }
            return format!("LowCardinality(Nullable({inner}))");
        }
        if let Some(unwrapped) = unwrap_balanced_wrapper(inner, "nullable") {
            return format!("LowCardinality({unwrapped})");
        }
        return ty.to_string();
    }

    if nullable {
        if unwrap_balanced_wrapper(ty, "nullable").is_some()
            || is_non_nullable_clickhouse_type(ty)
        {
            ty.to_string()
        } else {
            format!("Nullable({ty})")
        }
    } else if let Some(inner) = unwrap_balanced_wrapper(ty, "nullable") {
        inner.to_string()
    } else {
        ty.to_string()
    }
}

fn format_clickhouse_col_def(col: &ColumnDraft) -> String {
    let mut def = format_clickhouse_type(&col.data_type, col.nullable);
    if def.is_empty() {
        return def;
    }
    if let Some(default_expr) = trimmed_non_empty(col.default_value.as_deref()) {
        def.push_str(&format!(" DEFAULT {default_expr}"));
    }
    def
}

impl DdlDialect for ClickHouseDdl {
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
                // ClickHouse has no auto-increment / SERIAL columns.
                can_edit_auto: false,
                // MergeTree sorts by ORDER BY rather than secondary B-tree indexes.
                can_alter_indexes: false,
                // ClickHouse does not support foreign key constraints.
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
        tr(NOTE_CLICKHOUSE_DDL)
    }

    fn default_pk_type(&self) -> &'static str {
        "UInt64"
    }

    fn alter_fk_locked_reason(&self) -> Option<&'static str> {
        Some(tr("ClickHouse does not support foreign key constraints"))
    }

    fn alter_fk_unsupported_reason(&self) -> Option<&'static str> {
        Some(tr("ClickHouse does not support foreign key constraints"))
    }

    fn build_create_table(
        &self,
        state: &SchemaEditorState,
        fallback_name: Option<&str>,
    ) -> Vec<String> {
        let engine = EngineKind::ClickHouse;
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

        let lines: Vec<String> = active_cols
            .iter()
            .map(|col| {
                let name_q = quote_ident(engine, col.name.trim());
                let def = format_clickhouse_col_def(col);
                if def.is_empty() {
                    name_q
                } else {
                    format!("{name_q} {def}")
                }
            })
            .collect();

        let order_by = if pk_cols.is_empty() {
            "tuple()".to_string()
        } else {
            format!("({})", join_idents(engine, &pk_cols))
        };

        vec![format!(
            "CREATE TABLE {table_sql} (\n  {}\n)\nENGINE = MergeTree()\nORDER BY {order_by};",
            lines.join(",\n  ")
        )]
    }

    fn build_alter_table(&self, state: &SchemaEditorState) -> Vec<String> {
        let engine = EngineKind::ClickHouse;
        let table_sql = table_ident(engine, state.schema_name(), state.table_name());
        let mut pre_statements: Vec<String> = Vec::new();
        let mut clauses: Vec<String> = Vec::new();
        let mut post_statements: Vec<String> = Vec::new();

        // 1. Column renames and modifications.
        // ClickHouse forbids renaming and modifying the same column inside one ALTER TABLE, so
        // when both happen to the same column we emit the RENAME COLUMN statement first.
        for col in state.columns.iter().filter(|c| !c.dropped) {
            let Some(orig) = &col.original else {
                continue;
            };
            let old_name = orig.name.trim();
            let new_name = col.name.trim();
            let name_changed = old_name != new_name;

            let new_type = format_clickhouse_type(&col.data_type, col.nullable);
            let old_type = format_clickhouse_type(&orig.data_type, orig.nullable);
            let new_def = trimmed_non_empty(col.default_value.as_deref());
            let old_def = trimmed_non_empty(orig.default_value.as_deref());
            let def_changed = !col.is_generated && (new_type != old_type || new_def != old_def);

            if name_changed {
                let rename_clause = format!(
                    "RENAME COLUMN {} TO {}",
                    quote_ident(engine, old_name),
                    quote_ident(engine, new_name)
                );
                if def_changed {
                    pre_statements.push(format!("ALTER TABLE {table_sql} {rename_clause};"));
                } else {
                    clauses.push(rename_clause);
                }
            }

            if def_changed {
                let col_q = quote_ident(engine, new_name);
                match (new_def, old_def) {
                    (None, Some(_)) if new_type == old_type => {
                        clauses.push(format!("MODIFY COLUMN {col_q} REMOVE DEFAULT"));
                    }
                    (None, Some(_)) => {
                        clauses.push(format!("MODIFY COLUMN {col_q} {new_type}"));
                        post_statements.push(format!(
                            "ALTER TABLE {table_sql} MODIFY COLUMN {col_q} REMOVE DEFAULT;"
                        ));
                    }
                    (Some(def), _) => {
                        clauses.push(format!("MODIFY COLUMN {col_q} {new_type} DEFAULT {def}"));
                    }
                    (None, None) => {
                        clauses.push(format!("MODIFY COLUMN {col_q} {new_type}"));
                    }
                }
            }
        }

        // 2. Dropped columns (emitted before ADD COLUMN so dropping and re-adding the same
        // column name in one ALTER TABLE succeeds on ClickHouse).
        for col in state.columns.iter().filter(|c| c.dropped) {
            if let Some(orig) = &col.original {
                clauses.push(format!(
                    "DROP COLUMN {}",
                    quote_ident(engine, orig.name.trim())
                ));
            }
        }

        // 3. Added columns.
        for col in state
            .columns
            .iter()
            .filter(|c| !c.dropped && c.original.is_none())
        {
            let col_q = quote_ident(engine, col.name.trim());
            let def = format_clickhouse_col_def(col);
            if def.is_empty() {
                clauses.push(format!("ADD COLUMN {col_q}"));
            } else {
                clauses.push(format!("ADD COLUMN {col_q} {def}"));
            }
        }

        let mut statements = pre_statements;
        if !clauses.is_empty() {
            statements.push(format!(
                "ALTER TABLE {table_sql}\n  {};",
                clauses.join(",\n  ")
            ));
        }
        statements.extend(post_statements);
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
    use crate::schema_edit::{ColumnDraft, EditorMode};
    use manta_core::classifier::{QueryClassifier, StatementKind};
    use manta_core::connection::EngineKind;
    use manta_core::driver::{ColumnInfo, ObjectSchema};

    fn make_col(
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
    fn clickhouse_ddl_emits_mergetree_order_by_and_column_alters() {
        let mut create_state = SchemaEditorState::new_create(EngineKind::ClickHouse, None);
        create_state.set_table_name("events");
        create_state.columns = vec![
            make_col(1, "id", "UInt64", false, None, true),
            make_col(2, "label", "String", true, None, false),
            make_col(3, "created_at", "DateTime", false, Some("now()"), false),
        ];

        let stmts = CLICKHOUSE_DDL.build_create_table(&create_state, None);
        assert_eq!(stmts.len(), 1);
        let create_sql = &stmts[0];
        assert!(create_sql.contains("CREATE TABLE `events`"), "{create_sql}");
        assert!(create_sql.contains("`id` UInt64"), "{create_sql}");
        assert!(create_sql.contains("`label` Nullable(String)"), "{create_sql}");
        assert!(
            create_sql.contains("`created_at` DateTime DEFAULT now()"),
            "{create_sql}"
        );
        assert!(create_sql.contains("ENGINE = MergeTree()"), "{create_sql}");
        assert!(create_sql.contains("ORDER BY (`id`)"), "{create_sql}");
        assert_eq!(
            QueryClassifier::classify(EngineKind::ClickHouse, create_sql).kind,
            StatementKind::Ddl,
            "{create_sql}"
        );

        // Keyless table falls back to ORDER BY tuple().
        let mut keyless = SchemaEditorState::new_create(EngineKind::ClickHouse, None);
        keyless.set_table_name("logs");
        keyless.columns = vec![make_col(1, "msg", "String", false, None, false)];
        let keyless_stmts = CLICKHOUSE_DDL.build_create_table(&keyless, None);
        assert!(
            keyless_stmts[0].contains("ORDER BY tuple()"),
            "{}",
            keyless_stmts[0]
        );
        assert_eq!(
            QueryClassifier::classify(EngineKind::ClickHouse, &keyless_stmts[0]).kind,
            StatementKind::Ddl
        );

        // Alter mode emits ADD/MODIFY/DROP/RENAME COLUMN.
        let orig = ObjectSchema {
            name: "events".into(),
            schema: None,
            kind: "table".into(),
            columns: vec![
                ColumnInfo {
                    name: "id".into(),
                    data_type: "UInt64".into(),
                    nullable: false,
                    is_primary_key: true,
                    ..Default::default()
                },
                ColumnInfo {
                    name: "old_col".into(),
                    data_type: "String".into(),
                    nullable: false,
                    ..Default::default()
                },
                ColumnInfo {
                    name: "metric".into(),
                    data_type: "Int32".into(),
                    nullable: false,
                    ..Default::default()
                },
                ColumnInfo {
                    name: "legacy".into(),
                    data_type: "String".into(),
                    nullable: true,
                    ..Default::default()
                },
            ],
            indexes: Vec::new(),
            foreign_keys: Vec::new(),
        };
        let mut alter = SchemaEditorState::new_alter(EngineKind::ClickHouse, orig);
        let old_id = alter.columns[1].id;
        let metric_id = alter.columns[2].id;
        let legacy_id = alter.columns[3].id;
        alter.update_column_name(old_id, "renamed_col");
        alter.update_column_type(metric_id, "Int64");
        alter.toggle_column_nullable(metric_id);
        alter.toggle_drop_column(legacy_id);
        let added_id = alter.add_column();
        alter.update_column_name(added_id, "extra");
        alter.update_column_type(added_id, "String");

        let alter_stmts = CLICKHOUSE_DDL.build_alter_table(&alter);
        assert!(!alter_stmts.is_empty());
        let joined = alter_stmts.join("\n");
        assert!(
            joined.contains("RENAME COLUMN `old_col` TO `renamed_col`"),
            "{joined}"
        );
        assert!(
            joined.contains("MODIFY COLUMN `metric` Nullable(Int64)"),
            "{joined}"
        );
        assert!(
            joined.contains("ADD COLUMN `extra` Nullable(String)"),
            "{joined}"
        );
        assert!(joined.contains("DROP COLUMN `legacy`"), "{joined}");
        for s in &alter_stmts {
            assert_eq!(
                QueryClassifier::classify(EngineKind::ClickHouse, s).kind,
                StatementKind::Ddl,
                "{s}"
            );
        }

        // Capabilities: PK editable in Create only; auto-increment, indexes, and FKs locked.
        let create_caps = CLICKHOUSE_DDL.schema_capabilities(true);
        assert!(create_caps.can_add_column && create_caps.can_edit_pk);
        assert!(!create_caps.can_edit_auto);
        assert!(!create_caps.can_alter_indexes);
        assert!(!create_caps.can_alter_foreign_keys);

        let alter_caps = CLICKHOUSE_DDL.schema_capabilities(false);
        assert!(alter_caps.can_add_column && alter_caps.can_rename_column);
        assert!(alter_caps.can_drop_column && alter_caps.can_alter_column_def);
        assert!(!alter_caps.can_edit_pk);
        assert!(!alter_caps.can_edit_auto);
        assert!(!alter_caps.can_alter_indexes);
        assert!(!alter_caps.can_alter_foreign_keys);
        assert!(matches!(alter.mode, EditorMode::Alter { .. }));
    }

    #[test]
    fn clickhouse_nullable_formatting_and_composite_types() {
        assert_eq!(format_clickhouse_type("String", true), "Nullable(String)");
        assert_eq!(
            format_clickhouse_type("Nullable(String)", true),
            "Nullable(String)"
        );
        assert_eq!(format_clickhouse_type("Nullable(String)", false), "String");
        assert_eq!(
            format_clickhouse_type("Nullable(Decimal(10, 2))", false),
            "Decimal(10, 2)"
        );
        assert_eq!(
            format_clickhouse_type("LowCardinality(String)", true),
            "LowCardinality(Nullable(String))"
        );
        assert_eq!(
            format_clickhouse_type("LowCardinality(Nullable(String))", false),
            "LowCardinality(String)"
        );
        assert_eq!(
            format_clickhouse_type("Array(String)", true),
            "Array(String)"
        );
        assert_eq!(
            format_clickhouse_type("Map(String, Int64)", true),
            "Map(String, Int64)"
        );
    }

    #[test]
    fn clickhouse_composite_pk_remove_default_and_rename_with_modify() {
        // Composite PK -> ORDER BY (`tenant_id`, `event_id`).
        let mut create_state = SchemaEditorState::new_create(EngineKind::ClickHouse, None);
        create_state.set_table_name("tenant_events");
        create_state.columns = vec![
            make_col(1, "tenant_id", "UUID", false, None, true),
            make_col(2, "event_id", "UInt64", false, None, true),
            make_col(3, "payload", "String", true, None, false),
        ];
        let compiled = crate::schema_edit::build_ddl(&create_state).expect("valid create state");
        assert!(!compiled.transactional);
        assert!(
            compiled.sql.contains("ORDER BY (`tenant_id`, `event_id`)"),
            "{}",
            compiled.sql
        );

        // Alter mode: simultaneous rename + modify on col 1, and REMOVE DEFAULT on col 2.
        let orig = ObjectSchema {
            name: "tenant_events".into(),
            schema: None,
            kind: "table".into(),
            columns: vec![
                ColumnInfo {
                    name: "old_msg".into(),
                    data_type: "String".into(),
                    nullable: false,
                    default_value: Some("'none'".into()),
                    ..Default::default()
                },
                ColumnInfo {
                    name: "flag".into(),
                    data_type: "UInt8".into(),
                    nullable: false,
                    default_value: Some("0".into()),
                    ..Default::default()
                },
            ],
            indexes: Vec::new(),
            foreign_keys: Vec::new(),
        };
        let mut alter = SchemaEditorState::new_alter(EngineKind::ClickHouse, orig);
        let c1 = alter.columns[0].id;
        let c2 = alter.columns[1].id;
        alter.update_column_name(c1, "msg");
        alter.toggle_column_nullable(c1);
        alter.update_column_default(c1, None);
        alter.update_column_default(c2, None);

        let stmts = CLICKHOUSE_DDL.build_alter_table(&alter);
        assert_eq!(stmts.len(), 3, "{stmts:?}");
        assert_eq!(
            stmts[0],
            "ALTER TABLE `tenant_events` RENAME COLUMN `old_msg` TO `msg`;"
        );
        assert!(
            stmts[1].contains("MODIFY COLUMN `msg` Nullable(String)"),
            "{}",
            stmts[1]
        );
        assert!(
            stmts[1].contains("MODIFY COLUMN `flag` REMOVE DEFAULT"),
            "{}",
            stmts[1]
        );
        assert_eq!(
            stmts[2],
            "ALTER TABLE `tenant_events` MODIFY COLUMN `msg` REMOVE DEFAULT;"
        );
        assert_eq!(
            CLICKHOUSE_DDL.alter_fk_locked_reason(),
            Some("ClickHouse does not support foreign key constraints")
        );
    }

    #[test]
    fn clickhouse_drop_and_readd_same_column_emits_drop_before_add() {
        let orig = ObjectSchema {
            name: "events".into(),
            schema: None,
            kind: "table".into(),
            columns: vec![
                ColumnInfo {
                    name: "id".into(),
                    data_type: "UInt64".into(),
                    nullable: false,
                    is_primary_key: true,
                    ..Default::default()
                },
                ColumnInfo {
                    name: "x".into(),
                    data_type: "String".into(),
                    nullable: false,
                    ..Default::default()
                },
            ],
            indexes: Vec::new(),
            foreign_keys: Vec::new(),
        };

        let mut alter = SchemaEditorState::new_alter(EngineKind::ClickHouse, orig);
        let x_id = alter.columns[1].id;
        alter.toggle_drop_column(x_id);
        let new_x = alter.add_column();
        alter.update_column_name(new_x, "x");
        alter.update_column_type(new_x, "Int64");

        let stmts = CLICKHOUSE_DDL.build_alter_table(&alter);
        assert!(!stmts.is_empty());
        let sql = stmts.join("\n");
        let drop_pos = sql
            .find("DROP COLUMN `x`")
            .unwrap_or_else(|| panic!("missing DROP COLUMN `x` in:\n{sql}"));
        let add_pos = sql
            .find("ADD COLUMN `x`")
            .unwrap_or_else(|| panic!("missing ADD COLUMN `x` in:\n{sql}"));
        assert!(
            drop_pos < add_pos,
            "expected DROP COLUMN `x` before ADD COLUMN `x`, got:\n{sql}"
        );
    }

    #[test]
    fn clickhouse_toggling_nullable_on_composite_non_nullable_types_emits_no_alter() {
        let orig = ObjectSchema {
            name: "composite_events".into(),
            schema: None,
            kind: "table".into(),
            columns: vec![
                ColumnInfo {
                    name: "tags".into(),
                    data_type: "Array(String)".into(),
                    nullable: false,
                    ..Default::default()
                },
                ColumnInfo {
                    name: "attrs".into(),
                    data_type: "Map(String, String)".into(),
                    nullable: false,
                    ..Default::default()
                },
                ColumnInfo {
                    name: "pair".into(),
                    data_type: "Tuple(String, Int64)".into(),
                    nullable: false,
                    ..Default::default()
                },
                ColumnInfo {
                    name: "doc".into(),
                    data_type: "JSON".into(),
                    nullable: false,
                    ..Default::default()
                },
                ColumnInfo {
                    name: "label".into(),
                    data_type: "Nullable(String)".into(),
                    nullable: true,
                    ..Default::default()
                },
            ],
            indexes: Vec::new(),
            foreign_keys: Vec::new(),
        };

        let mut alter = SchemaEditorState::new_alter(EngineKind::ClickHouse, orig);
        let ids: Vec<u64> = alter.columns.iter().map(|c| c.id).collect();
        // Toggle `nullable` on inherently non-nullable composite/nested ClickHouse types.
        alter.toggle_column_nullable(ids[0]);
        alter.toggle_column_nullable(ids[1]);
        alter.toggle_column_nullable(ids[2]);
        alter.toggle_column_nullable(ids[3]);
        // Normalize `Nullable(String)` -> `String` while keeping `nullable = true` (same SQL type).
        alter.update_column_type(ids[4], "String");

        let stmts = CLICKHOUSE_DDL.build_alter_table(&alter);
        assert!(
            stmts.is_empty(),
            "expected zero ALTER TABLE statements when effective ClickHouse types are unchanged, got: {stmts:?}"
        );
    }
}
