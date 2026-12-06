//! GPUI-free cross-database / cross-engine table Copy & Transfer engine:
//! - maps column types across PostgreSQL, MySQL/MariaDB, SQLite, and DuckDB with explicit
//!   warnings for lossy conversions (e.g. ENUM -> VARCHAR, arrays -> TEXT/JSONB);
//! - compiles `CREATE TABLE` DDL for the target dialect;
//! - streams source rows in batches via `DriverAdapter::stream_read` and inserts them into the
//!   target via `DriverAdapter::execute_write` with progress & cancellation support.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use manta_core::connection::{AccessMode, EngineKind, EnvTag};
use manta_core::driver::{DriverAdapter, ObjectSchema, ReadBatch, ReadSource};
use manta_drivers::sql_util::{quote_ident, quote_qualified};
use tokio::sync::mpsc;

use crate::export::value_text::{is_exact_number_type, sql_literal};
use crate::grid::split_object_ref;

/// Rows read per source stream batch.
pub const TRANSFER_READ_BATCH: usize = 500;
/// Rows grouped per `INSERT INTO ... VALUES (...), (...)` statement on the target.
pub const TRANSFER_INSERT_BATCH: usize = 100;

/// Result of mapping one source column type to the target engine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MappedType {
    pub target_type: String,
    pub warning: Option<String>,
}

/// One column in the generated transfer plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MappedColumn {
    pub name: String,
    pub source_type: String,
    pub target_type: String,
    pub nullable: bool,
    pub is_primary_key: bool,
    pub warning: Option<String>,
}

/// Previewable DDL + column type conversions + warnings for a table transfer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransferPlan {
    pub create_ddl: String,
    pub columns: Vec<MappedColumn>,
    pub warnings: Vec<String>,
}

/// Whether two engines share the same native DDL type system.
pub fn same_type_family(src: EngineKind, dst: EngineKind) -> bool {
    src == dst
        || matches!(
            (src, dst),
            (EngineKind::MySql, EngineKind::MariaDb) | (EngineKind::MariaDb, EngineKind::MySql)
        )
}

