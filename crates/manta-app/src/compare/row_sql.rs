//! Target-dialect row sync DML compiler and cross-engine literal coercion.

use manta_core::connection::EngineKind;
use manta_core::driver::{ColumnInfo, Value};
use manta_core::engine_spec::SqlParserDialectKind;
use manta_drivers::sql_util::{quote_ident, quote_qualified};

use crate::compare::DiffStatus;
use crate::compare::row_diff::{AlignedColumn, RowDiffEntry, RowDiffResult};
use crate::compare::schema_sql::CompiledSyncScript;
use crate::export::value_text::{is_exact_number_type, sql_literal};
use crate::grid::split_object_ref;

const NOTE_TRANSACTIONAL: &str = "Runs atomically in one transaction";

fn base_type_word(data_type: &str) -> String {
    let lower = data_type.trim().to_ascii_lowercase();
    let base = lower.split('(').next().unwrap_or(&lower).trim();
    base.split_whitespace().next().unwrap_or(base).to_string()
}

fn is_pg_bool_type(data_type: &str) -> bool {
    matches!(base_type_word(data_type).as_str(), "bool" | "boolean")
}

fn is_integer_type(data_type: &str) -> bool {
    matches!(
        base_type_word(data_type).as_str(),
        "int"
            | "int1"
            | "int2"
            | "int3"
            | "int4"
            | "int8"
            | "integer"
            | "bigint"
            | "smallint"
            | "tinyint"
            | "mediumint"
            | "serial"
            | "bigserial"
            | "smallserial"
            | "uint"
            | "longlong"
    )
}

fn is_json_type(data_type: &str) -> bool {
    matches!(base_type_word(data_type).as_str(), "json" | "jsonb")
}

fn is_numeric_literal_target(data_type: &str) -> bool {
    is_exact_number_type(data_type)
        || matches!(
            base_type_word(data_type).as_str(),
            "decimal"
                | "numeric"
                | "dec"
                | "fixed"
                | "newdecimal"
                | "float"
                | "float4"
                | "float8"
                | "double"
                | "real"
        )
}

/// Formats `value` as a target-dialect SQL literal for `target_col` on `target_engine`.
pub fn coerce_and_format_literal(
    target_engine: EngineKind,
    target_col: &ColumnInfo,
    value: &Value,
) -> String {
    if matches!(value, Value::Null) {
        return "NULL".to_string();
    }

    let target_sql = target_engine.spec().sql;
    if target_sql.is_some_and(|s| {
        matches!(
            s.parser_dialect,
            SqlParserDialectKind::Postgres
                | SqlParserDialectKind::Redshift
                | SqlParserDialectKind::DuckDb
                | SqlParserDialectKind::Trino
                | SqlParserDialectKind::Snowflake
                | SqlParserDialectKind::BigQuery
                | SqlParserDialectKind::Databricks
        )
    }) && is_pg_bool_type(&target_col.data_type)
    {
        match value {
            Value::Bool(true) | Value::Int(1) => return "TRUE".to_string(),
            Value::Bool(false) | Value::Int(0) => return "FALSE".to_string(),
            _ => {}
        }
    }

    if is_integer_type(&target_col.data_type)
        && let Value::Bool(b) = value
    {
        return if *b { "1" } else { "0" }.to_string();
    }

    if is_json_type(&target_col.data_type)
        && !target_sql.is_some_and(|s| s.json_stored_as_text)
        && let Value::Text(raw) = value
        && let Ok(parsed) = serde_json::from_str::<serde_json::Value>(raw)
    {
        return sql_literal(target_engine, &Value::Json(parsed), false);
    }

    sql_literal(
        target_engine,
        value,
        is_numeric_literal_target(&target_col.data_type),
    )
}

fn build_key_predicates(
    diff: &RowDiffResult,
    target_engine: EngineKind,
    row_values: &[Value],
    key_display: &str,
    validation_issues: &mut Vec<String>,
) -> Option<Vec<String>> {
    if diff.key_col_indices.is_empty() {
        validation_issues.push(format!(
            "Row {key_display}: missing key columns for WHERE predicate."
        ));
        return None;
    }

    let mut predicates = Vec::with_capacity(diff.key_col_indices.len());
    for &key_idx in &diff.key_col_indices {
        let Some(col) = diff.compared_columns.get(key_idx) else {
            validation_issues.push(format!(
                "Row {key_display}: key column index {key_idx} is out of bounds."
            ));
            return None;
        };
        let Some(val) = row_values.get(key_idx) else {
            validation_issues.push(format!(
                "Row {key_display}: target row is missing key column \"{}\".",
                col.target_info.name
            ));
            return None;
        };
        let col_sql = quote_ident(target_engine, &col.target_info.name);
        if matches!(val, Value::Null) {
            predicates.push(format!("{col_sql} IS NULL"));
        } else {
            let lit = coerce_and_format_literal(target_engine, &col.target_info, val);
            predicates.push(format!("{col_sql} = {lit}"));
        }
    }
    Some(predicates)
}

