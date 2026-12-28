//! GPUI-free cross-database / cross-engine table Copy & Transfer engine:
//! - maps column types across PostgreSQL, MySQL/MariaDB, SQLite, DuckDB, SQL Server, and
//!   ClickHouse via an O(N) `CanonicalType` + `TypeMapper` pipeline with explicit warnings for
//!   lossy conversions (e.g. ENUM -> VARCHAR, arrays -> TEXT/JSONB);
//! - compiles `CREATE TABLE` DDL for the target dialect;
//! - streams source rows in batches via `DriverAdapter::stream_read` and inserts them into the
//!   target via `DriverAdapter::execute_write` with progress & cancellation support.

use crate::i18n::tr;
use crate::trf;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use manta_core::connection::{AccessMode, EngineKind, EnvTag};
use manta_core::driver::{DriverAdapter, ObjectSchema, ReadBatch, ReadSource};
use manta_core::engine_spec::{DialectSupport, TypeFamilyGroup};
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
    matches!(
        (
            src.spec().sql.and_then(|s| s.type_family_group),
            dst.spec().sql.and_then(|s| s.type_family_group),
        ),
        (Some(a), Some(b)) if a == b
    )
}

/// Engine-independent intermediate column type for the O(N) cross-engine transfer pipeline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CanonicalType {
    Bool,
    SmallInt,
    Int,
    BigInt,
    Float,
    Double,
    Decimal {
        precision: Option<u16>,
        scale: Option<u16>,
    },
    Text,
    VarChar(Option<u32>),
    Char(Option<u32>),
    Binary,
    Date,
    Time,
    Timestamp {
        with_tz: bool,
    },
    Json {
        binary: bool,
    },
    Uuid,
    Array {
        element: Box<CanonicalType>,
    },
    Enum,
    Unknown(String),
}

/// Engine-specific target column type renderer used by [`map_column_type`].
pub trait TypeMapper: Send + Sync {
    /// Renders `canonical` (parsed from `original_raw`) into a target DDL type and optional
    /// lossy-conversion warning.
    fn render_type(&self, canonical: &CanonicalType, original_raw: &str) -> MappedType;
}

pub struct PostgresTypeMapper;
pub struct RedshiftTypeMapper;
pub struct MySqlTypeMapper;
pub struct OlapMySqlTypeMapper;
pub struct SqliteTypeMapper;
pub struct DuckDbTypeMapper;
pub struct MsSqlTypeMapper;
pub struct ClickHouseTypeMapper;
pub struct QuestDbTypeMapper;
pub struct TrinoTypeMapper;
pub struct DruidTypeMapper;
pub struct PinotTypeMapper;
pub struct SnowflakeTypeMapper;
pub struct BigQueryTypeMapper;
pub struct DatabricksTypeMapper;

static POSTGRES_TYPE_MAPPER: PostgresTypeMapper = PostgresTypeMapper;
static REDSHIFT_TYPE_MAPPER: RedshiftTypeMapper = RedshiftTypeMapper;
static MYSQL_TYPE_MAPPER: MySqlTypeMapper = MySqlTypeMapper;
static OLAP_MYSQL_TYPE_MAPPER: OlapMySqlTypeMapper = OlapMySqlTypeMapper;
static SQLITE_TYPE_MAPPER: SqliteTypeMapper = SqliteTypeMapper;
static DUCKDB_TYPE_MAPPER: DuckDbTypeMapper = DuckDbTypeMapper;
static MSSQL_TYPE_MAPPER: MsSqlTypeMapper = MsSqlTypeMapper;
static CLICKHOUSE_TYPE_MAPPER: ClickHouseTypeMapper = ClickHouseTypeMapper;
static QUESTDB_TYPE_MAPPER: QuestDbTypeMapper = QuestDbTypeMapper;
static TRINO_TYPE_MAPPER: TrinoTypeMapper = TrinoTypeMapper;
static DRUID_TYPE_MAPPER: DruidTypeMapper = DruidTypeMapper;
static PINOT_TYPE_MAPPER: PinotTypeMapper = PinotTypeMapper;
static SNOWFLAKE_TYPE_MAPPER: SnowflakeTypeMapper = SnowflakeTypeMapper;
static BIGQUERY_TYPE_MAPPER: BigQueryTypeMapper = BigQueryTypeMapper;
static DATABRICKS_TYPE_MAPPER: DatabricksTypeMapper = DatabricksTypeMapper;

/// Resolves the [`TypeMapper`] dialect implementation or explicit gap state for `engine`.
pub fn type_mapper(engine: EngineKind) -> DialectSupport<dyn TypeMapper> {
    match engine {
        EngineKind::Postgres => DialectSupport::Supported(&POSTGRES_TYPE_MAPPER),
        EngineKind::Redshift => DialectSupport::Supported(&REDSHIFT_TYPE_MAPPER),
        EngineKind::MySql | EngineKind::MariaDb => DialectSupport::Supported(&MYSQL_TYPE_MAPPER),
        EngineKind::Doris | EngineKind::StarRocks => {
            DialectSupport::Supported(&OLAP_MYSQL_TYPE_MAPPER)
        }
        EngineKind::Sqlite => DialectSupport::Supported(&SQLITE_TYPE_MAPPER),
        EngineKind::DuckDb => DialectSupport::Supported(&DUCKDB_TYPE_MAPPER),
        EngineKind::MsSql => DialectSupport::Supported(&MSSQL_TYPE_MAPPER),
        EngineKind::ClickHouse => DialectSupport::Supported(&CLICKHOUSE_TYPE_MAPPER),
        EngineKind::QuestDb => DialectSupport::Supported(&QUESTDB_TYPE_MAPPER),
        EngineKind::Trino | EngineKind::Presto | EngineKind::Athena => {
            DialectSupport::Supported(&TRINO_TYPE_MAPPER)
        }
        EngineKind::Druid => DialectSupport::Supported(&DRUID_TYPE_MAPPER),
        EngineKind::Pinot => DialectSupport::Supported(&PINOT_TYPE_MAPPER),
        EngineKind::Snowflake => DialectSupport::Supported(&SNOWFLAKE_TYPE_MAPPER),
        EngineKind::BigQuery => DialectSupport::Supported(&BIGQUERY_TYPE_MAPPER),
        EngineKind::Databricks => DialectSupport::Supported(&DATABRICKS_TYPE_MAPPER),
        EngineKind::MongoDb => {
            DialectSupport::NotApplicable("MongoDB is schemaless and has no SQL DDL types")
        }
        EngineKind::Redis | EngineKind::Valkey | EngineKind::KeyDb | EngineKind::Dragonfly => {
            DialectSupport::NotApplicable("A key-value engine has no SQL DDL types")
        }
    }
}

fn unwrap_outer_delims(trimmed: &str, open_ch: char, close_ch: char) -> Option<&str> {
    let open = trimmed.find(open_ch)?;
    let close = trimmed.rfind(close_ch)?;
    (close > open).then(|| trimmed[open + 1..close].trim())
}

fn unwrap_outer_parens(trimmed: &str) -> Option<&str> {
    unwrap_outer_delims(trimmed, '(', ')')
}

fn parse_first_paren_args(trimmed: &str) -> Option<&str> {
    let open = trimmed.find('(')?;
    let rest = &trimmed[open + 1..];
    let close = rest.find(')')?;
    Some(rest[..close].trim())
}

fn parse_single_u32_arg(trimmed: &str) -> Option<u32> {
    parse_first_paren_args(trimmed)?.parse::<u32>().ok()
}

fn parse_decimal_args(trimmed: &str) -> (Option<u16>, Option<u16>) {
    let Some(args) = parse_first_paren_args(trimmed) else {
        return (None, None);
    };
    let mut parts = args.split(',').map(|s| s.trim().parse::<u16>().ok());
    let precision = parts.next().flatten();
    let scale = parts.next().flatten();
    (precision, scale)
}