/// Maps `source_type` from `src_engine` to `dst_engine`, returning a warning when constraints or
/// precision may be narrowed/lost.
pub fn map_column_type(
    src_engine: EngineKind,
    dst_engine: EngineKind,
    source_type: &str,
) -> MappedType {
    let trimmed = source_type.trim();
    if same_type_family(src_engine, dst_engine) && !trimmed.is_empty() {
        return MappedType {
            target_type: trimmed.to_string(),
            warning: None,
        };
    }

    let lower = trimmed.to_ascii_lowercase();
    let base = lower.split('(').next().unwrap_or("").trim();

    // Array types (PostgreSQL `text[]`, `int4[]`, `_int4`, or DuckDB `INTEGER[]`).
    if lower.ends_with("[]") || lower.starts_with('_') || base == "array" {
        let target = match dst_engine {
            EngineKind::Postgres => "JSONB",
            EngineKind::MySql | EngineKind::MariaDb => "JSON",
            EngineKind::Sqlite => "TEXT",
            EngineKind::DuckDb => "JSON",
            _ => "TEXT",
        };
        return MappedType {
            target_type: target.into(),
            warning: Some(format!(
                "Array type `{trimmed}` mapped to `{target}` (serialized as JSON/text)"
            )),
        };
    }

    // ENUM / SET types.
    if base == "enum" || base == "set" {
        let target = match dst_engine {
            EngineKind::Postgres | EngineKind::MySql | EngineKind::MariaDb => "VARCHAR(255)",
            EngineKind::Sqlite | EngineKind::DuckDb => "TEXT",
            _ => "VARCHAR(255)",
        };
        return MappedType {
            target_type: target.into(),
            warning: Some(format!(
                "`{trimmed}` mapped to `{target}` — allowed values constraint not preserved"
            )),
        };
    }

    // Booleans.
    if matches!(base, "bool" | "boolean") || lower == "tinyint(1)" {
        let target = match dst_engine {
            EngineKind::Postgres | EngineKind::DuckDb => "BOOLEAN",
            EngineKind::MySql | EngineKind::MariaDb => "TINYINT(1)",
            EngineKind::Sqlite => "INTEGER",
            _ => "BOOLEAN",
        };
        return MappedType {
            target_type: target.into(),
            warning: None,
        };
    }

    // Integers.
    if matches!(
        base,
        "int" | "integer" | "int2" | "int4" | "int8" | "smallint" | "mediumint" | "bigint"
            | "tinyint" | "serial" | "bigserial" | "smallserial" | "hugeint" | "ubigint"
            | "uinteger"
    ) || base.starts_with("int ")
        || base.starts_with("bigint ")
    {
        let is_big = matches!(
            base,
            "int8" | "bigint" | "bigserial" | "hugeint" | "ubigint"
        ) || base.starts_with("bigint");
        let target = match (dst_engine, is_big) {
            (EngineKind::Sqlite, _) => "INTEGER",
            (_, true) => "BIGINT",
            (_, false) => "INTEGER",
        };
        return MappedType {
            target_type: target.into(),
            warning: None,
        };
    }

    // Exact decimals / numerics.
    if matches!(base, "numeric" | "decimal" | "newdecimal" | "money") {
        let target = match dst_engine {
            EngineKind::Sqlite => "REAL",
            EngineKind::Postgres | EngineKind::DuckDb => {
                if lower.contains('(') && base != "money" {
                    return MappedType {
                        target_type: trimmed.to_ascii_uppercase(),
                        warning: None,
                    };
                }
                "NUMERIC"
            }
            EngineKind::MySql | EngineKind::MariaDb => {
                if lower.contains('(') && base != "money" {
                    return MappedType {
                        target_type: trimmed.to_ascii_uppercase(),
                        warning: None,
                    };
                }
                "DECIMAL(38, 10)"
            }
            _ => "NUMERIC",
        };
        let warning = (dst_engine == EngineKind::Sqlite).then(|| {
            format!("Exact decimal `{trimmed}` mapped to SQLite `REAL` (floating-point)")
        });
        return MappedType {
            target_type: target.into(),
            warning,
        };
    }

    // Floating-point numbers.
    if matches!(
        base,
        "float" | "float4" | "float8" | "double" | "double precision" | "real"
    ) {
        let target = match dst_engine {
            EngineKind::Postgres | EngineKind::DuckDb => "DOUBLE PRECISION",
            EngineKind::MySql | EngineKind::MariaDb => "DOUBLE",
            EngineKind::Sqlite => "REAL",
            _ => "DOUBLE PRECISION",
        };
        return MappedType {
            target_type: target.into(),
            warning: None,
        };
    }

    // JSON / JSONB.
    if matches!(base, "json" | "jsonb") {
        let target = match dst_engine {
            EngineKind::Postgres => "JSONB",
            EngineKind::MySql | EngineKind::MariaDb | EngineKind::DuckDb => "JSON",
            EngineKind::Sqlite => "TEXT",
            _ => "TEXT",
        };
        return MappedType {
            target_type: target.into(),
            warning: None,
        };
    }

    // Binary / BLOB.
    if matches!(
        base,
        "bytea" | "blob" | "tinyblob" | "mediumblob" | "longblob" | "binary" | "varbinary"
    ) {
        let target = match dst_engine {
            EngineKind::Postgres => "BYTEA",
            EngineKind::MySql | EngineKind::MariaDb => "LONGBLOB",
            EngineKind::Sqlite | EngineKind::DuckDb => "BLOB",
            _ => "BLOB",
        };
        return MappedType {
            target_type: target.into(),
            warning: None,
        };
    }

    // UUID.
    if base == "uuid" {
        let target = match dst_engine {
            EngineKind::Postgres | EngineKind::DuckDb => "UUID",
            EngineKind::MySql | EngineKind::MariaDb => "CHAR(36)",
            EngineKind::Sqlite => "TEXT",
            _ => "VARCHAR(36)",
        };
        return MappedType {
            target_type: target.into(),
            warning: None,
        };
    }

    // Date / Time / Timestamp.
    if base == "date" {
        let target = match dst_engine {
            EngineKind::Sqlite => "TEXT",
            _ => "DATE",
        };
        return MappedType {
            target_type: target.into(),
            warning: None,
        };
    }
    if base.starts_with("timestamp") || base == "datetime" || base == "timestamptz" {
        let has_tz = lower.contains("with time zone") || base == "timestamptz";
        let target = match (dst_engine, has_tz) {
            (EngineKind::Postgres, true) => "TIMESTAMPTZ",
            (EngineKind::Postgres, false) => "TIMESTAMP",
            (EngineKind::MySql | EngineKind::MariaDb, _) => "DATETIME",
            (EngineKind::Sqlite, _) => "TEXT",
            (EngineKind::DuckDb, true) => "TIMESTAMPTZ",
            (EngineKind::DuckDb, false) => "TIMESTAMP",
            _ => "TIMESTAMP",
        };
        let warning = (has_tz && matches!(dst_engine, EngineKind::MySql | EngineKind::MariaDb))
            .then(|| format!("`{trimmed}` mapped to `DATETIME` (timezone offset not stored)"));
        return MappedType {
            target_type: target.into(),
            warning,
        };
    }
    if base.starts_with("time") {
        let target = match dst_engine {
            EngineKind::Sqlite => "TEXT",
            _ => "TIME",
        };
        return MappedType {
            target_type: target.into(),
            warning: None,
        };
    }

    // Text / Strings (default fallback).
    if matches!(
        base,
        "text"
            | "varchar"
            | "character varying"
            | "char"
            | "character"
            | "bpchar"
            | "tinytext"
            | "mediumtext"
            | "longtext"
            | "citext"
            | "clob"
            | "nvarchar"
            | "string"
    ) || trimmed.is_empty()
    {
        return MappedType {
            target_type: "TEXT".into(),
            warning: None,
        };
    }

    // Unknown engine-specific type (e.g. PostGIS geometry, PG inet/tsvector): safe TEXT fallback.
    MappedType {
        target_type: "TEXT".into(),
        warning: Some(format!(
            "Unrecognized type `{trimmed}` mapped to `TEXT` on {dst_engine:?}"
        )),
    }
}