fn compile_insert(
    target_engine: EngineKind,
    qualified_target: &str,
    writable_cols: &[(usize, &AlignedColumn)],
    entry: &RowDiffEntry,
    validation_issues: &mut Vec<String>,
) -> Option<String> {
    if writable_cols.is_empty() {
        return None;
    }

    let mut cols = Vec::with_capacity(writable_cols.len());
    let mut vals = Vec::with_capacity(writable_cols.len());
    for &(col_idx, col) in writable_cols {
        let Some(val) = entry.source_values.get(col_idx) else {
            validation_issues.push(format!(
                "Row {}: source row is missing column \"{}\".",
                entry.key_display, col.target_info.name
            ));
            return None;
        };
        cols.push(quote_ident(target_engine, &col.target_info.name));
        vals.push(coerce_and_format_literal(
            target_engine,
            &col.target_info,
            val,
        ));
    }

    Some(format!(
        "INSERT INTO {qualified_target} ({}) VALUES ({});",
        cols.join(", "),
        vals.join(", ")
    ))
}

fn compile_update(
    diff: &RowDiffResult,
    target_engine: EngineKind,
    qualified_target: &str,
    entry: &RowDiffEntry,
    validation_issues: &mut Vec<String>,
) -> Option<String> {
    let mut sets = Vec::new();
    for &col_idx in &entry.changed_col_indices {
        let Some(col) = diff.compared_columns.get(col_idx) else {
            continue;
        };
        if !col.writable || col.target_info.is_generated {
            continue;
        }
        let Some(val) = entry.source_values.get(col_idx) else {
            validation_issues.push(format!(
                "Row {}: source row is missing column \"{}\".",
                entry.key_display, col.target_info.name
            ));
            return None;
        };
        sets.push(format!(
            "{} = {}",
            quote_ident(target_engine, &col.target_info.name),
            coerce_and_format_literal(target_engine, &col.target_info, val)
        ));
    }

    if sets.is_empty() {
        return None;
    }

    let predicates = build_key_predicates(
        diff,
        target_engine,
        &entry.target_values,
        &entry.key_display,
        validation_issues,
    )?;

    Some(format!(
        "UPDATE {qualified_target} SET {} WHERE {};",
        sets.join(", "),
        predicates.join(" AND ")
    ))
}