/// Parses a raw column type string from `src_engine` into an engine-independent [`CanonicalType`].
pub fn parse_canonical_type(src_engine: EngineKind, raw: &str) -> CanonicalType {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return CanonicalType::Text;
    }

    let lower = trimmed.to_ascii_lowercase();
    let base = lower.split(['(', '<']).next().unwrap_or("").trim();

    // Unwrap ClickHouse type modifiers (`Nullable(Int32)`, `LowCardinality(String)`).
    if matches!(base, "nullable" | "lowcardinality")
        && let Some(inner) = unwrap_outer_parens(trimmed)
    {
        return parse_canonical_type(src_engine, inner);
    }

    // Array types (PostgreSQL `text[]`/`_int4`, DuckDB `INTEGER[]`, ClickHouse `Array(String)`,
    // Doris/StarRocks `ARRAY<STRING>`).
    if let Some(inner) = trimmed.strip_suffix("[]") {
        let element = if inner.trim().is_empty() {
            CanonicalType::Text
        } else {
            parse_canonical_type(src_engine, inner)
        };
        return CanonicalType::Array {
            element: Box::new(element),
        };
    }
    if let Some(elem_raw) = trimmed.strip_prefix('_')
        && !elem_raw.is_empty()
    {
        return CanonicalType::Array {
            element: Box::new(parse_canonical_type(src_engine, elem_raw)),
        };
    }
    if base == "array" {
        let element = unwrap_outer_parens(trimmed)
            .or_else(|| unwrap_outer_delims(trimmed, '<', '>'))
            .map(|inner| parse_canonical_type(src_engine, inner))
            .unwrap_or(CanonicalType::Text);
        return CanonicalType::Array {
            element: Box::new(element),
        };
    }
    // Pinot multi-value array types (`INT_ARRAY`, `STRING_ARRAY`, `LONG_ARRAY`, ...).
    if let Some(elem_raw) = lower.strip_suffix("_array")
        && !elem_raw.is_empty()
    {
        return CanonicalType::Array {
            element: Box::new(parse_canonical_type(src_engine, elem_raw)),
        };
    }

    // Druid `COMPLEX<json>` maps cleanly to JSON; other Druid complex types remain Unknown.
    if base == "complex" {
        if unwrap_outer_delims(trimmed, '<', '>')
            .is_some_and(|inner| inner.eq_ignore_ascii_case("json"))
        {
            return CanonicalType::Json { binary: false };
        }
        return CanonicalType::Unknown(trimmed.to_string());
    }

    // ENUM / SET types.
    if matches!(base, "enum" | "set" | "enum8" | "enum16") {
        return CanonicalType::Enum;
    }

    // Booleans.
    if matches!(base, "bool" | "boolean")
        || lower == "tinyint(1)"
        || lower == "bit"
        || lower == "bit(1)"
    {
        return CanonicalType::Bool;
    }

    // Integers (`int8` is 8-bit in ClickHouse, 64-bit elsewhere).
    let is_clickhouse = src_engine
        .spec()
        .sql
        .and_then(|s| s.type_family_group)
        == Some(TypeFamilyGroup::ClickHouse);
    if base == "int8" {
        return if is_clickhouse {
            CanonicalType::SmallInt
        } else {
            CanonicalType::BigInt
        };
    }
    if matches!(
        base,
        "smallint"
            | "int2"
            | "smallserial"
            | "tinyint"
            | "int1"
            | "utinyint"
            | "int16"
            | "uint8"
            | "byte"
            | "short"
    ) || base.starts_with("smallint ")
        || base.starts_with("tinyint ")
    {
        return CanonicalType::SmallInt;
    }
    if matches!(
        base,
        "int" | "integer" | "int4" | "mediumint" | "serial" | "uinteger" | "usmallint" | "int32"
            | "uint16"
    ) || base.starts_with("int ")
        || base.starts_with("integer ")
        || base.starts_with("mediumint ")
    {
        return CanonicalType::Int;
    }
    if matches!(
        base,
        "bigint"
            | "bigserial"
            | "hugeint"
            | "uhugeint"
            | "ubigint"
            | "int64"
            | "uint32"
            | "uint64"
            | "int128"
            | "uint128"
            | "int256"
            | "uint256"
            | "largeint"
            | "long"
    ) || base.starts_with("bigint ")
    {
        return CanonicalType::BigInt;
    }

    // Exact decimals / numerics (including Snowflake `NUMBER(p,s)` and BigQuery `BIGNUMERIC`).
    if matches!(
        base,
        "numeric"
            | "bignumeric"
            | "decimal"
            | "decimalv3"
            | "newdecimal"
            | "big_decimal"
            | "number"
            | "money"
            | "smallmoney"
    ) {
        let (precision, scale) = if matches!(base, "money" | "smallmoney" | "big_decimal") {
            (None, None)
        } else {
            parse_decimal_args(trimmed)
        };
        if base == "number" && scale == Some(0) && precision.is_none_or(|p| p <= 18) {
            return CanonicalType::BigInt;
        }
        return CanonicalType::Decimal { precision, scale };
    }
    if matches!(base, "decimal32" | "decimal64" | "decimal128" | "decimal256") {
        let precision = match base {
            "decimal32" => Some(9),
            "decimal64" => Some(18),
            "decimal128" => Some(38),
            _ => Some(76),
        };
        let scale = parse_single_u32_arg(trimmed).map(|s| s as u16);
        return CanonicalType::Decimal { precision, scale };
    }

    // Floating-point numbers.
    if matches!(base, "float4" | "real" | "float32" | "binary_float") {
        return CanonicalType::Float;
    }
    if matches!(
        base,
        "float" | "float8" | "double" | "double precision" | "float64" | "binary_double"
    ) {
        return CanonicalType::Double;
    }

    // JSON / JSONB / Redshift SUPER / Trino MAP & ROW / Snowflake VARIANT & OBJECT / STRUCT.
    if matches!(
        base,
        "json" | "jsonb" | "super" | "map" | "row" | "variant" | "object" | "struct"
    ) {
        return CanonicalType::Json {
            binary: matches!(base, "jsonb" | "super" | "variant" | "object"),
        };
    }

    // Binary / BLOB.
    if matches!(
        base,
        "bytea"
            | "blob"
            | "tinyblob"
            | "mediumblob"
            | "longblob"
            | "binary"
            | "varbinary"
            | "varbyte"
            | "binary varying"
            | "bytes"
            | "image"
    ) {
        return CanonicalType::Binary;
    }

    // UUID.
    if matches!(base, "uuid" | "uniqueidentifier") {
        return CanonicalType::Uuid;
    }

    // Date / Timestamp / Time.
    if matches!(base, "date" | "date32" | "datev2") {
        return CanonicalType::Date;
    }
    if base.starts_with("timestamp")
        || matches!(
            base,
            "datetime"
                | "datetimev2"
                | "datetime2"
                | "smalldatetime"
                | "datetimeoffset"
                | "datetime64"
                | "timestamptz"
        )
    {
        let bare_timestamp_is_tz = match src_engine.spec().sql.and_then(|s| s.type_family_group) {
            Some(TypeFamilyGroup::BigQuery | TypeFamilyGroup::Databricks) => base == "timestamp",
            Some(
                TypeFamilyGroup::Postgres
                | TypeFamilyGroup::Redshift
                | TypeFamilyGroup::MySql
                | TypeFamilyGroup::OlapMySql
                | TypeFamilyGroup::Sqlite
                | TypeFamilyGroup::DuckDb
                | TypeFamilyGroup::MsSql
                | TypeFamilyGroup::ClickHouse
                | TypeFamilyGroup::QuestDb
                | TypeFamilyGroup::Trino
                | TypeFamilyGroup::Druid
                | TypeFamilyGroup::Pinot
                | TypeFamilyGroup::Snowflake,
            )
            | None => false,
        };
        let with_tz = !lower.contains("without time zone")
            && !matches!(base, "timestamp_ntz")
            && (bare_timestamp_is_tz
                || lower.contains("with time zone")
                || matches!(
                    base,
                    "timestamptz" | "datetimeoffset" | "timestamp_tz" | "timestamp_ltz"
                )
                || (matches!(base, "datetime" | "datetime64") && lower.contains('\'')));
        return CanonicalType::Timestamp { with_tz };
    }
    if base.starts_with("time") {
        return CanonicalType::Time;
    }

    // Text / Strings.
    if matches!(
        base,
        "varchar" | "character varying" | "nvarchar" | "varchar2" | "nvarchar2"
    ) {
        let len = parse_single_u32_arg(trimmed).filter(|&n| n > 0);
        return CanonicalType::VarChar(len);
    }
    if base == "symbol" {
        return CanonicalType::VarChar(None);
    }
    if matches!(base, "char" | "character" | "bpchar" | "nchar" | "fixedstring") {
        let len = parse_single_u32_arg(trimmed).filter(|&n| n > 0);
        return CanonicalType::Char(len);
    }
    if matches!(
        base,
        "text"
            | "tinytext"
            | "mediumtext"
            | "longtext"
            | "citext"
            | "clob"
            | "ntext"
            | "string"
            | "geography"
    ) {
        return CanonicalType::Text;
    }

    CanonicalType::Unknown(trimmed.to_string())
}

fn ok_type(target: impl Into<String>) -> MappedType {
    MappedType {
        target_type: target.into(),
        warning: None,
    }
}

fn array_mapped(original_raw: &str, target: &str) -> MappedType {
    MappedType {
        target_type: target.into(),
        warning: Some(trf!("Array type `{source_type}` mapped to `{target}` (serialized as JSON/text)", source_type = original_raw, target = target)),
    }
}

fn enum_mapped(original_raw: &str, target: &str) -> MappedType {
    MappedType {
        target_type: target.into(),
        warning: Some(trf!("`{source_type}` mapped to `{target}` — allowed values constraint not preserved", source_type = original_raw, target = target)),
    }
}

fn unknown_mapped(original_raw: &str, target: &str, engine_label: &str) -> MappedType {
    MappedType {
        target_type: target.into(),
        warning: Some(trf!("Unrecognized type `{source_type}` mapped to `{target}` on {engine}", source_type = original_raw, target = target, engine = engine_label)),
    }
}

fn render_decimal(
    keyword: &str,
    precision: Option<u16>,
    scale: Option<u16>,
    default_unbounded: &str,
    max_precision: u16,
) -> String {
    match (precision, scale) {
        (Some(p), Some(s)) => {
            let p = p.clamp(1, max_precision);
            let s = s.min(p);
            format!("{keyword}({p}, {s})")
        }
        (Some(p), None) => format!("{keyword}({})", p.clamp(1, max_precision)),
        (None, _) => default_unbounded.into(),
    }
}

impl TypeMapper for PostgresTypeMapper {
    fn render_type(&self, canonical: &CanonicalType, original_raw: &str) -> MappedType {
        match canonical {
            CanonicalType::Bool => ok_type("BOOLEAN"),
            CanonicalType::SmallInt => ok_type("SMALLINT"),
            CanonicalType::Int => ok_type("INTEGER"),
            CanonicalType::BigInt => ok_type("BIGINT"),
            CanonicalType::Float => ok_type("REAL"),
            CanonicalType::Double => ok_type("DOUBLE PRECISION"),
            CanonicalType::Decimal { precision, scale } => {
                ok_type(render_decimal("NUMERIC", *precision, *scale, "NUMERIC", 1000))
            }
            CanonicalType::Text => ok_type("TEXT"),
            CanonicalType::VarChar(Some(n)) if *n <= 10_485_760 => ok_type(format!("VARCHAR({n})")),
            CanonicalType::VarChar(_) => ok_type("TEXT"),
            CanonicalType::Char(Some(n)) if *n <= 10_485_760 => ok_type(format!("CHAR({n})")),
            CanonicalType::Char(_) => ok_type("TEXT"),
            CanonicalType::Binary => ok_type("BYTEA"),
            CanonicalType::Date => ok_type("DATE"),
            CanonicalType::Time => ok_type("TIME"),
            CanonicalType::Timestamp { with_tz: true } => ok_type("TIMESTAMPTZ"),
            CanonicalType::Timestamp { with_tz: false } => ok_type("TIMESTAMP"),
            CanonicalType::Json { .. } => ok_type("JSONB"),
            CanonicalType::Uuid => ok_type("UUID"),
            CanonicalType::Array { .. } => array_mapped(original_raw, "JSONB"),
            CanonicalType::Enum => enum_mapped(original_raw, "VARCHAR(255)"),
            CanonicalType::Unknown(_) => unknown_mapped(original_raw, "TEXT", "PostgreSQL"),
        }
    }
}