/// Builds the target `CREATE TABLE` DDL, mapped columns, and conversion warnings for copying
/// `source` from `src_engine` to `dst_engine`.
pub fn build_transfer_plan(
    source: &ObjectSchema,
    src_engine: EngineKind,
    dst_engine: EngineKind,
    target_table_ref: &str,
    if_not_exists: bool,
) -> Result<TransferPlan, String> {
    let target_trimmed = target_table_ref.trim();
    if target_trimmed.is_empty() {
        return Err("Enter a target table name.".into());
    }
    let writable_cols: Vec<_> = source.columns.iter().filter(|c| !c.is_generated).collect();
    if writable_cols.is_empty() {
        return Err("Source table has no writable columns to copy.".into());
    }

    let mut columns = Vec::with_capacity(writable_cols.len());
    let mut warnings = Vec::new();
    let skipped_generated = source.columns.len() - writable_cols.len();
    if skipped_generated > 0 {
        warnings.push(format!(
            "Skipped {skipped_generated} generated column(s) — only writable columns are copied."
        ));
    }

    let mut col_defs = Vec::with_capacity(writable_cols.len());
    let mut pk_cols = Vec::new();
    for col in writable_cols {
        let mapped = map_column_type(src_engine, dst_engine, &col.data_type);
        if let Some(w) = &mapped.warning {
            warnings.push(format!("{}: {w}", col.name));
        }
        let mut def = format!("  {} {}", quote_ident(dst_engine, &col.name), mapped.target_type);
        if !col.nullable {
            def.push_str(" NOT NULL");
        }
        col_defs.push(def);
        if col.is_primary_key {
            pk_cols.push(quote_ident(dst_engine, &col.name));
        }
        columns.push(MappedColumn {
            name: col.name.clone(),
            source_type: col.data_type.clone(),
            target_type: mapped.target_type,
            nullable: col.nullable,
            is_primary_key: col.is_primary_key,
            warning: mapped.warning,
        });
    }
    if !pk_cols.is_empty() {
        col_defs.push(format!("  PRIMARY KEY ({})", pk_cols.join(", ")));
    }

    let (schema, name) = split_object_ref(dst_engine, target_trimmed);
    let qualified = quote_qualified(dst_engine, schema, name);
    let ine = if if_not_exists { "IF NOT EXISTS " } else { "" };
    let create_ddl = format!("CREATE TABLE {ine}{qualified} (\n{}\n);", col_defs.join(",\n"));

    Ok(TransferPlan {
        create_ddl,
        columns,
        warnings,
    })
}