/// Compiles checked row diff entries into an ordered, transactional target-dialect DML script.
pub fn compile_row_sync(
    diff: &RowDiffResult,
    target_engine: EngineKind,
    target_object_ref: &str,
) -> CompiledSyncScript {
    let (schema, table) = split_object_ref(target_engine, target_object_ref.trim());
    let qualified_target = quote_qualified(target_engine, schema, table);

    let writable_cols: Vec<(usize, &AlignedColumn)> = diff
        .compared_columns
        .iter()
        .enumerate()
        .filter(|(_, col)| col.writable && !col.target_info.is_generated)
        .collect();

    let mut statements = Vec::new();
    let mut destructive_count = 0usize;
    let mut validation_issues = Vec::new();

    for entry in &diff.entries {
        if !entry.checked {
            continue;
        }
        match entry.status {
            DiffStatus::OnlySource => {
                if let Some(stmt) = compile_insert(
                    target_engine,
                    &qualified_target,
                    &writable_cols,
                    entry,
                    &mut validation_issues,
                ) {
                    statements.push(stmt);
                }
            }
            DiffStatus::Different => {
                if let Some(stmt) = compile_update(
                    diff,
                    target_engine,
                    &qualified_target,
                    entry,
                    &mut validation_issues,
                ) {
                    statements.push(stmt);
                }
            }
            DiffStatus::OnlyTarget => {
                if let Some(predicates) = build_key_predicates(
                    diff,
                    target_engine,
                    &entry.target_values,
                    &entry.key_display,
                    &mut validation_issues,
                ) {
                    statements.push(format!(
                        "DELETE FROM {qualified_target} WHERE {};",
                        predicates.join(" AND ")
                    ));
                    destructive_count += 1;
                }
            }
            DiffStatus::Identical => {}
        }
    }

    let wrap_tx = target_engine.spec().sql.is_some();
    let sql = if wrap_tx && statements.len() > 1 {
        format!("BEGIN;\n{}\nCOMMIT;", statements.join("\n"))
    } else {
        statements.join("\n")
    };

    CompiledSyncScript {
        statements,
        sql,
        wrap_tx,
        note: NOTE_TRANSACTIONAL,
        destructive_count,
        skipped_unsupported: 0,
        validation_issues,
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use manta_core::connection::{ConnectionConfig, EngineKind, EnvTag, ResolvedSecrets};
    use manta_core::driver::{ColumnInfo, DriverAdapter, ObjectSchema, Value};
    use manta_drivers::sqlite::SqliteDriver;
    use tempfile::TempDir;

    use super::*;
    use crate::compare::DiffStatus;
    use crate::compare::row_diff::{
        AlignedColumn, ROW_COMPARE_CAP, RowDiffEntry, RowDiffResult, fetch_and_diff_rows,
    };

    fn col(name: &str, data_type: &str, is_pk: bool) -> ColumnInfo {
        ColumnInfo {
            name: name.to_string(),
            data_type: data_type.to_string(),
            nullable: !is_pk,
            is_primary_key: is_pk,
            default_value: None,
            is_auto_generated: false,
            origin: None,
            is_generated: false,
            on_update_expr: None,
            enum_values: Vec::new(),
        }
    }

    fn gen_col(name: &str, data_type: &str) -> ColumnInfo {
        let mut c = col(name, data_type, false);
        c.is_generated = true;
        c
    }

    fn aligned(src: ColumnInfo, tgt: ColumnInfo, idx: usize) -> AlignedColumn {
        let writable = !tgt.is_generated;
        AlignedColumn {
            source_idx: idx,
            target_idx: idx,
            source_info: src,
            target_info: tgt,
            writable,
        }
    }

    async fn open_sqlite(dir: &Path, filename: &str) -> SqliteDriver {
        let mut cfg = ConnectionConfig::new(filename, EngineKind::Sqlite, EnvTag::Local);
        cfg.file_path = Some(dir.join(filename));
        SqliteDriver::connect(&cfg, &ResolvedSecrets::default())
            .await
            .expect("connect sqlite")
    }

    #[test]
    fn coerces_cross_engine_literals_for_pg_bool_json_and_decimal() {
        let pg_bool = col("active", "boolean", false);
        assert_eq!(
            coerce_and_format_literal(EngineKind::Postgres, &pg_bool, &Value::Int(1)),
            "TRUE"
        );
        assert_eq!(
            coerce_and_format_literal(EngineKind::Postgres, &pg_bool, &Value::Int(0)),
            "FALSE"
        );
        assert_eq!(
            coerce_and_format_literal(EngineKind::Postgres, &pg_bool, &Value::Bool(true)),
            "TRUE"
        );

        let sqlite_int = col("active", "integer", false);
        assert_eq!(
            coerce_and_format_literal(EngineKind::Sqlite, &sqlite_int, &Value::Bool(true)),
            "1"
        );
        assert_eq!(
            coerce_and_format_literal(EngineKind::Sqlite, &sqlite_int, &Value::Bool(false)),
            "0"
        );

        let mysql_tinyint = col("active", "tinyint(1)", false);
        assert_eq!(
            coerce_and_format_literal(EngineKind::MySql, &mysql_tinyint, &Value::Bool(true)),
            "1"
        );
        assert_eq!(
            coerce_and_format_literal(EngineKind::MariaDb, &mysql_tinyint, &Value::Bool(false)),
            "0"
        );

        let pg_num = col("price", "numeric(10,2)", false);
        let mysql_num = col("price", "decimal(10,2)", false);
        assert_eq!(
            coerce_and_format_literal(
                EngineKind::Postgres,
                &pg_num,
                &Value::Text("42.50".to_string()),
            ),
            "42.50"
        );
        assert_eq!(
            coerce_and_format_literal(
                EngineKind::MySql,
                &mysql_num,
                &Value::Text("42.50".to_string()),
            ),
            "42.50"
        );
        // Unvalidated / non-finite text must stay quoted, never injected bare.
        assert_eq!(
            coerce_and_format_literal(
                EngineKind::Postgres,
                &pg_num,
                &Value::Text("42.50; DROP TABLE t".to_string()),
            ),
            "'42.50; DROP TABLE t'"
        );
        assert_eq!(
            coerce_and_format_literal(
                EngineKind::Postgres,
                &pg_num,
                &Value::Text("NaN".to_string()),
            ),
            "'NaN'"
        );

        let sqlite_text = col("payload", "text", false);
        assert_eq!(
            coerce_and_format_literal(
                EngineKind::Sqlite,
                &sqlite_text,
                &Value::Text("42.50".to_string()),
            ),
            "'42.50'"
        );
        assert_eq!(
            coerce_and_format_literal(
                EngineKind::Sqlite,
                &sqlite_text,
                &Value::Json(serde_json::json!({"a": 1})),
            ),
            "'{\"a\":1}'"
        );

        let pg_jsonb = col("payload", "jsonb", false);
        assert_eq!(
            coerce_and_format_literal(
                EngineKind::Postgres,
                &pg_jsonb,
                &Value::Text("{\"a\": 1}".to_string()),
            ),
            "'{\"a\":1}'"
        );
    }

    #[test]
    fn emits_insert_partial_update_and_delete_with_is_null_key() {
        let compared_columns = vec![
            aligned(col("id", "integer", true), col("id", "integer", true), 0),
            aligned(col("tag", "text", true), col("tag", "text", true), 1),
            aligned(col("name", "text", false), col("name", "text", false), 2),
            aligned(
                col("qty", "integer", false),
                col("qty", "integer", false),
                3,
            ),
            aligned(
                col("total", "integer", false),
                gen_col("total", "integer"),
                4,
            ),
        ];

        let diff = RowDiffResult {
            table_name: "orders".to_string(),
            source_engine: EngineKind::Postgres,
            target_engine: EngineKind::Postgres,
            source_schema: Some("public".to_string()),
            target_schema: Some("public".to_string()),
            key_columns: vec!["id".to_string(), "tag".to_string()],
            key_col_indices: vec![0, 1],
            compared_columns,
            source_only_columns: Vec::new(),
            target_only_columns: Vec::new(),
            entries: vec![
                // OnlySource -> INSERT covering only writable columns (no `total`)
                RowDiffEntry {
                    key_display: "1 | a".to_string(),
                    status: DiffStatus::OnlySource,
                    checked: true,
                    source_values: vec![
                        Value::Int(1),
                        Value::Text("a".into()),
                        Value::Text("alpha".into()),
                        Value::Int(10),
                        Value::Int(100),
                    ],
                    target_values: Vec::new(),
                    changed_col_indices: Vec::new(),
                },
                // Different with one writable changed col + one generated changed col -> UPDATE only writable changed col (`qty`)
                RowDiffEntry {
                    key_display: "2 | b".to_string(),
                    status: DiffStatus::Different,
                    checked: true,
                    source_values: vec![
                        Value::Int(2),
                        Value::Text("b".into()),
                        Value::Text("beta".into()),
                        Value::Int(25),
                        Value::Int(250),
                    ],
                    target_values: vec![
                        Value::Int(2),
                        Value::Text("b".into()),
                        Value::Text("beta".into()),
                        Value::Int(20),
                        Value::Int(200),
                    ],
                    changed_col_indices: vec![3, 4],
                },
                // Different where ONLY generated column differs -> skipped
                RowDiffEntry {
                    key_display: "3 | c".to_string(),
                    status: DiffStatus::Different,
                    checked: true,
                    source_values: vec![
                        Value::Int(3),
                        Value::Text("c".into()),
                        Value::Text("gamma".into()),
                        Value::Int(30),
                        Value::Int(301),
                    ],
                    target_values: vec![
                        Value::Int(3),
                        Value::Text("c".into()),
                        Value::Text("gamma".into()),
                        Value::Int(30),
                        Value::Int(300),
                    ],
                    changed_col_indices: vec![4],
                },
                // OnlyTarget with NULL key column -> DELETE with IS NULL
                RowDiffEntry {
                    key_display: "4 | NULL".to_string(),
                    status: DiffStatus::OnlyTarget,
                    checked: true,
                    source_values: Vec::new(),
                    target_values: vec![
                        Value::Int(4),
                        Value::Null,
                        Value::Text("delta".into()),
                        Value::Int(40),
                        Value::Int(400),
                    ],
                    changed_col_indices: Vec::new(),
                },
                // Unchecked OnlyTarget -> ignored, does not increment destructive_count
                RowDiffEntry {
                    key_display: "5 | e".to_string(),
                    status: DiffStatus::OnlyTarget,
                    checked: false,
                    source_values: Vec::new(),
                    target_values: vec![
                        Value::Int(5),
                        Value::Text("e".into()),
                        Value::Text("epsilon".into()),
                        Value::Int(50),
                        Value::Int(500),
                    ],
                    changed_col_indices: Vec::new(),
                },
                // Identical -> ignored
                RowDiffEntry {
                    key_display: "6 | f".to_string(),
                    status: DiffStatus::Identical,
                    checked: false,
                    source_values: vec![
                        Value::Int(6),
                        Value::Text("f".into()),
                        Value::Text("zeta".into()),
                        Value::Int(60),
                        Value::Int(600),
                    ],
                    target_values: vec![
                        Value::Int(6),
                        Value::Text("f".into()),
                        Value::Text("zeta".into()),
                        Value::Int(60),
                        Value::Int(600),
                    ],
                    changed_col_indices: Vec::new(),
                },
            ],
            source_rows_read: 4,
            target_rows_read: 5,
            source_truncated: false,
            target_truncated: false,
            duplicate_source_keys: 0,
            duplicate_target_keys: 0,
        };

        let pg_script = compile_row_sync(&diff, EngineKind::Postgres, "public.orders");
        assert!(pg_script.wrap_tx);
        assert!(pg_script.validation_issues.is_empty());
        assert_eq!(pg_script.destructive_count, 1);
        assert_eq!(
            pg_script.statements,
            vec![
                r#"INSERT INTO "public"."orders" ("id", "tag", "name", "qty") VALUES (1, 'a', 'alpha', 10);"#,
                r#"UPDATE "public"."orders" SET "qty" = 25 WHERE "id" = 2 AND "tag" = 'b';"#,
                r#"DELETE FROM "public"."orders" WHERE "id" = 4 AND "tag" IS NULL;"#,
            ]
        );
        assert!(pg_script.sql.starts_with("BEGIN;\n"));
        assert!(pg_script.sql.ends_with("\nCOMMIT;"));

        for engine in [
            EngineKind::Postgres,
            EngineKind::Sqlite,
            EngineKind::MySql,
            EngineKind::MariaDb,
        ] {
            let s = compile_row_sync(&diff, engine, "orders");
            assert!(s.wrap_tx, "expected wrap_tx=true for {engine:?}");
            assert_eq!(s.destructive_count, 1);
            assert_eq!(s.statements.len(), 3);
        }

        let mysql_script = compile_row_sync(&diff, EngineKind::MySql, "orders");
        assert_eq!(
            mysql_script.statements[0],
            "INSERT INTO `orders` (`id`, `tag`, `name`, `qty`) VALUES (1, 'a', 'alpha', 10);"
        );
        assert_eq!(
            mysql_script.statements[2],
            "DELETE FROM `orders` WHERE `id` = 4 AND `tag` IS NULL;"
        );

        // OnlySource is skipped when no writable columns exist.
        let gen_only_diff = RowDiffResult {
            table_name: "gen_only".to_string(),
            source_engine: EngineKind::Sqlite,
            target_engine: EngineKind::Sqlite,
            source_schema: None,
            target_schema: None,
            key_columns: vec!["c".to_string()],
            key_col_indices: vec![0],
            compared_columns: vec![aligned(
                col("c", "integer", true),
                gen_col("c", "integer"),
                0,
            )],
            source_only_columns: Vec::new(),
            target_only_columns: Vec::new(),
            entries: vec![RowDiffEntry {
                key_display: "1".to_string(),
                status: DiffStatus::OnlySource,
                checked: true,
                source_values: vec![Value::Int(1)],
                target_values: Vec::new(),
                changed_col_indices: Vec::new(),
            }],
            source_rows_read: 1,
            target_rows_read: 0,
            source_truncated: false,
            target_truncated: false,
            duplicate_source_keys: 0,
            duplicate_target_keys: 0,
        };
        let gen_script = compile_row_sync(&gen_only_diff, EngineKind::Sqlite, "gen_only");
        assert!(gen_script.is_empty());
        assert!(gen_script.validation_issues.is_empty());
    }

    #[test]
    fn preview_sql_truncates_large_statement_list_without_losing_full_statements() {
        let compared_columns = vec![
            aligned(col("id", "integer", true), col("id", "integer", true), 0),
            aligned(col("name", "text", false), col("name", "text", false), 1),
        ];
        let entries = (1..=350)
            .map(|i| RowDiffEntry {
                key_display: i.to_string(),
                status: DiffStatus::OnlySource,
                checked: true,
                source_values: vec![Value::Int(i), Value::Text(format!("row_{i}"))],
                target_values: Vec::new(),
                changed_col_indices: Vec::new(),
            })
            .collect();

        let diff = RowDiffResult {
            table_name: "items".to_string(),
            source_engine: EngineKind::Sqlite,
            target_engine: EngineKind::Sqlite,
            source_schema: None,
            target_schema: None,
            key_columns: vec!["id".to_string()],
            key_col_indices: vec![0],
            compared_columns,
            source_only_columns: Vec::new(),
            target_only_columns: Vec::new(),
            entries,
            source_rows_read: 350,
            target_rows_read: 0,
            source_truncated: false,
            target_truncated: false,
            duplicate_source_keys: 0,
            duplicate_target_keys: 0,
        };

        let script = compile_row_sync(&diff, EngineKind::Sqlite, "items");
        assert_eq!(script.statements.len(), 350);
        let (preview, remaining) = script.preview_sql(100);
        assert_eq!(remaining, 250);
        assert_eq!(preview.lines().count(), 100);
        assert!(script.sql.contains("row_350"));
    }

    #[tokio::test]
    async fn sqlite_e2e_apply_row_sync_reconciles_target_table() {
        let dir = TempDir::new().unwrap();
        let src_drv = open_sqlite(dir.path(), "src.db").await;
        let tgt_drv = open_sqlite(dir.path(), "tgt.db").await;

        let ddl = "CREATE TABLE items (
            id INTEGER PRIMARY KEY,
            name TEXT NOT NULL,
            price NUMERIC(10,2),
            active INTEGER NOT NULL
        );";
        src_drv.execute_write("main", ddl).await.unwrap();
        tgt_drv.execute_write("main", ddl).await.unwrap();

        src_drv
            .execute_write(
                "main",
                "INSERT INTO items (id, name, price, active) VALUES
                    (1, 'identical', 10.50, 1),
                    (2, 'updated', 22.75, 0),
                    (3, 'only_src', 33.00, 1);",
            )
            .await
            .unwrap();
        tgt_drv
            .execute_write(
                "main",
                "INSERT INTO items (id, name, price, active) VALUES
                    (1, 'identical', 10.50, 1),
                    (2, 'stale', 20.00, 1),
                    (4, 'only_tgt', 44.00, 0);",
            )
            .await
            .unwrap();

        let src_schema: ObjectSchema = src_drv
            .get_schema("main", Some("items"))
            .await
            .unwrap()
            .objects
            .into_iter()
            .next()
            .unwrap();
        let tgt_schema: ObjectSchema = tgt_drv
            .get_schema("main", Some("items"))
            .await
            .unwrap()
            .objects
            .into_iter()
            .next()
            .unwrap();

        let mut diff = fetch_and_diff_rows(
            &src_drv,
            "main",
            EngineKind::Sqlite,
            &src_schema,
            &tgt_drv,
            "main",
            EngineKind::Sqlite,
            &tgt_schema,
            &["id".to_string()],
            None,
            ROW_COMPARE_CAP,
        )
        .await
        .unwrap();

        diff.select_all();
        let script = compile_row_sync(&diff, EngineKind::Sqlite, "items");
        assert!(script.validation_issues.is_empty());
        assert_eq!(script.destructive_count, 1);
        assert_eq!(script.statements.len(), 3);

        tgt_drv
            .execute_script("main", &script.statements, script.wrap_tx, None)
            .await
            .unwrap();

        let after = fetch_and_diff_rows(
            &src_drv,
            "main",
            EngineKind::Sqlite,
            &src_schema,
            &tgt_drv,
            "main",
            EngineKind::Sqlite,
            &tgt_schema,
            &["id".to_string()],
            None,
            ROW_COMPARE_CAP,
        )
        .await
        .unwrap();

        let counts = after.counts();
        assert_eq!(counts.only_source, 0);
        assert_eq!(counts.different, 0);
        assert_eq!(counts.only_target, 0);
        assert_eq!(counts.identical, 3);
    }
}