impl TypeMapper for MySqlTypeMapper {
    fn render_type(&self, canonical: &CanonicalType, original_raw: &str) -> MappedType {
        match canonical {
            CanonicalType::Bool => ok_type("TINYINT(1)"),
            CanonicalType::SmallInt => ok_type("SMALLINT"),
            CanonicalType::Int => ok_type("INTEGER"),
            CanonicalType::BigInt => ok_type("BIGINT"),
            CanonicalType::Float => ok_type("FLOAT"),
            CanonicalType::Double => ok_type("DOUBLE"),
            CanonicalType::Decimal { precision, scale } => ok_type(render_decimal(
                "DECIMAL",
                *precision,
                *scale,
                "DECIMAL(38, 10)",
                65,
            )),
            CanonicalType::Text => ok_type("TEXT"),
            CanonicalType::VarChar(Some(n)) if *n <= 16_383 => ok_type(format!("VARCHAR({n})")),
            CanonicalType::VarChar(Some(_)) => ok_type("LONGTEXT"),
            CanonicalType::VarChar(None) => ok_type("TEXT"),
            CanonicalType::Char(Some(n)) if *n <= 255 => ok_type(format!("CHAR({n})")),
            CanonicalType::Char(Some(n)) if *n <= 16_383 => ok_type(format!("VARCHAR({n})")),
            CanonicalType::Char(Some(_)) => ok_type("LONGTEXT"),
            CanonicalType::Char(None) => ok_type("TEXT"),
            CanonicalType::Binary => ok_type("LONGBLOB"),
            CanonicalType::Date => ok_type("DATE"),
            CanonicalType::Time => ok_type("TIME"),
            CanonicalType::Timestamp { with_tz } => MappedType {
                target_type: "DATETIME".into(),
                warning: with_tz.then(|| {
                    trf!("`{source_type}` mapped to `DATETIME` (timezone offset not stored)", source_type = original_raw)
                }),
            },
            CanonicalType::Json { .. } => ok_type("JSON"),
            CanonicalType::Uuid => ok_type("CHAR(36)"),
            CanonicalType::Array { .. } => array_mapped(original_raw, "JSON"),
            CanonicalType::Enum => enum_mapped(original_raw, "VARCHAR(255)"),
            CanonicalType::Unknown(_) => unknown_mapped(original_raw, "TEXT", "MySQL"),
        }
    }
}

impl TypeMapper for SqliteTypeMapper {
    fn render_type(&self, canonical: &CanonicalType, original_raw: &str) -> MappedType {
        match canonical {
            CanonicalType::Bool
            | CanonicalType::SmallInt
            | CanonicalType::Int
            | CanonicalType::BigInt => ok_type("INTEGER"),
            CanonicalType::Float | CanonicalType::Double => ok_type("REAL"),
            CanonicalType::Decimal { .. } => MappedType {
                target_type: "REAL".into(),
                warning: Some(trf!("Exact decimal `{source_type}` mapped to SQLite `REAL` (floating-point)", source_type = original_raw)),
            },
            CanonicalType::Text
            | CanonicalType::VarChar(_)
            | CanonicalType::Char(_)
            | CanonicalType::Date
            | CanonicalType::Time
            | CanonicalType::Timestamp { .. }
            | CanonicalType::Json { .. }
            | CanonicalType::Uuid => ok_type("TEXT"),
            CanonicalType::Binary => ok_type("BLOB"),
            CanonicalType::Array { .. } => array_mapped(original_raw, "TEXT"),
            CanonicalType::Enum => enum_mapped(original_raw, "TEXT"),
            CanonicalType::Unknown(_) => unknown_mapped(original_raw, "TEXT", "SQLite"),
        }
    }
}

impl TypeMapper for DuckDbTypeMapper {
    fn render_type(&self, canonical: &CanonicalType, original_raw: &str) -> MappedType {
        match canonical {
            CanonicalType::Bool => ok_type("BOOLEAN"),
            CanonicalType::SmallInt => ok_type("SMALLINT"),
            CanonicalType::Int => ok_type("INTEGER"),
            CanonicalType::BigInt => ok_type("BIGINT"),
            CanonicalType::Float => ok_type("REAL"),
            CanonicalType::Double => ok_type("DOUBLE PRECISION"),
            CanonicalType::Decimal { precision, scale } => {
                ok_type(render_decimal("NUMERIC", *precision, *scale, "NUMERIC", 38))
            }
            CanonicalType::Text => ok_type("TEXT"),
            CanonicalType::VarChar(Some(n)) => ok_type(format!("VARCHAR({n})")),
            CanonicalType::VarChar(None) => ok_type("TEXT"),
            CanonicalType::Char(Some(n)) => ok_type(format!("CHAR({n})")),
            CanonicalType::Char(None) => ok_type("TEXT"),
            CanonicalType::Binary => ok_type("BLOB"),
            CanonicalType::Date => ok_type("DATE"),
            CanonicalType::Time => ok_type("TIME"),
            CanonicalType::Timestamp { with_tz: true } => ok_type("TIMESTAMPTZ"),
            CanonicalType::Timestamp { with_tz: false } => ok_type("TIMESTAMP"),
            CanonicalType::Json { .. } => ok_type("JSON"),
            CanonicalType::Uuid => ok_type("UUID"),
            CanonicalType::Array { .. } => array_mapped(original_raw, "JSON"),
            CanonicalType::Enum => enum_mapped(original_raw, "TEXT"),
            CanonicalType::Unknown(_) => unknown_mapped(original_raw, "TEXT", "DuckDB"),
        }
    }
}

impl TypeMapper for MsSqlTypeMapper {
    fn render_type(&self, canonical: &CanonicalType, original_raw: &str) -> MappedType {
        match canonical {
            CanonicalType::Bool => ok_type("BIT"),
            CanonicalType::SmallInt => ok_type("SMALLINT"),
            CanonicalType::Int => ok_type("INT"),
            CanonicalType::BigInt => ok_type("BIGINT"),
            CanonicalType::Float => ok_type("REAL"),
            CanonicalType::Double => ok_type("FLOAT"),
            CanonicalType::Decimal { precision, scale } => ok_type(render_decimal(
                "DECIMAL",
                *precision,
                *scale,
                "DECIMAL(38, 10)",
                38,
            )),
            CanonicalType::Text => ok_type("NVARCHAR(MAX)"),
            CanonicalType::VarChar(Some(n)) if *n <= 4000 => ok_type(format!("NVARCHAR({n})")),
            CanonicalType::VarChar(_) => ok_type("NVARCHAR(MAX)"),
            CanonicalType::Char(Some(n)) if *n <= 4000 => ok_type(format!("NCHAR({n})")),
            CanonicalType::Char(_) => ok_type("NVARCHAR(MAX)"),
            CanonicalType::Binary => ok_type("VARBINARY(MAX)"),
            CanonicalType::Date => ok_type("DATE"),
            CanonicalType::Time => ok_type("TIME"),
            CanonicalType::Timestamp { with_tz: true } => ok_type("DATETIMEOFFSET"),
            CanonicalType::Timestamp { with_tz: false } => ok_type("DATETIME2"),
            CanonicalType::Json { .. } => ok_type("NVARCHAR(MAX)"),
            CanonicalType::Uuid => ok_type("UNIQUEIDENTIFIER"),
            CanonicalType::Array { .. } => array_mapped(original_raw, "NVARCHAR(MAX)"),
            CanonicalType::Enum => enum_mapped(original_raw, "NVARCHAR(255)"),
            CanonicalType::Unknown(_) => {
                unknown_mapped(original_raw, "NVARCHAR(MAX)", "SQL Server")
            }
        }
    }
}

impl TypeMapper for ClickHouseTypeMapper {
    fn render_type(&self, canonical: &CanonicalType, original_raw: &str) -> MappedType {
        match canonical {
            CanonicalType::Bool => ok_type("Bool"),
            CanonicalType::SmallInt => ok_type("Int16"),
            CanonicalType::Int => ok_type("Int32"),
            CanonicalType::BigInt => ok_type("Int64"),
            CanonicalType::Float => ok_type("Float32"),
            CanonicalType::Double => ok_type("Float64"),
            CanonicalType::Decimal { precision, scale } => {
                let target = match precision {
                    Some(p) => {
                        let p = (*p).clamp(1, 76);
                        let s = scale.unwrap_or(0).min(p);
                        format!("Decimal({p}, {s})")
                    }
                    None => "Decimal(38, 10)".into(),
                };
                ok_type(target)
            }
            CanonicalType::Text
            | CanonicalType::VarChar(_)
            | CanonicalType::Char(_)
            | CanonicalType::Binary
            | CanonicalType::Time
            | CanonicalType::Json { .. } => ok_type("String"),
            CanonicalType::Date => ok_type("Date"),
            CanonicalType::Timestamp { with_tz } => MappedType {
                target_type: "DateTime64(3)".into(),
                warning: with_tz.then(|| {
                    trf!("`{source_type}` mapped to `DateTime64(3)` (per-row timezone offset not stored)", source_type = original_raw)
                }),
            },
            CanonicalType::Uuid => ok_type("UUID"),
            CanonicalType::Array { .. } => array_mapped(original_raw, "String"),
            CanonicalType::Enum => enum_mapped(original_raw, "String"),
            CanonicalType::Unknown(_) => unknown_mapped(original_raw, "String", "ClickHouse"),
        }
    }
}

impl TypeMapper for RedshiftTypeMapper {
    fn render_type(&self, canonical: &CanonicalType, original_raw: &str) -> MappedType {
        match canonical {
            CanonicalType::Bool => ok_type("BOOLEAN"),
            CanonicalType::SmallInt => ok_type("SMALLINT"),
            CanonicalType::Int => ok_type("INTEGER"),
            CanonicalType::BigInt => ok_type("BIGINT"),
            CanonicalType::Float => ok_type("REAL"),
            CanonicalType::Double => ok_type("DOUBLE PRECISION"),
            CanonicalType::Decimal { precision, scale } => ok_type(render_decimal(
                "DECIMAL",
                *precision,
                *scale,
                "DECIMAL(38, 10)",
                38,
            )),
            CanonicalType::Text => ok_type("VARCHAR(65535)"),
            CanonicalType::VarChar(Some(n)) if *n <= 65_535 => ok_type(format!("VARCHAR({n})")),
            CanonicalType::VarChar(_) => ok_type("VARCHAR(65535)"),
            CanonicalType::Char(Some(n)) if *n <= 4_096 => ok_type(format!("CHAR({n})")),
            CanonicalType::Char(Some(n)) if *n <= 65_535 => ok_type(format!("VARCHAR({n})")),
            CanonicalType::Char(_) => ok_type("VARCHAR(65535)"),
            CanonicalType::Binary => ok_type("VARBYTE"),
            CanonicalType::Date => ok_type("DATE"),
            CanonicalType::Time => ok_type("TIME"),
            CanonicalType::Timestamp { with_tz: true } => ok_type("TIMESTAMPTZ"),
            CanonicalType::Timestamp { with_tz: false } => ok_type("TIMESTAMP"),
            CanonicalType::Json { .. } => ok_type("SUPER"),
            CanonicalType::Uuid => ok_type("CHAR(36)"),
            CanonicalType::Array { .. } => array_mapped(original_raw, "SUPER"),
            CanonicalType::Enum => enum_mapped(original_raw, "VARCHAR(255)"),
            CanonicalType::Unknown(_) => unknown_mapped(original_raw, "VARCHAR(65535)", "Redshift"),
        }
    }
}