/// Validates safety rules before executing a table transfer.
#[allow(clippy::too_many_arguments)]
pub fn validate_transfer_target(
    src_conn_id: &str,
    src_db: &str,
    src_object: &str,
    dst_conn_id: &str,
    dst_db: &str,
    dst_object: &str,
    dst_access: AccessMode,
    dst_env: EnvTag,
    prod_confirm: &str,
    create_table: bool,
    copy_data: bool,
) -> Result<(), String> {
    if !create_table && !copy_data {
        return Err("Select at least one of 'Create table' or 'Copy data'.".into());
    }
    if dst_access == AccessMode::ReadOnly {
        return Err("Target connection is read-only.".into());
    }
    if dst_db.trim().is_empty() {
        return Err("Select a target database.".into());
    }
    if dst_object.trim().is_empty() {
        return Err("Enter a target table name.".into());
    }
    if src_conn_id == dst_conn_id
        && src_db == dst_db
        && src_object.eq_ignore_ascii_case(dst_object.trim())
    {
        return Err("Target table cannot be the exact same table as the source.".into());
    }
    if dst_env == EnvTag::Prod && prod_confirm.trim() != dst_db.trim() {
        return Err(format!("Type target database name `{dst_db}` to confirm."));
    }
    Ok(())
}

/// Live progress and cancellation handle for a running transfer.
#[derive(Clone, Default)]
pub struct TransferProgress {
    pub copied_rows: Arc<AtomicU64>,
    pub cancel: Arc<AtomicBool>,
}

/// Outcome of a completed table transfer.
#[derive(Debug, Clone)]
pub struct TransferSummary {
    pub rows_copied: u64,
    pub created_table: bool,
    pub elapsed: Duration,
}

/// Parameters for [`run_table_transfer`].
pub struct TransferRequest {
    pub src_driver: Arc<dyn DriverAdapter>,
    pub src_database: String,
    pub src_object: String,
    pub dst_driver: Arc<dyn DriverAdapter>,
    pub dst_engine: EngineKind,
    pub dst_database: String,
    pub dst_object: String,
    pub plan: TransferPlan,
    pub create_table: bool,
    pub copy_data: bool,
}

