//! Text forms of values shared by the export writers.

use manta_core::connection::EngineKind;
use manta_core::driver::{ColumnInfo, Value};
use manta_core::engine_spec::{HiddenRowId, SqlParserDialectKind, TypeFamilyGroup};

/// Formats `v` as a SQL literal for `engine`. When `exact` is true, numeric-looking text is
/// emitted bare (for `NUMERIC`/`DECIMAL` columns in SQL export); when false, `Value::Text` is
/// always quoted.
pub(crate) fn sql_literal(engine: EngineKind, v: &Value, exact: bool) -> String {
    let sql_spec = engine.spec().sql;
    let mysql = sql_spec.is_some_and(|s| s.parser_dialect == SqlParserDialectKind::MySql);
    let pg = sql_spec.is_some_and(|s| s.hidden_row_id == HiddenRowId::PostgresCtid);
    let sqlite = sql_spec.is_some_and(|s| s.hidden_row_id == HiddenRowId::SqliteRowId);
    let bool_keywords = sql_spec.is_some_and(|s| {
        matches!(
            s.parser_dialect,
            SqlParserDialectKind::Postgres
                | SqlParserDialectKind::Redshift
                | SqlParserDialectKind::MySql
                | SqlParserDialectKind::DuckDb
                | SqlParserDialectKind::ClickHouse
                | SqlParserDialectKind::Trino
                | SqlParserDialectKind::Snowflake
                | SqlParserDialectKind::BigQuery
                | SqlParserDialectKind::Databricks
                | SqlParserDialectKind::Generic
        )
    });
    match v {
        Value::Null => "NULL".into(),
        Value::Bool(b) => match (b, bool_keywords) {
            (true, true) => "TRUE".into(),
            (false, true) => "FALSE".into(),
            (true, false) => "1".into(),
            (false, false) => "0".into(),
        },
        Value::Int(i) => i.to_string(),
        Value::Float(f) if f.is_finite() => f.to_string(),
        Value::Float(f) if pg => {
            let s = if f.is_nan() {
                "NaN"
            } else if *f > 0.0 {
                "Infinity"
            } else {
                "-Infinity"
            };
            format!("'{s}'")
        }
        // SQLite reads an out-of-range literal as ±Inf; it has no NaN (stored as NULL).
        Value::Float(f) if sqlite && f.is_infinite() => {
            if *f > 0.0 { "9e999" } else { "-9e999" }.into()
        }
        Value::Float(_) => "NULL".into(),
        Value::Text(t) if exact && exact_number_digits(t).is_some() => t.clone(),
        Value::Text(t) => quote_text(t, mysql),
        Value::Bytes(b) => {
            let hex: String = b.iter().map(|x| format!("{x:02x}")).collect();
            match sql_spec.and_then(|s| s.type_family_group) {
                Some(TypeFamilyGroup::Postgres) => format!("'\\x{hex}'::bytea"),
                Some(TypeFamilyGroup::Redshift | TypeFamilyGroup::BigQuery) => {
                    format!("FROM_HEX('{hex}')")
                }
                Some(TypeFamilyGroup::QuestDb) => format!("'\\x{hex}'"),
                Some(
                    TypeFamilyGroup::MySql
                    | TypeFamilyGroup::OlapMySql
                    | TypeFamilyGroup::Sqlite
                    | TypeFamilyGroup::DuckDb
                    | TypeFamilyGroup::MsSql
                    | TypeFamilyGroup::ClickHouse
                    | TypeFamilyGroup::Trino
                    | TypeFamilyGroup::Druid
                    | TypeFamilyGroup::Pinot
                    | TypeFamilyGroup::Snowflake
                    | TypeFamilyGroup::Databricks,
                )
                | None => format!("X'{hex}'"),
            }
        }
        Value::Json(j) => quote_text(&j.to_string(), mysql),
    }
}

fn quote_text(t: &str, backslash_escapes: bool) -> String {
    let mut s = t.replace('\'', "''");
    if backslash_escapes {
        s = s.replace('\\', "\\\\");
    }
    format!("'{s}'")
}

/// Column names with repeats suffixed `_2`, `_3`, ...
pub fn unique_names(columns: &[ColumnInfo]) -> Vec<String> {
    let mut names: Vec<String> = Vec::with_capacity(columns.len());
    for c in columns {
        let mut name = c.name.clone();
        let mut n = 2;
        while names.contains(&name) {
            name = format!("{}_{n}", c.name);
            n += 1;
        }
        names.push(name);
    }
    names
}

/// True for column types whose values must keep their exact digits.
pub fn is_exact_number_type(data_type: &str) -> bool {
    let base = data_type.split('(').next().unwrap_or("").trim();
    ["numeric", "decimal", "newdecimal", "longlong", "big_decimal"]
        .iter()
        .any(|t| base.eq_ignore_ascii_case(t))
}

/// Returns `text` when it matches `^-?\d+(\.\d+)?$`.
pub fn exact_number_digits(text: &str) -> Option<&str> {
    let body = text.strip_prefix('-').unwrap_or(text);
    let (int, frac) = match body.split_once('.') {
        Some((i, f)) => (i, Some(f)),
        None => (body, None),
    };
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    (digits(int) && frac.is_none_or(digits)).then_some(text)
}

/// `0x` followed by lowercase hex.
pub fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut s = String::with_capacity(2 + bytes.len() * 2);
    s.push_str("0x");
    for b in bytes {
        let _ = write!(s, "{b:02x}");
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_number_detection() {
        for t in ["numeric(10,2)", "NUMERIC", "newdecimal", "longlong"] {
            assert!(is_exact_number_type(t), "{t}");
        }
        for t in ["int4", "text"] {
            assert!(!is_exact_number_type(t), "{t}");
        }
        assert_eq!(exact_number_digits("129.90"), Some("129.90"));
        for t in ["NaN", "1e5", "12."] {
            assert_eq!(exact_number_digits(t), None, "{t}");
        }
        assert_eq!(hex(&[0xde, 0xad]), "0xdead");
    }

    #[test]
    fn sql_literal_bytes_per_engine() {
        let bytes = Value::Bytes(vec![0xde, 0xad]);
        assert_eq!(sql_literal(EngineKind::Postgres, &bytes, false), "'\\xdead'::bytea");
        assert_eq!(sql_literal(EngineKind::Redshift, &bytes, false), "FROM_HEX('dead')");
        assert_eq!(sql_literal(EngineKind::QuestDb, &bytes, false), "'\\xdead'");
        assert_eq!(sql_literal(EngineKind::Doris, &bytes, false), "X'dead'");
        assert_eq!(sql_literal(EngineKind::StarRocks, &bytes, false), "X'dead'");
        assert_eq!(sql_literal(EngineKind::MySql, &bytes, false), "X'dead'");
        assert_eq!(sql_literal(EngineKind::Trino, &bytes, false), "X'dead'");
        assert_eq!(sql_literal(EngineKind::Presto, &bytes, false), "X'dead'");
        assert_eq!(sql_literal(EngineKind::Druid, &bytes, false), "X'dead'");
        assert_eq!(sql_literal(EngineKind::Pinot, &bytes, false), "X'dead'");
        assert_eq!(sql_literal(EngineKind::Snowflake, &bytes, false), "X'dead'");
        assert_eq!(sql_literal(EngineKind::BigQuery, &bytes, false), "FROM_HEX('dead')");
        assert_eq!(sql_literal(EngineKind::Databricks, &bytes, false), "X'dead'");
        assert_eq!(sql_literal(EngineKind::Athena, &bytes, false), "X'dead'");
    }
}