impl TypeMapper for OlapMySqlTypeMapper {
    fn render_type(&self, canonical: &CanonicalType, original_raw: &str) -> MappedType {
        match canonical {
            CanonicalType::Bool => ok_type("BOOLEAN"),
            CanonicalType::SmallInt => ok_type("SMALLINT"),
            CanonicalType::Int => ok_type("INT"),
            CanonicalType::BigInt => ok_type("BIGINT"),
            CanonicalType::Float => ok_type("FLOAT"),
            CanonicalType::Double => ok_type("DOUBLE"),
            CanonicalType::Decimal { precision, scale } => ok_type(render_decimal(
                "DECIMAL",
                *precision,
                *scale,
                "DECIMAL(38, 10)",
                38,
            )),
            CanonicalType::Text | CanonicalType::Binary | CanonicalType::Time => ok_type("STRING"),
            CanonicalType::VarChar(Some(n)) if *n <= 65_533 => ok_type(format!("VARCHAR({n})")),
            CanonicalType::VarChar(_) => ok_type("STRING"),
            CanonicalType::Char(Some(n)) if *n <= 255 => ok_type(format!("CHAR({n})")),
            CanonicalType::Char(Some(n)) if *n <= 65_533 => ok_type(format!("VARCHAR({n})")),
            CanonicalType::Char(_) => ok_type("STRING"),
            CanonicalType::Date => ok_type("DATE"),
            CanonicalType::Timestamp { with_tz } => MappedType {
                target_type: "DATETIME".into(),
                warning: with_tz.then(|| {
                    trf!("`{source_type}` mapped to `DATETIME` (timezone offset not stored)", source_type = original_raw)
                }),
            },
            CanonicalType::Json { .. } => ok_type("JSON"),
            CanonicalType::Uuid => ok_type("CHAR(36)"),
            CanonicalType::Array { .. } => array_mapped(original_raw, "JSON"),
            CanonicalType::Enum => enum_mapped(original_raw, "VARCHAR(255)"),
            CanonicalType::Unknown(_) => {
                unknown_mapped(original_raw, "STRING", "Doris/StarRocks")
            }
        }
    }
}

impl TypeMapper for QuestDbTypeMapper {
    fn render_type(&self, canonical: &CanonicalType, original_raw: &str) -> MappedType {
        match canonical {
            CanonicalType::Bool => ok_type("BOOLEAN"),
            CanonicalType::SmallInt => ok_type("SHORT"),
            CanonicalType::Int => ok_type("INT"),
            CanonicalType::BigInt => ok_type("LONG"),
            CanonicalType::Float => ok_type("FLOAT"),
            CanonicalType::Double => ok_type("DOUBLE"),
            CanonicalType::Decimal { .. } => MappedType {
                target_type: "DOUBLE".into(),
                warning: Some(trf!("Exact decimal `{source_type}` mapped to QuestDB `DOUBLE` (floating-point)", source_type = original_raw)),
            },
            CanonicalType::Text
            | CanonicalType::VarChar(_)
            | CanonicalType::Char(_)
            | CanonicalType::Time
            | CanonicalType::Json { .. } => ok_type("VARCHAR"),
            CanonicalType::Binary => ok_type("BINARY"),
            CanonicalType::Date => ok_type("DATE"),
            CanonicalType::Timestamp { with_tz } => MappedType {
                target_type: "TIMESTAMP".into(),
                warning: with_tz.then(|| {
                    trf!("`{source_type}` mapped to `TIMESTAMP` (QuestDB stores UTC timestamps without offset)", source_type = original_raw)
                }),
            },
            CanonicalType::Uuid => ok_type("UUID"),
            CanonicalType::Array { .. } => array_mapped(original_raw, "VARCHAR"),
            CanonicalType::Enum => enum_mapped(original_raw, "SYMBOL"),
            CanonicalType::Unknown(_) => unknown_mapped(original_raw, "VARCHAR", "QuestDB"),
        }
    }
}

impl TypeMapper for TrinoTypeMapper {
    fn render_type(&self, canonical: &CanonicalType, original_raw: &str) -> MappedType {
        match canonical {
            CanonicalType::Bool => ok_type("BOOLEAN"),
            CanonicalType::SmallInt => ok_type("SMALLINT"),
            CanonicalType::Int => ok_type("INTEGER"),
            CanonicalType::BigInt => ok_type("BIGINT"),
            CanonicalType::Float => ok_type("REAL"),
            CanonicalType::Double => ok_type("DOUBLE"),
            CanonicalType::Decimal { precision, scale } => ok_type(render_decimal(
                "DECIMAL",
                *precision,
                *scale,
                "DECIMAL(38, 10)",
                38,
            )),
            CanonicalType::Text => ok_type("VARCHAR"),
            CanonicalType::VarChar(Some(n)) => ok_type(format!("VARCHAR({n})")),
            CanonicalType::VarChar(None) => ok_type("VARCHAR"),
            CanonicalType::Char(Some(n)) => ok_type(format!("CHAR({n})")),
            CanonicalType::Char(None) => ok_type("VARCHAR"),
            CanonicalType::Binary => ok_type("VARBINARY"),
            CanonicalType::Date => ok_type("DATE"),
            CanonicalType::Time => ok_type("TIME"),
            CanonicalType::Timestamp { with_tz: true } => ok_type("TIMESTAMP(3) WITH TIME ZONE"),
            CanonicalType::Timestamp { with_tz: false } => ok_type("TIMESTAMP(3)"),
            CanonicalType::Json { .. } => ok_type("JSON"),
            CanonicalType::Uuid => ok_type("UUID"),
            CanonicalType::Array { element } => {
                let elem_type = self.render_type(element, original_raw).target_type;
                let target = format!("ARRAY({elem_type})");
                MappedType {
                    warning: Some(trf!("Array type `{source_type}` mapped to `{target}` (verify array literal formatting on transfer)", source_type = original_raw, target = target)),
                    target_type: target,
                }
            }
            CanonicalType::Enum => enum_mapped(original_raw, "VARCHAR"),
            CanonicalType::Unknown(_) => unknown_mapped(original_raw, "VARCHAR", "Trino/Presto"),
        }
    }
}

impl TypeMapper for DruidTypeMapper {
    fn render_type(&self, canonical: &CanonicalType, original_raw: &str) -> MappedType {
        match canonical {
            CanonicalType::Bool => MappedType {
                target_type: "BIGINT".into(),
                warning: Some(trf!("Boolean `{source_type}` mapped to Druid `BIGINT` (stored as 0/1)", source_type = original_raw)),
            },
            CanonicalType::SmallInt | CanonicalType::Int | CanonicalType::BigInt => {
                ok_type("BIGINT")
            }
            CanonicalType::Float => ok_type("FLOAT"),
            CanonicalType::Double => ok_type("DOUBLE"),
            CanonicalType::Decimal { .. } => MappedType {
                target_type: "DOUBLE".into(),
                warning: Some(trf!("Exact decimal `{source_type}` mapped to Druid `DOUBLE` (floating-point)", source_type = original_raw)),
            },
            CanonicalType::Text
            | CanonicalType::VarChar(_)
            | CanonicalType::Char(_)
            | CanonicalType::Date
            | CanonicalType::Time
            | CanonicalType::Uuid => ok_type("VARCHAR"),
            CanonicalType::Binary => MappedType {
                target_type: "VARCHAR".into(),
                warning: Some(trf!("Binary type `{source_type}` mapped to Druid `VARCHAR` (encoded text)", source_type = original_raw)),
            },
            CanonicalType::Timestamp { with_tz } => MappedType {
                target_type: "TIMESTAMP".into(),
                warning: with_tz.then(|| {
                    trf!("`{source_type}` mapped to Druid `TIMESTAMP` (stored as UTC milliseconds)", source_type = original_raw)
                }),
            },
            CanonicalType::Json { .. } => ok_type("COMPLEX<json>"),
            CanonicalType::Array { .. } => array_mapped(original_raw, "COMPLEX<json>"),
            CanonicalType::Enum => enum_mapped(original_raw, "VARCHAR"),
            CanonicalType::Unknown(_) => unknown_mapped(original_raw, "VARCHAR", "Druid"),
        }
    }
}

impl TypeMapper for PinotTypeMapper {
    fn render_type(&self, canonical: &CanonicalType, original_raw: &str) -> MappedType {
        match canonical {
            CanonicalType::Bool => ok_type("BOOLEAN"),
            CanonicalType::SmallInt | CanonicalType::Int => ok_type("INT"),
            CanonicalType::BigInt => ok_type("LONG"),
            CanonicalType::Float => ok_type("FLOAT"),
            CanonicalType::Double => ok_type("DOUBLE"),
            CanonicalType::Decimal { .. } => ok_type("BIG_DECIMAL"),
            CanonicalType::Text
            | CanonicalType::VarChar(_)
            | CanonicalType::Char(_)
            | CanonicalType::Date
            | CanonicalType::Time
            | CanonicalType::Uuid => ok_type("STRING"),
            CanonicalType::Binary => ok_type("BYTES"),
            CanonicalType::Timestamp { with_tz } => MappedType {
                target_type: "TIMESTAMP".into(),
                warning: with_tz.then(|| {
                    trf!("`{source_type}` mapped to Pinot `TIMESTAMP` (stored as epoch milliseconds without offset)", source_type = original_raw)
                }),
            },
            CanonicalType::Json { .. } => ok_type("JSON"),
            CanonicalType::Array { .. } => array_mapped(original_raw, "JSON"),
            CanonicalType::Enum => enum_mapped(original_raw, "STRING"),
            CanonicalType::Unknown(_) => unknown_mapped(original_raw, "STRING", "Pinot"),
        }
    }
}