/// Executes a table transfer: creates the target table (if enabled) and streams source rows into
/// the target in batched `INSERT` statements.
pub async fn run_table_transfer(
    req: TransferRequest,
    progress: TransferProgress,
) -> Result<TransferSummary, String> {
    let start = Instant::now();
    if req.create_table {
        if progress.cancel.load(Ordering::SeqCst) {
            return Err("Transfer cancelled.".into());
        }
        req.dst_driver
            .execute_write(&req.dst_database, &req.plan.create_ddl)
            .await
            .map_err(|e| format!("Failed to create target table: {e}"))?;
    }

    if !req.copy_data {
        return Ok(TransferSummary {
            rows_copied: 0,
            created_table: req.create_table,
            elapsed: start.elapsed(),
        });
    }

    let (dst_schema, dst_name) = split_object_ref(req.dst_engine, req.dst_object.trim());
    let dst_qualified = quote_qualified(req.dst_engine, dst_schema, dst_name);

    let (tx, mut rx) = mpsc::channel::<ReadBatch>(4);
    let src_driver = req.src_driver.clone();
    let src_db = req.src_database.clone();
    let src_obj = req.src_object.clone();
    let read_task = tokio::spawn(async move {
        src_driver
            .stream_read(
                &src_db,
                ReadSource::Object {
                    object: src_obj,
                    filter: None,
                    sort: Vec::new(),
                },
                TRANSFER_READ_BATCH,
                tx,
            )
            .await
    });

    let target_col_names: Vec<String> = req.plan.columns.iter().map(|c| c.name.clone()).collect();
    let target_exact_flags: Vec<bool> = req
        .plan
        .columns
        .iter()
        .map(|c| is_exact_number_type(&c.target_type))
        .collect();
    let quoted_target_cols: Vec<String> = target_col_names
        .iter()
        .map(|c| quote_ident(req.dst_engine, c))
        .collect();
    let cols_clause = quoted_target_cols.join(", ");

    let mut col_indices: Option<Vec<usize>> = None;
    let mut rows_copied = 0u64;
    let mut write_err: Option<String> = None;

    while let Some(batch) = rx.recv().await {
        if progress.cancel.load(Ordering::SeqCst) {
            write_err = Some("Transfer cancelled.".into());
            break;
        }
        let rows = match batch {
            ReadBatch::Columns(cols) => {
                let indices: Vec<usize> = target_col_names
                    .iter()
                    .filter_map(|name| {
                        cols.iter()
                            .position(|c| c.name.eq_ignore_ascii_case(name))
                    })
                    .collect();
                if indices.len() != target_col_names.len() {
                    write_err = Some("Source stream columns did not match table schema.".into());
                    break;
                }
                col_indices = Some(indices);
                continue;
            }
            ReadBatch::Rows(rows) => rows,
        };
        let Some(indices) = col_indices.as_ref() else {
            write_err = Some("Source stream sent rows before columns.".into());
            break;
        };
        for chunk in rows.chunks(TRANSFER_INSERT_BATCH) {
            if progress.cancel.load(Ordering::SeqCst) {
                write_err = Some("Transfer cancelled.".into());
                break;
            }
            let mut sql = format!("INSERT INTO {dst_qualified} ({cols_clause}) VALUES ");
            for (ri, row) in chunk.iter().enumerate() {
                if ri > 0 {
                    sql.push_str(", ");
                }
                sql.push('(');
                for (ci, &src_idx) in indices.iter().enumerate() {
                    if ci > 0 {
                        sql.push_str(", ");
                    }
                    let val = row.get(src_idx).unwrap_or(&manta_core::driver::Value::Null);
                    sql.push_str(&sql_literal(req.dst_engine, val, target_exact_flags[ci]));
                }
                sql.push(')');
            }
            sql.push(';');
            if let Err(e) = req.dst_driver.execute_write(&req.dst_database, &sql).await {
                write_err = Some(format!(
                    "Failed after copying {rows_copied} row(s): {e}"
                ));
                break;
            }
            rows_copied += chunk.len() as u64;
            progress.copied_rows.store(rows_copied, Ordering::Relaxed);
        }
        if write_err.is_some() {
            break;
        }
    }
    drop(rx);

    let read_res = read_task
        .await
        .map_err(|e| format!("Source read task failed: {e}"))?;
    if let Some(err) = write_err {
        return Err(err);
    }
    read_res.map_err(|e| format!("Source read failed: {e}"))?;

    Ok(TransferSummary {
        rows_copied,
        created_table: req.create_table,
        elapsed: start.elapsed(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use manta_core::driver::ColumnInfo;

    fn col(name: &str, ty: &str, nullable: bool, pk: bool) -> ColumnInfo {
        ColumnInfo {
            name: name.into(),
            data_type: ty.into(),
            nullable,
            is_primary_key: pk,
            default_value: None,
            is_auto_generated: false,
            origin: None,
            is_generated: false,
            on_update_expr: None,
            enum_values: Vec::new(),
        }
    }

    #[test]
    fn cross_engine_type_mapping_and_warnings() {
        let e = map_column_type(
            EngineKind::MariaDb,
            EngineKind::Postgres,
            "enum('open','closed')",
        );
        assert_eq!(e.target_type, "VARCHAR(255)");
        assert!(e.warning.is_some());

        let jb = map_column_type(EngineKind::Postgres, EngineKind::MySql, "jsonb");
        assert_eq!(jb.target_type, "JSON");
        assert!(jb.warning.is_none());

        let arr = map_column_type(EngineKind::Postgres, EngineKind::Sqlite, "text[]");
        assert_eq!(arr.target_type, "TEXT");
        assert!(arr.warning.is_some());

        // Same family keeps exact type without warning.
        let same = map_column_type(
            EngineKind::MySql,
            EngineKind::MariaDb,
            "enum('a','b')",
        );
        assert_eq!(same.target_type, "enum('a','b')");
        assert!(same.warning.is_none());
    }

    #[test]
    fn build_transfer_plan_generates_valid_target_ddl() {
        let schema = ObjectSchema {
            schema: Some("public".into()),
            name: "users".into(),
            kind: "table".into(),
            columns: vec![
                col("id", "int8", false, true),
                col("email", "varchar(255)", false, false),
                col("meta", "jsonb", true, false),
            ],
            indexes: vec![],
            foreign_keys: vec![],
        };
        let plan = build_transfer_plan(
            &schema,
            EngineKind::Postgres,
            EngineKind::Sqlite,
            "users_copy",
            true,
        )
        .unwrap();
        assert!(plan.create_ddl.contains("CREATE TABLE IF NOT EXISTS \"users_copy\""));
        assert!(plan.create_ddl.contains("\"id\" INTEGER NOT NULL"));
        assert!(plan.create_ddl.contains("\"meta\" TEXT"));
        assert!(plan.create_ddl.contains("PRIMARY KEY (\"id\")"));
    }

    #[test]
    fn safety_guards_block_readonly_self_and_unconfirmed_prod() {
        assert!(
            validate_transfer_target(
                "c1", "db", "users", "c2", "db", "users",
                AccessMode::ReadOnly, EnvTag::Local, "", true, true
            )
            .is_err()
        );
        assert!(
            validate_transfer_target(
                "c1", "db", "users", "c1", "db", "users",
                AccessMode::AutoApprove, EnvTag::Local, "", true, true
            )
            .is_err()
        );
        assert!(
            validate_transfer_target(
                "c1", "db", "users", "c2", "prod_db", "users",
                AccessMode::AutoApprove, EnvTag::Prod, "wrong", true, true
            )
            .is_err()
        );
        assert!(
            validate_transfer_target(
                "c1", "db", "users", "c2", "prod_db", "users",
                AccessMode::AutoApprove, EnvTag::Prod, "prod_db", true, true
            )
            .is_ok()
        );
    }

    #[tokio::test]
    async fn live_sqlite_to_sqlite_table_transfer_copies_schema_and_rows() {
        let dir = tempfile::tempdir().unwrap();
        let src_path = dir.path().join("src.db");
        let dst_path = dir.path().join("dst.db");

        let mut src_cfg =
            manta_core::connection::ConnectionConfig::new("src", EngineKind::Sqlite, EnvTag::Local);
        src_cfg.file_path = Some(src_path);
        let mut dst_cfg =
            manta_core::connection::ConnectionConfig::new("dst", EngineKind::Sqlite, EnvTag::Local);
        dst_cfg.file_path = Some(dst_path);
        let secrets = manta_core::connection::ResolvedSecrets::default();

        let src_driver: Arc<dyn DriverAdapter> = Arc::new(
            manta_drivers::sqlite::SqliteDriver::connect(&src_cfg, &secrets)
                .await
                .unwrap(),
        );
        let dst_driver: Arc<dyn DriverAdapter> = Arc::new(
            manta_drivers::sqlite::SqliteDriver::connect(&dst_cfg, &secrets)
                .await
                .unwrap(),
        );

        src_driver
            .execute_write(
                "main",
                "CREATE TABLE items (id INTEGER PRIMARY KEY, name TEXT NOT NULL, note TEXT); \
                 INSERT INTO items VALUES (1, 'Alpha', 'hello'), (2, 'Beta', NULL);",
            )
            .await
            .unwrap();

        let schema = src_driver
            .get_schema("main", Some("items"))
            .await
            .unwrap()
            .objects
            .into_iter()
            .next()
            .unwrap();
        let plan = build_transfer_plan(
            &schema,
            EngineKind::Sqlite,
            EngineKind::Sqlite,
            "items_backup",
            true,
        )
        .unwrap();

        let progress = TransferProgress::default();
        let summary = run_table_transfer(
            TransferRequest {
                src_driver: src_driver.clone(),
                src_database: "main".into(),
                src_object: "items".into(),
                dst_driver: dst_driver.clone(),
                dst_engine: EngineKind::Sqlite,
                dst_database: "main".into(),
                dst_object: "items_backup".into(),
                plan,
                create_table: true,
                copy_data: true,
            },
            progress.clone(),
        )
        .await
        .unwrap();

        assert_eq!(summary.rows_copied, 2);
        assert!(summary.created_table);
        let res = dst_driver
            .execute_read("main", "SELECT id, name, note FROM items_backup ORDER BY id", None)
            .await
            .unwrap();
        assert_eq!(res.rows.len(), 2);
        assert_eq!(res.rows[0][1], manta_core::driver::Value::Text("Alpha".into()));
        assert_eq!(res.rows[1][2], manta_core::driver::Value::Null);
    }
}