impl TypeMapper for SnowflakeTypeMapper {
    fn render_type(&self, canonical: &CanonicalType, original_raw: &str) -> MappedType {
        match canonical {
            CanonicalType::Bool => ok_type("BOOLEAN"),
            CanonicalType::SmallInt | CanonicalType::Int | CanonicalType::BigInt => {
                ok_type("NUMBER(38, 0)")
            }
            CanonicalType::Float | CanonicalType::Double => ok_type("DOUBLE"),
            CanonicalType::Decimal { precision, scale } => ok_type(render_decimal(
                "NUMBER",
                *precision,
                *scale,
                "NUMBER(38, 10)",
                38,
            )),
            CanonicalType::Text | CanonicalType::Uuid => ok_type("VARCHAR"),
            CanonicalType::VarChar(Some(n)) if *n <= 16_777_216 => ok_type(format!("VARCHAR({n})")),
            CanonicalType::VarChar(_) => ok_type("VARCHAR"),
            CanonicalType::Char(Some(n)) if *n <= 16_777_216 => ok_type(format!("CHAR({n})")),
            CanonicalType::Char(_) => ok_type("VARCHAR"),
            CanonicalType::Binary => ok_type("BINARY"),
            CanonicalType::Date => ok_type("DATE"),
            CanonicalType::Time => ok_type("TIME"),
            CanonicalType::Timestamp { with_tz: true } => ok_type("TIMESTAMP_TZ"),
            CanonicalType::Timestamp { with_tz: false } => ok_type("TIMESTAMP_NTZ"),
            CanonicalType::Json { .. } => ok_type("VARIANT"),
            CanonicalType::Array { .. } => MappedType {
                target_type: "ARRAY".into(),
                warning: Some(trf!("Array type `{source_type}` mapped to `ARRAY` (verify array literal formatting on transfer)", source_type = original_raw)),
            },
            CanonicalType::Enum => enum_mapped(original_raw, "VARCHAR"),
            CanonicalType::Unknown(_) => unknown_mapped(original_raw, "VARCHAR", "Snowflake"),
        }
    }
}

impl TypeMapper for BigQueryTypeMapper {
    fn render_type(&self, canonical: &CanonicalType, original_raw: &str) -> MappedType {
        match canonical {
            CanonicalType::Bool => ok_type("BOOL"),
            CanonicalType::SmallInt | CanonicalType::Int | CanonicalType::BigInt => {
                ok_type("INT64")
            }
            CanonicalType::Float | CanonicalType::Double => ok_type("FLOAT64"),
            CanonicalType::Decimal { .. } => ok_type("NUMERIC"),
            CanonicalType::Text
            | CanonicalType::VarChar(_)
            | CanonicalType::Char(_)
            | CanonicalType::Uuid => ok_type("STRING"),
            CanonicalType::Binary => ok_type("BYTES"),
            CanonicalType::Date => ok_type("DATE"),
            CanonicalType::Time => ok_type("TIME"),
            CanonicalType::Timestamp { with_tz: true } => ok_type("TIMESTAMP"),
            CanonicalType::Timestamp { with_tz: false } => ok_type("DATETIME"),
            CanonicalType::Json { .. } => ok_type("JSON"),
            CanonicalType::Array { element } => {
                let elem_type = self.render_type(element, original_raw).target_type;
                let target = format!("ARRAY<{elem_type}>");
                MappedType {
                    warning: Some(trf!("Array type `{source_type}` mapped to `{target}` (verify array literal formatting on transfer)", source_type = original_raw, target = target)),
                    target_type: target,
                }
            }
            CanonicalType::Enum => enum_mapped(original_raw, "STRING"),
            CanonicalType::Unknown(_) => unknown_mapped(original_raw, "STRING", "BigQuery"),
        }
    }
}

impl TypeMapper for DatabricksTypeMapper {
    fn render_type(&self, canonical: &CanonicalType, original_raw: &str) -> MappedType {
        match canonical {
            CanonicalType::Bool => ok_type("BOOLEAN"),
            CanonicalType::SmallInt => ok_type("SMALLINT"),
            CanonicalType::Int => ok_type("INT"),
            CanonicalType::BigInt => ok_type("BIGINT"),
            CanonicalType::Float => ok_type("FLOAT"),
            CanonicalType::Double => ok_type("DOUBLE"),
            CanonicalType::Decimal { precision, scale } => ok_type(render_decimal(
                "DECIMAL",
                *precision,
                *scale,
                "DECIMAL(38, 10)",
                38,
            )),
            CanonicalType::Text
            | CanonicalType::VarChar(_)
            | CanonicalType::Char(_)
            | CanonicalType::Time
            | CanonicalType::Uuid => ok_type("STRING"),
            CanonicalType::Binary => ok_type("BINARY"),
            CanonicalType::Date => ok_type("DATE"),
            CanonicalType::Timestamp { with_tz: true } => ok_type("TIMESTAMP"),
            CanonicalType::Timestamp { with_tz: false } => ok_type("TIMESTAMP_NTZ"),
            CanonicalType::Json { .. } => ok_type("VARIANT"),
            CanonicalType::Array { element } => {
                let elem_type = self.render_type(element, original_raw).target_type;
                let target = format!("ARRAY<{elem_type}>");
                MappedType {
                    warning: Some(trf!("Array type `{source_type}` mapped to `{target}` (verify array literal formatting on transfer)", source_type = original_raw, target = target)),
                    target_type: target,
                }
            }
            CanonicalType::Enum => enum_mapped(original_raw, "STRING"),
            CanonicalType::Unknown(_) => unknown_mapped(original_raw, "STRING", "Databricks"),
        }
    }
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

    let canonical = parse_canonical_type(src_engine, trimmed);
    match type_mapper(dst_engine) {
        DialectSupport::Supported(mapper) => mapper.render_type(&canonical, trimmed),
        DialectSupport::NotApplicable(reason) | DialectSupport::Todo(reason) => MappedType {
            target_type: "TEXT".into(),
            warning: Some(format!(
                "Target engine `{}` does not support SQL type mapping ({reason}); falling back to `TEXT`",
                dst_engine.spec().label
            )),
        },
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
    if !type_mapper(dst_engine).is_supported() {
        return Err(trf!("{engine} does not support table transfer.", engine = dst_engine.spec().label));
    }
    let target_trimmed = target_table_ref.trim();
    if target_trimmed.is_empty() {
        return Err(tr("Enter a target table name.").into());
    }
    let writable_cols: Vec<_> = source.columns.iter().filter(|c| !c.is_generated).collect();
    if writable_cols.is_empty() {
        return Err(tr("Source table has no writable columns to copy.").into());
    }

    let mut columns = Vec::with_capacity(writable_cols.len());
    let mut warnings = Vec::new();
    let skipped_generated = source.columns.len() - writable_cols.len();
    if skipped_generated > 0 {
        warnings.push(trf!("Skipped {count} generated column(s) — only writable columns are copied.", count = skipped_generated));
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
        return Err(tr("Select at least one of 'Create table' or 'Copy data'.").into());
    }
    if dst_access == AccessMode::ReadOnly {
        return Err(tr("Target connection is read-only.").into());
    }
    if dst_db.trim().is_empty() {
        return Err(tr("Select a target database.").into());
    }
    if dst_object.trim().is_empty() {
        return Err(tr("Enter a target table name.").into());
    }
    if src_conn_id == dst_conn_id
        && src_db == dst_db
        && src_object.eq_ignore_ascii_case(dst_object.trim())
    {
        return Err(tr("Target table cannot be the exact same table as the source.").into());
    }
    if dst_env == EnvTag::Prod && prod_confirm.trim() != dst_db.trim() {
        return Err(trf!("Type target database name `{database}` to confirm.", database = dst_db));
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
            return Err(tr("Transfer cancelled.").into());
        }
        req.dst_driver
            .execute_write(&req.dst_database, &req.plan.create_ddl)
            .await
            .map_err(|e| trf!("Failed to create target table: {err}", err = e))?;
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
            write_err = Some(tr("Transfer cancelled.").into());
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
                    write_err = Some(tr("Source stream columns did not match table schema.").into());
                    break;
                }
                col_indices = Some(indices);
                continue;
            }
            ReadBatch::Rows(rows) => rows,
        };
        let Some(indices) = col_indices.as_ref() else {
            write_err = Some(tr("Source stream sent rows before columns.").into());
            break;
        };
        for chunk in rows.chunks(TRANSFER_INSERT_BATCH) {
            if progress.cancel.load(Ordering::SeqCst) {
                write_err = Some(tr("Transfer cancelled.").into());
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
                write_err = Some(trf!("Failed after copying {count} row(s): {err}", count = rows_copied, err = e));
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
        .map_err(|e| trf!("Source read task failed: {err}", err = e))?;
    if let Some(err) = write_err {
        return Err(err);
    }
    read_res.map_err(|e| trf!("Source read failed: {err}", err = e))?;

    Ok(TransferSummary {
        rows_copied,
        created_table: req.create_table,
        elapsed: start.elapsed(),
    })
}

/// Orders `tables` so FK-referenced parent tables appear before referencing child tables.
/// Cycles and disconnected tables fall back to deterministic alphabetical order.
pub fn order_tables_by_fk(tables: &[ObjectSchema]) -> Vec<ObjectSchema> {
    let mut sorted: Vec<ObjectSchema> = tables.to_vec();
    sorted.sort_by(|a, b| {
        a.name
            .to_ascii_lowercase()
            .cmp(&b.name.to_ascii_lowercase())
            .then_with(|| a.name.cmp(&b.name))
    });

    let n = sorted.len();
    let idx_by_key: HashMap<String, usize> = sorted
        .iter()
        .enumerate()
        .map(|(i, t)| (t.name.to_ascii_lowercase(), i))
        .collect();

    let mut in_degree = vec![0usize; n];
    let mut children: Vec<Vec<usize>> = vec![Vec::new(); n];
    for (child_idx, tbl) in sorted.iter().enumerate() {
        let mut seen_parents = HashSet::new();
        for fk in &tbl.foreign_keys {
            let bare_parent = fk
                .referenced_table
                .rsplit('.')
                .next()
                .unwrap_or(&fk.referenced_table)
                .to_ascii_lowercase();
            if let Some(&parent_idx) = idx_by_key.get(&bare_parent)
                && parent_idx != child_idx
                && seen_parents.insert(parent_idx)
            {
                children[parent_idx].push(child_idx);
                in_degree[child_idx] += 1;
            }
        }
    }

    let mut queue: VecDeque<usize> = (0..n).filter(|&i| in_degree[i] == 0).collect();
    let mut ordered_indices = Vec::with_capacity(n);
    let mut visited = vec![false; n];
    while let Some(u) = queue.pop_front() {
        visited[u] = true;
        ordered_indices.push(u);
        for &v in &children[u] {
            in_degree[v] = in_degree[v].saturating_sub(1);
            if in_degree[v] == 0 {
                queue.push_back(v);
            }
        }
    }
    for (i, &v) in visited.iter().enumerate() {
        if !v {
            ordered_indices.push(i);
        }
    }

    ordered_indices.into_iter().map(|i| sorted[i].clone()).collect()
}

/// Per-table status during a multi-table / database transfer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MultiTableTransferStatus {
    Pending,
    Running { rows_copied: u64 },
    Done { rows_copied: u64, elapsed_ms: u64 },
    Failed(String),
    Skipped,
}

/// Shared progress + cancellation handle for [`run_multi_table_transfer`].
#[derive(Clone)]
pub struct MultiTableProgress {
    pub statuses: Arc<Mutex<Vec<MultiTableTransferStatus>>>,
    pub cancel: Arc<AtomicBool>,
}

impl MultiTableProgress {
    pub fn new(count: usize) -> Self {
        Self {
            statuses: Arc::new(Mutex::new(vec![MultiTableTransferStatus::Pending; count])),
            cancel: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn snapshot(&self) -> Vec<MultiTableTransferStatus> {
        self.statuses
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    fn set(&self, idx: usize, status: MultiTableTransferStatus) {
        if let Ok(mut g) = self.statuses.lock()
            && let Some(slot) = g.get_mut(idx)
        {
            *slot = status;
        }
    }
}

/// Request parameters for [`run_multi_table_transfer`].
pub struct MultiTableTransferRequest {
    pub src_driver: Arc<dyn DriverAdapter>,
    pub src_engine: EngineKind,
    pub src_database: String,
    pub dst_driver: Arc<dyn DriverAdapter>,
    pub dst_engine: EngineKind,
    pub dst_database: String,
    /// Ordered tables to transfer (callers should pass FK-ordered tables).
    pub tables: Vec<ObjectSchema>,
    /// Optional prefix prepended to each target table name.
    pub table_prefix: String,
    pub create_table: bool,
    pub if_not_exists: bool,
    pub copy_data: bool,
    pub continue_on_error: bool,
}

/// Summary returned by [`run_multi_table_transfer`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MultiTableTransferSummary {
    pub tables_succeeded: usize,
    pub tables_failed: usize,
    pub total_rows_copied: u64,
    pub elapsed: Duration,
    pub errors: Vec<(String, String)>,
}

/// Transfers multiple tables sequentially in order, updating `progress` per table.
pub async fn run_multi_table_transfer(
    req: MultiTableTransferRequest,
    progress: MultiTableProgress,
) -> Result<MultiTableTransferSummary, String> {
    let start = Instant::now();
    let mut tables_succeeded = 0usize;
    let mut tables_failed = 0usize;
    let mut total_rows_copied = 0u64;
    let mut errors = Vec::new();
    let prefix = req.table_prefix.trim();

    for (idx, table) in req.tables.iter().enumerate() {
        if progress.cancel.load(Ordering::SeqCst) {
            progress.set(idx, MultiTableTransferStatus::Skipped);
            continue;
        }
        let src_obj = crate::grid::object_ref(req.src_engine, table.schema.as_deref(), &table.name);
        let dst_name = if prefix.is_empty() {
            table.name.clone()
        } else {
            format!("{prefix}{}", table.name)
        };
        let dst_obj = crate::grid::object_ref(
            req.dst_engine,
            req.dst_engine
                .spec()
                .uses_schema_namespace
                .then_some(table.schema.as_deref())
                .flatten(),
            &dst_name,
        );
        progress.set(idx, MultiTableTransferStatus::Running { rows_copied: 0 });

        let plan = match build_transfer_plan(
            table,
            req.src_engine,
            req.dst_engine,
            &dst_obj,
            req.if_not_exists,
        ) {
            Ok(p) => p,
            Err(e) => {
                tables_failed += 1;
                progress.set(idx, MultiTableTransferStatus::Failed(e.clone()));
                errors.push((table.name.clone(), e.clone()));
                if !req.continue_on_error {
                    return Err(trf!("Table `{table}`: {err}", table = table.name, err = e));
                }
                continue;
            }
        };

        let table_progress = TransferProgress {
            copied_rows: Arc::new(AtomicU64::new(0)),
            cancel: progress.cancel.clone(),
        };
        let poll_rows = table_progress.copied_rows.clone();
        let poll_prog = progress.clone();
        let poll_cancel = progress.cancel.clone();
        let poll_handle = tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_millis(120));
            loop {
                interval.tick().await;
                if poll_cancel.load(Ordering::SeqCst) {
                    break;
                }
                poll_prog.set(
                    idx,
                    MultiTableTransferStatus::Running {
                        rows_copied: poll_rows.load(Ordering::Relaxed),
                    },
                );
            }
        });

        let res = run_table_transfer(
            TransferRequest {
                src_driver: req.src_driver.clone(),
                src_database: req.src_database.clone(),
                src_object: src_obj,
                dst_driver: req.dst_driver.clone(),
                dst_engine: req.dst_engine,
                dst_database: req.dst_database.clone(),
                dst_object: dst_obj,
                plan,
                create_table: req.create_table,
                copy_data: req.copy_data,
            },
            table_progress,
        )
        .await;
        poll_handle.abort();

        match res {
            Ok(summary) => {
                tables_succeeded += 1;
                total_rows_copied += summary.rows_copied;
                progress.set(
                    idx,
                    MultiTableTransferStatus::Done {
                        rows_copied: summary.rows_copied,
                        elapsed_ms: summary.elapsed.as_millis() as u64,
                    },
                );
            }
            Err(e) => {
                tables_failed += 1;
                progress.set(idx, MultiTableTransferStatus::Failed(e.clone()));
                errors.push((table.name.clone(), e.clone()));
                if progress.cancel.load(Ordering::SeqCst) {
                    return Err(tr("Transfer cancelled.").into());
                }
                if !req.continue_on_error {
                    return Err(trf!("Table `{table}`: {err}", table = table.name, err = e));
                }
            }
        }
    }

    if progress.cancel.load(Ordering::SeqCst) {
        return Err(tr("Transfer cancelled.").into());
    }

    Ok(MultiTableTransferSummary {
        tables_succeeded,
        tables_failed,
        total_rows_copied,
        elapsed: start.elapsed(),
        errors,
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

    #[test]
    fn order_tables_by_fk_places_parents_before_children_and_handles_cycles() {
        use manta_core::driver::ForeignKeyInfo;

        let mk = |name: &str, ref_tbl: Option<&str>| ObjectSchema {
            name: name.into(),
            schema: None,
            kind: "table".into(),
            columns: vec![],
            indexes: vec![],
            foreign_keys: ref_tbl
                .map(|r| ForeignKeyInfo {
                    name: None,
                    columns: vec!["parent_id".into()],
                    referenced_table: r.into(),
                    referenced_columns: vec!["id".into()],
                    referenced_database: None,
                    on_delete: None,
                    on_update: None,
                })
                .into_iter()
                .collect(),
        };
        let ordered = order_tables_by_fk(&[
            mk("orders", Some("users")),
            mk("users", Some("teams")),
            mk("teams", None),
            mk("cycle_a", Some("cycle_b")),
            mk("cycle_b", Some("cycle_a")),
        ]);
        let names: Vec<&str> = ordered.iter().map(|t| t.name.as_str()).collect();
        let pos = |n: &str| names.iter().position(|&x| x == n).unwrap();
        assert!(pos("teams") < pos("users"));
        assert!(pos("users") < pos("orders"));
        assert_eq!(names.len(), 5);
    }

    #[tokio::test]
    async fn sqlite_e2e_multi_table_transfer_copies_schema_and_rows_with_prefix() {
        use manta_core::connection::{ConnectionConfig, ResolvedSecrets};
        use manta_drivers::sqlite::SqliteDriver;

        let dir = tempfile::tempdir().unwrap();
        let mut src_cfg = ConnectionConfig::new("src", EngineKind::Sqlite, EnvTag::Local);
        src_cfg.file_path = Some(dir.path().join("src.db"));
        let mut dst_cfg = ConnectionConfig::new("dst", EngineKind::Sqlite, EnvTag::Local);
        dst_cfg.file_path = Some(dir.path().join("dst.db"));

        let src_driver: Arc<dyn DriverAdapter> =
            Arc::new(SqliteDriver::connect(&src_cfg, &ResolvedSecrets::default()).await.unwrap());
        let dst_driver: Arc<dyn DriverAdapter> =
            Arc::new(SqliteDriver::connect(&dst_cfg, &ResolvedSecrets::default()).await.unwrap());

        src_driver
            .execute_write(
                "main",
                "CREATE TABLE teams (id INTEGER PRIMARY KEY, title TEXT);
                 CREATE TABLE users (id INTEGER PRIMARY KEY, team_id INTEGER REFERENCES teams(id), name TEXT);
                 INSERT INTO teams VALUES (1, 'Core');
                 INSERT INTO users VALUES (10, 1, 'Alice'), (11, 1, 'Bob');",
            )
            .await
            .unwrap();

        let schema = src_driver.get_schema("main", None).await.unwrap();
        let tables: Vec<ObjectSchema> = schema
            .objects
            .into_iter()
            .filter(|o| o.kind.eq_ignore_ascii_case("table"))
            .collect();
        let ordered = order_tables_by_fk(&tables);

        let progress = MultiTableProgress::new(ordered.len());
        let summary = run_multi_table_transfer(
            MultiTableTransferRequest {
                src_driver: src_driver.clone(),
                src_engine: EngineKind::Sqlite,
                src_database: "main".into(),
                dst_driver: dst_driver.clone(),
                dst_engine: EngineKind::Sqlite,
                dst_database: "main".into(),
                tables: ordered,
                table_prefix: "bak_".into(),
                create_table: true,
                if_not_exists: true,
                copy_data: true,
                continue_on_error: false,
            },
            progress.clone(),
        )
        .await
        .unwrap();

        assert_eq!(summary.tables_succeeded, 2);
        assert_eq!(summary.tables_failed, 0);
        assert_eq!(summary.total_rows_copied, 3);
        let check = dst_driver
            .execute_read("main", "SELECT name FROM bak_users ORDER BY id", None)
            .await
            .unwrap();
        assert_eq!(check.rows.len(), 2);
        assert_eq!(check.rows[0][0], manta_core::driver::Value::Text("Alice".into()));
    }

    #[test]
    fn type_mapper_covers_all_engines_and_matches_spec_features() {
        use manta_core::engine_spec::DialectSupport;

        for &engine in EngineKind::ALL {
            let support = type_mapper(engine);
            assert_eq!(
                support.is_supported(),
                engine.spec().features.supports_transfer,
                "{engine:?} type_mapper support must match features.supports_transfer"
            );
            match engine {
                EngineKind::Postgres
                | EngineKind::MySql
                | EngineKind::MariaDb
                | EngineKind::Sqlite
                | EngineKind::DuckDb
                | EngineKind::MsSql
                | EngineKind::ClickHouse
                | EngineKind::Redshift
                | EngineKind::Doris
                | EngineKind::StarRocks
                | EngineKind::QuestDb
                | EngineKind::Trino
                | EngineKind::Presto
                | EngineKind::Druid
                | EngineKind::Pinot
                | EngineKind::Snowflake
                | EngineKind::BigQuery
                | EngineKind::Databricks
                | EngineKind::Athena => {
                    assert!(matches!(support, DialectSupport::Supported(_)), "{engine:?}");
                }
                EngineKind::MongoDb
                | EngineKind::Redis
                | EngineKind::Valkey
                | EngineKind::KeyDb
                | EngineKind::Dragonfly => {
                    assert!(
                        matches!(support, DialectSupport::NotApplicable(_)),
                        "{engine:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn canonical_type_mapping_covers_all_sql_targets_without_panics() {
        let sql_targets = [
            EngineKind::Sqlite,
            EngineKind::Postgres,
            EngineKind::MySql,
            EngineKind::MariaDb,
            EngineKind::MsSql,
            EngineKind::DuckDb,
            EngineKind::ClickHouse,
            EngineKind::Redshift,
            EngineKind::Doris,
            EngineKind::StarRocks,
            EngineKind::QuestDb,
            EngineKind::Trino,
            EngineKind::Presto,
            EngineKind::Druid,
            EngineKind::Pinot,
            EngineKind::Snowflake,
            EngineKind::BigQuery,
            EngineKind::Databricks,
            EngineKind::Athena,
        ];

        for dst in sql_targets {
            let mapper = type_mapper(dst).as_supported().expect("SQL mapper");

            // Arrays -> explicit lossy warning across all SQL targets.
            let arr = parse_canonical_type(EngineKind::Postgres, "text[]");
            assert!(matches!(arr, CanonicalType::Array { .. }));
            let mapped_arr = mapper.render_type(&arr, "text[]");
            assert!(!mapped_arr.target_type.is_empty());
            assert!(mapped_arr.warning.is_some(), "array warning missing on {dst:?}");

            // Enums -> explicit lossy warning across all SQL targets.
            let en = parse_canonical_type(EngineKind::MySql, "enum('a','b')");
            assert_eq!(en, CanonicalType::Enum);
            let mapped_en = mapper.render_type(&en, "enum('a','b')");
            assert!(!mapped_en.target_type.is_empty());
            assert!(mapped_en.warning.is_some(), "enum warning missing on {dst:?}");

            // Core types map cleanly without panics.
            for (src, raw) in [
                (EngineKind::Postgres, "jsonb"),
                (EngineKind::MySql, "json"),
                (EngineKind::Postgres, "uuid"),
                (EngineKind::Postgres, "bool"),
                (EngineKind::Postgres, "smallint"),
                (EngineKind::Postgres, "int"),
                (EngineKind::Postgres, "bigint"),
                (EngineKind::Postgres, "decimal(10,2)"),
                (EngineKind::Postgres, "timestamp"),
                (EngineKind::Postgres, "timestamptz"),
                (EngineKind::Postgres, "bytea"),
                (EngineKind::MySql, "blob"),
                (EngineKind::Postgres, "varchar(255)"),
                (EngineKind::ClickHouse, "Nullable(Int32)"),
                (EngineKind::ClickHouse, "Int8"),
            ] {
                let c = parse_canonical_type(src, raw);
                let out = mapper.render_type(&c, raw);
                assert!(!out.target_type.is_empty(), "{raw} -> {dst:?}");
            }
        }
    }

    #[test]
    fn same_type_family_uses_engine_spec_group() {
        assert!(same_type_family(EngineKind::MySql, EngineKind::MariaDb));
        assert!(same_type_family(EngineKind::MariaDb, EngineKind::MySql));
        assert!(same_type_family(EngineKind::Postgres, EngineKind::Postgres));
        assert!(same_type_family(EngineKind::MsSql, EngineKind::MsSql));
        assert!(same_type_family(EngineKind::ClickHouse, EngineKind::ClickHouse));
        assert!(same_type_family(EngineKind::Doris, EngineKind::StarRocks));
        assert!(same_type_family(EngineKind::StarRocks, EngineKind::Doris));
        assert!(same_type_family(EngineKind::Redshift, EngineKind::Redshift));
        assert!(same_type_family(EngineKind::QuestDb, EngineKind::QuestDb));
        assert!(same_type_family(EngineKind::Trino, EngineKind::Presto));
        assert!(same_type_family(EngineKind::Presto, EngineKind::Trino));
        assert!(same_type_family(EngineKind::Druid, EngineKind::Druid));
        assert!(same_type_family(EngineKind::Pinot, EngineKind::Pinot));
        assert!(!same_type_family(EngineKind::Trino, EngineKind::Druid));
        assert!(!same_type_family(EngineKind::Druid, EngineKind::Pinot));
        assert!(!same_type_family(EngineKind::Doris, EngineKind::MySql));
        assert!(!same_type_family(EngineKind::Redshift, EngineKind::Postgres));
        assert!(!same_type_family(EngineKind::QuestDb, EngineKind::Postgres));
        assert!(!same_type_family(EngineKind::Postgres, EngineKind::MsSql));
        assert!(!same_type_family(EngineKind::MongoDb, EngineKind::MongoDb));
        assert!(!same_type_family(EngineKind::Redis, EngineKind::Redis));
    }

    #[test]
    fn parse_canonical_type_and_target_renderings_preserve_semantics() {
        // ClickHouse Int8 is 8-bit SmallInt, while Postgres int8 is 64-bit BigInt.
        assert_eq!(
            parse_canonical_type(EngineKind::ClickHouse, "Int8"),
            CanonicalType::SmallInt
        );
        assert_eq!(
            parse_canonical_type(EngineKind::Postgres, "int8"),
            CanonicalType::BigInt
        );
        assert_eq!(
            parse_canonical_type(EngineKind::ClickHouse, "Nullable(Decimal(10, 2))"),
            CanonicalType::Decimal {
                precision: Some(10),
                scale: Some(2),
            }
        );
        assert_eq!(
            parse_canonical_type(EngineKind::ClickHouse, "LowCardinality(String)"),
            CanonicalType::Text
        );
        assert_eq!(
            parse_canonical_type(EngineKind::ClickHouse, "Array(String)"),
            CanonicalType::Array {
                element: Box::new(CanonicalType::Text),
            }
        );
        assert_eq!(
            parse_canonical_type(EngineKind::Postgres, "_int4"),
            CanonicalType::Array {
                element: Box::new(CanonicalType::Int),
            }
        );
        assert_eq!(
            parse_canonical_type(EngineKind::MsSql, "nvarchar(max)"),
            CanonicalType::VarChar(None)
        );
        assert_eq!(
            parse_canonical_type(EngineKind::Postgres, "timestamp without time zone"),
            CanonicalType::Timestamp { with_tz: false }
        );
        assert_eq!(
            parse_canonical_type(EngineKind::Postgres, "timestamp(6) with time zone"),
            CanonicalType::Timestamp { with_tz: true }
        );

        // Specific target outputs & warnings across SQL families.
        assert_eq!(
            map_column_type(EngineKind::Postgres, EngineKind::MsSql, "uuid").target_type,
            "UNIQUEIDENTIFIER"
        );
        assert_eq!(
            map_column_type(EngineKind::Postgres, EngineKind::MsSql, "timestamptz").target_type,
            "DATETIMEOFFSET"
        );
        assert_eq!(
            map_column_type(EngineKind::Postgres, EngineKind::ClickHouse, "int8").target_type,
            "Int64"
        );
        assert_eq!(
            map_column_type(EngineKind::Postgres, EngineKind::ClickHouse, "decimal(10,2)")
                .target_type,
            "Decimal(10, 2)"
        );

        let dec_sq = map_column_type(EngineKind::Postgres, EngineKind::Sqlite, "decimal(10,2)");
        assert_eq!(dec_sq.target_type, "REAL");
        assert_eq!(
            dec_sq.warning.as_deref(),
            Some("Exact decimal `decimal(10,2)` mapped to SQLite `REAL` (floating-point)")
        );

        let tz_my = map_column_type(EngineKind::Postgres, EngineKind::MySql, "timestamptz");
        assert_eq!(tz_my.target_type, "DATETIME");
        assert_eq!(
            tz_my.warning.as_deref(),
            Some("`timestamptz` mapped to `DATETIME` (timezone offset not stored)")
        );
        assert_eq!(
            map_column_type(EngineKind::Postgres, EngineKind::MariaDb, "timestamptz"),
            tz_my
        );

        // Wave 1 type mappers & source parsing.
        assert_eq!(
            map_column_type(EngineKind::Postgres, EngineKind::Redshift, "jsonb").target_type,
            "SUPER"
        );
        assert_eq!(
            map_column_type(EngineKind::Postgres, EngineKind::Redshift, "bytea").target_type,
            "VARBYTE"
        );
        assert_eq!(
            map_column_type(EngineKind::Postgres, EngineKind::Redshift, "text").target_type,
            "VARCHAR(65535)"
        );
        assert_eq!(
            map_column_type(EngineKind::Redshift, EngineKind::Postgres, "super").target_type,
            "JSONB"
        );

        assert_eq!(
            map_column_type(EngineKind::Postgres, EngineKind::Doris, "text").target_type,
            "STRING"
        );
        assert_eq!(
            map_column_type(EngineKind::Postgres, EngineKind::StarRocks, "bool").target_type,
            "BOOLEAN"
        );
        assert_eq!(
            map_column_type(EngineKind::Doris, EngineKind::StarRocks, "LARGEINT").target_type,
            "LARGEINT"
        );
        assert_eq!(
            map_column_type(EngineKind::Doris, EngineKind::Postgres, "ARRAY<STRING>").target_type,
            "JSONB"
        );

        assert_eq!(
            map_column_type(EngineKind::Postgres, EngineKind::QuestDb, "int8").target_type,
            "LONG"
        );
        assert_eq!(
            map_column_type(EngineKind::MySql, EngineKind::QuestDb, "enum('a','b')").target_type,
            "SYMBOL"
        );
        let dec_qd = map_column_type(EngineKind::Postgres, EngineKind::QuestDb, "decimal(10,2)");
        assert_eq!(dec_qd.target_type, "DOUBLE");
        assert!(dec_qd.warning.is_some());
        assert_eq!(
            map_column_type(EngineKind::QuestDb, EngineKind::Postgres, "SYMBOL").target_type,
            "TEXT"
        );

        // Wave 2 type mappers & source parsing (Trino, Presto, Druid, Pinot).
        for engine in [EngineKind::Trino, EngineKind::Presto] {
            assert_eq!(
                map_column_type(EngineKind::Postgres, engine, "int8").target_type,
                "BIGINT"
            );
            assert_eq!(
                map_column_type(EngineKind::Postgres, engine, "bytea").target_type,
                "VARBINARY"
            );
            assert_eq!(
                map_column_type(EngineKind::Postgres, engine, "timestamptz").target_type,
                "TIMESTAMP(3) WITH TIME ZONE"
            );
            assert_eq!(
                map_column_type(EngineKind::Postgres, engine, "timestamp").target_type,
                "TIMESTAMP(3)"
            );
            let arr = map_column_type(EngineKind::Postgres, engine, "text[]");
            assert_eq!(arr.target_type, "ARRAY(VARCHAR)");
            assert!(arr.warning.is_some());
        }
        assert_eq!(
            map_column_type(EngineKind::Trino, EngineKind::Presto, "ROW(a BIGINT, b VARCHAR)")
                .target_type,
            "ROW(a BIGINT, b VARCHAR)"
        );
        assert_eq!(
            map_column_type(EngineKind::Trino, EngineKind::Postgres, "MAP(VARCHAR, BIGINT)")
                .target_type,
            "JSONB"
        );

        let du_bool = map_column_type(EngineKind::Postgres, EngineKind::Druid, "bool");
        assert_eq!(du_bool.target_type, "BIGINT");
        assert!(du_bool.warning.is_some());
        let du_dec = map_column_type(EngineKind::Postgres, EngineKind::Druid, "decimal(10,2)");
        assert_eq!(du_dec.target_type, "DOUBLE");
        assert!(du_dec.warning.is_some());
        let du_bin = map_column_type(EngineKind::Postgres, EngineKind::Druid, "bytea");
        assert_eq!(du_bin.target_type, "VARCHAR");
        assert!(du_bin.warning.is_some());
        assert_eq!(
            map_column_type(EngineKind::Postgres, EngineKind::Druid, "jsonb").target_type,
            "COMPLEX<json>"
        );
        assert_eq!(
            map_column_type(EngineKind::Druid, EngineKind::Postgres, "COMPLEX<json>").target_type,
            "JSONB"
        );
        assert!(
            map_column_type(EngineKind::Druid, EngineKind::Postgres, "COMPLEX<hyperUnique>")
                .warning
                .is_some()
        );

        assert_eq!(
            map_column_type(EngineKind::Postgres, EngineKind::Pinot, "int8").target_type,
            "LONG"
        );
        assert_eq!(
            map_column_type(EngineKind::Postgres, EngineKind::Pinot, "bytea").target_type,
            "BYTES"
        );
        assert_eq!(
            map_column_type(EngineKind::Postgres, EngineKind::Pinot, "decimal(18,4)").target_type,
            "BIG_DECIMAL"
        );
        assert_eq!(
            map_column_type(EngineKind::Postgres, EngineKind::Pinot, "jsonb").target_type,
            "JSON"
        );
        assert_eq!(
            map_column_type(EngineKind::Pinot, EngineKind::Postgres, "BIG_DECIMAL").target_type,
            "NUMERIC"
        );
        assert_eq!(
            map_column_type(EngineKind::Pinot, EngineKind::Postgres, "BYTES").target_type,
            "BYTEA"
        );
        assert_eq!(
            map_column_type(EngineKind::Pinot, EngineKind::Trino, "INT_ARRAY").target_type,
            "ARRAY(INTEGER)"
        );
    }

    #[test]
    fn build_transfer_plan_supports_mssql_and_clickhouse_and_rejects_non_sql() {
        let schema = ObjectSchema {
            schema: Some("public".into()),
            name: "events".into(),
            kind: "table".into(),
            columns: vec![
                col("id", "int8", false, true),
                col("active", "bool", false, false),
                col("amount", "decimal(10,2)", true, false),
            ],
            indexes: vec![],
            foreign_keys: vec![],
        };

        let mssql = build_transfer_plan(
            &schema,
            EngineKind::Postgres,
            EngineKind::MsSql,
            "dbo.events_copy",
            false,
        )
        .unwrap();
        assert!(mssql.create_ddl.contains("CREATE TABLE [dbo].[events_copy]"));
        assert!(mssql.create_ddl.contains("[id] BIGINT NOT NULL"));
        assert!(mssql.create_ddl.contains("[active] BIT NOT NULL"));
        assert!(mssql.create_ddl.contains("[amount] DECIMAL(10, 2)"));

        let ch = build_transfer_plan(
            &schema,
            EngineKind::Postgres,
            EngineKind::ClickHouse,
            "events_copy",
            true,
        )
        .unwrap();
        assert!(ch.create_ddl.contains("CREATE TABLE IF NOT EXISTS `events_copy`"));
        assert!(ch.create_ddl.contains("`id` Int64 NOT NULL"));
        assert!(ch.create_ddl.contains("`active` Bool NOT NULL"));
        assert!(ch.create_ddl.contains("`amount` Decimal(10, 2)"));

        assert!(
            build_transfer_plan(
                &schema,
                EngineKind::Postgres,
                EngineKind::Redis,
                "events_copy",
                false
            )
            .is_err()
        );
        assert!(
            build_transfer_plan(
                &schema,
                EngineKind::Postgres,
                EngineKind::MongoDb,
                "events_copy",
                false
            )
            .is_err()
        );
    }

    #[test]
    fn wave3_cloud_type_mappers_and_canonical_parsing() {
        assert_eq!(
            parse_canonical_type(EngineKind::Snowflake, "NUMBER(38, 2)"),
            CanonicalType::Decimal {
                precision: Some(38),
                scale: Some(2)
            }
        );
        assert_eq!(
            parse_canonical_type(EngineKind::Snowflake, "NUMBER(10, 0)"),
            CanonicalType::BigInt
        );
        assert_eq!(
            parse_canonical_type(EngineKind::Snowflake, "VARIANT"),
            CanonicalType::Json { binary: true }
        );
        assert_eq!(
            parse_canonical_type(EngineKind::Snowflake, "TIMESTAMP_NTZ"),
            CanonicalType::Timestamp { with_tz: false }
        );
        assert_eq!(
            parse_canonical_type(EngineKind::Snowflake, "TIMESTAMP_TZ"),
            CanonicalType::Timestamp { with_tz: true }
        );
        assert_eq!(
            parse_canonical_type(EngineKind::BigQuery, "INT64"),
            CanonicalType::BigInt
        );
        assert_eq!(
            parse_canonical_type(EngineKind::BigQuery, "FLOAT64"),
            CanonicalType::Double
        );
        assert_eq!(
            parse_canonical_type(EngineKind::BigQuery, "BIGNUMERIC"),
            CanonicalType::Decimal {
                precision: None,
                scale: None
            }
        );
        assert_eq!(
            parse_canonical_type(EngineKind::BigQuery, "GEOGRAPHY"),
            CanonicalType::Text
        );
        assert_eq!(
            parse_canonical_type(EngineKind::BigQuery, "STRUCT<a INT64, b STRING>"),
            CanonicalType::Json { binary: false }
        );

        // Snowflake target rendering
        assert_eq!(
            map_column_type(EngineKind::Postgres, EngineKind::Snowflake, "BIGINT").target_type,
            "NUMBER(38, 0)"
        );
        assert_eq!(
            map_column_type(EngineKind::Postgres, EngineKind::Snowflake, "JSONB").target_type,
            "VARIANT"
        );
        assert_eq!(
            map_column_type(EngineKind::Postgres, EngineKind::Snowflake, "TIMESTAMPTZ").target_type,
            "TIMESTAMP_TZ"
        );
        assert_eq!(
            map_column_type(EngineKind::Postgres, EngineKind::Snowflake, "TIMESTAMP").target_type,
            "TIMESTAMP_NTZ"
        );
        // Bare TIMESTAMP is timezone-aware (UTC instant) in BigQuery and Databricks.
        assert_eq!(
            map_column_type(EngineKind::BigQuery, EngineKind::Snowflake, "TIMESTAMP").target_type,
            "TIMESTAMP_TZ"
        );
        assert_eq!(
            map_column_type(EngineKind::BigQuery, EngineKind::Snowflake, "DATETIME").target_type,
            "TIMESTAMP_NTZ"
        );
        assert_eq!(
            map_column_type(EngineKind::Databricks, EngineKind::Snowflake, "TIMESTAMP").target_type,
            "TIMESTAMP_TZ"
        );
        assert_eq!(
            map_column_type(EngineKind::Databricks, EngineKind::Snowflake, "TIMESTAMP_NTZ")
                .target_type,
            "TIMESTAMP_NTZ"
        );

        // BigQuery target rendering
        assert_eq!(
            map_column_type(EngineKind::Postgres, EngineKind::BigQuery, "BIGINT").target_type,
            "INT64"
        );
        assert_eq!(
            map_column_type(EngineKind::Postgres, EngineKind::BigQuery, "BOOLEAN").target_type,
            "BOOL"
        );
        assert_eq!(
            map_column_type(EngineKind::Postgres, EngineKind::BigQuery, "BYTEA").target_type,
            "BYTES"
        );
        assert_eq!(
            map_column_type(EngineKind::Postgres, EngineKind::BigQuery, "TEXT[]").target_type,
            "ARRAY<STRING>"
        );

        // Databricks target rendering
        assert_eq!(
            map_column_type(EngineKind::Postgres, EngineKind::Databricks, "BIGINT").target_type,
            "BIGINT"
        );
        assert_eq!(
            map_column_type(EngineKind::Postgres, EngineKind::Databricks, "BYTEA").target_type,
            "BINARY"
        );
        assert_eq!(
            map_column_type(EngineKind::Postgres, EngineKind::Databricks, "JSONB").target_type,
            "VARIANT"
        );
        assert_eq!(
            map_column_type(EngineKind::Postgres, EngineKind::Databricks, "TEXT[]").target_type,
            "ARRAY<STRING>"
        );

        // Athena reuses TrinoTypeMapper directly.
        assert!(std::ptr::addr_eq(
            type_mapper(EngineKind::Athena).as_supported().unwrap(),
            type_mapper(EngineKind::Trino).as_supported().unwrap()
        ));
    }
}
