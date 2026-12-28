//! Coercion from parsed [`RawCell`] values to driver [`Value`] according to target column type.

use crate::trf;
use chrono::{DateTime, NaiveDate, NaiveDateTime, SecondsFormat, Utc};
use manta_core::driver::{ColumnInfo, DataModel, Value};

use super::RawCell;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TargetKind {
    Bool,
    Int,
    Float,
    ExactNumeric,
    Json,
    Bytes,
    DocumentDate,
    Text,
}

fn target_kind(data_type: &str, data_model: DataModel) -> TargetKind {
    let full = data_type.trim().to_ascii_lowercase();
    if full.ends_with("[]") || full.starts_with('_') {
        return TargetKind::Text;
    }
    if full == "tinyint(1)" || full.starts_with("tinyint(1) ") {
        return TargetKind::Bool;
    }
    let base = full
        .split('(')
        .next()
        .unwrap_or(&full)
        .trim();
    // Strip trailing UNSIGNED/SIGNED modifiers (MySQL) for integer matching.
    let word = base.split_whitespace().next().unwrap_or(base);
    if data_model == DataModel::Document && matches!(word, "date" | "datetime" | "timestamp") {
        TargetKind::DocumentDate
    } else if matches!(word, "bool" | "boolean") {
        TargetKind::Bool
    } else if base.contains("decimal") || base.contains("numeric") || word == "money" {
        TargetKind::ExactNumeric
    } else if matches!(
        word,
        "int"
            | "int2"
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
    ) {
        TargetKind::Int
    } else if base.contains("float")
        || base.contains("double")
        || base.contains("real")
        || word == "float4"
        || word == "float8"
    {
        TargetKind::Float
    } else if base.contains("json") {
        TargetKind::Json
    } else if base.contains("bytea") || base.contains("blob") || base.contains("binary") {
        TargetKind::Bytes
    } else {
        TargetKind::Text
    }
}

fn parse_bool(s: &str) -> Option<bool> {
    match s.trim().to_ascii_lowercase().as_str() {
        "true" | "t" | "1" | "yes" | "y" => Some(true),
        "false" | "f" | "0" | "no" | "n" => Some(false),
        _ => None,
    }
}

fn parse_hex_bytes(s: &str) -> Option<Vec<u8>> {
    let t = s.trim();
    let hex = t
        .strip_prefix("0x")
        .or_else(|| t.strip_prefix("0X"))
        .or_else(|| t.strip_prefix("\\x"))
        .or_else(|| t.strip_prefix("\\X"))?;
    if !hex.len().is_multiple_of(2) {
        return None;
    }
    let mut out = Vec::with_capacity(hex.len() / 2);
    for i in (0..hex.len()).step_by(2) {
        let byte = u8::from_str_radix(&hex[i..i + 2], 16).ok()?;
        out.push(byte);
    }
    Some(out)
}

fn parse_document_date_utc(s: &str) -> Option<String> {
    let t = s.trim();
    if let Ok(dt) = DateTime::parse_from_rfc3339(t) {
        return Some(
            dt.with_timezone(&Utc)
                .to_rfc3339_opts(SecondsFormat::AutoSi, true),
        );
    }
    for fmt in [
        "%Y-%m-%d %H:%M:%S%.f",
        "%Y-%m-%dT%H:%M:%S%.f",
        "%Y-%m-%d %H:%M:%S",
        "%Y-%m-%dT%H:%M:%S",
    ] {
        if let Ok(ndt) = NaiveDateTime::parse_from_str(t, fmt) {
            return Some(ndt.and_utc().to_rfc3339_opts(SecondsFormat::AutoSi, true));
        }
    }
    if t.len() == 10
        && let Ok(d) = NaiveDate::parse_from_str(t, "%Y-%m-%d")
        && let Some(ndt) = d.and_hms_opt(0, 0, 0)
    {
        return Some(ndt.and_utc().to_rfc3339_opts(SecondsFormat::AutoSi, true));
    }
    None
}

/// Coerces `cell` into a [`Value`] compatible with `target_col` under the relational data model.
pub fn coerce_cell(
    cell: &RawCell,
    target_col: &ColumnInfo,
    null_empty: bool,
    trim: bool,
) -> Result<Value, String> {
    coerce_cell_for_model(cell, target_col, DataModel::Tabular, null_empty, trim)
}

/// Coerces `cell` into a [`Value`] compatible with `target_col` for the target engine's [`DataModel`].
///
/// For [`DataModel::Document`], `"Date"` columns are parsed into UTC RFC 3339 Extended JSON
/// (`{"$date": "<iso>"}`) so BSON drivers store `Bson::DateTime` rather than plain strings.
pub fn coerce_cell_for_model(
    cell: &RawCell,
    target_col: &ColumnInfo,
    data_model: DataModel,
    null_empty: bool,
    trim: bool,
) -> Result<Value, String> {
    let kind = target_kind(&target_col.data_type, data_model);
    let col = &target_col.name;

    match cell {
        RawCell::Null => Ok(Value::Null),
        RawCell::Bool(b) => match kind {
            TargetKind::Bool => Ok(Value::Bool(*b)),
            TargetKind::Int => Ok(Value::Int(i64::from(*b))),
            TargetKind::Json => Ok(Value::Json(serde_json::Value::Bool(*b))),
            TargetKind::DocumentDate => Err(trf!("boolean {value} is not a valid date for column \"{column}\"", value = b, column = col)),
            _ => Ok(Value::Text(b.to_string())),
        },
        RawCell::Int(i) => match kind {
            TargetKind::Bool => Ok(Value::Bool(*i != 0)),
            TargetKind::Int => Ok(Value::Int(*i)),
            TargetKind::Float => Ok(Value::Float(*i as f64)),
            TargetKind::ExactNumeric | TargetKind::Text => Ok(Value::Text(i.to_string())),
            TargetKind::Json => Ok(Value::Json(serde_json::Value::from(*i))),
            TargetKind::DocumentDate => Err(trf!("integer {value} is not a valid date for column \"{column}\"", value = i, column = col)),
            TargetKind::Bytes => Err(trf!("integer {value} cannot be stored in binary column \"{column}\"", value = i, column = col)),
        },
        RawCell::Float(f) => match kind {
            TargetKind::Float => Ok(Value::Float(*f)),
            TargetKind::Int => {
                if f.fract() == 0.0 && *f >= i64::MIN as f64 && *f <= i64::MAX as f64 {
                    Ok(Value::Int(*f as i64))
                } else {
                    Err(trf!("{value} is not a valid integer for column \"{column}\"", value = f, column = col))
                }
            }
            TargetKind::ExactNumeric | TargetKind::Text => Ok(Value::Text(f.to_string())),
            TargetKind::Json => Ok(serde_json::Number::from_f64(*f)
                .map(serde_json::Value::Number)
                .map(Value::Json)
                .unwrap_or_else(|| Value::Text(f.to_string()))),
            _ => Err(trf!("{value} is not valid for column \"{column}\" ({data_type})", value = f, column = col, data_type = target_col.data_type)),
        },
        RawCell::Json(v) => match kind {
            TargetKind::Json => Ok(Value::Json(v.clone())),
            TargetKind::DocumentDate
                if v.as_object().is_some_and(|m| m.contains_key("$date")) =>
            {
                Ok(Value::Json(v.clone()))
            }
            TargetKind::Text => Ok(Value::Text(v.to_string())),
            _ => Err(trf!("JSON value is not valid for column \"{column}\" ({data_type})", column = col, data_type = target_col.data_type)),
        },
        RawCell::Text(raw) => {
            let s = if trim { raw.trim() } else { raw.as_str() };
            if null_empty && s.is_empty() {
                return Ok(Value::Null);
            }
            match kind {
                TargetKind::Text => Ok(Value::Text(s.to_string())),
                TargetKind::DocumentDate => parse_document_date_utc(s)
                    .map(|iso| Value::Json(serde_json::json!({ "$date": iso })))
                    .ok_or_else(|| {
                        trf!("\"{value}\" is not a valid ISO date/datetime for column \"{column}\"", value = s, column = col)
                    }),
                TargetKind::Int => s
                    .trim()
                    .parse::<i64>()
                    .map(Value::Int)
                    .map_err(|_| trf!("\"{value}\" is not a valid integer for column \"{column}\"", value = s, column = col)),
                TargetKind::Float => s
                    .trim()
                    .parse::<f64>()
                    .ok()
                    .filter(|f| f.is_finite())
                    .map(Value::Float)
                    .ok_or_else(|| trf!("\"{value}\" is not a valid number for column \"{column}\"", value = s, column = col)),
                TargetKind::ExactNumeric => {
                    let t = s.trim();
                    if t.parse::<f64>().is_ok_and(|f| f.is_finite()) {
                        Ok(Value::Text(t.to_string()))
                    } else {
                        Err(trf!("\"{value}\" is not a valid decimal for column \"{column}\"", value = s, column = col))
                    }
                }
                TargetKind::Bool => parse_bool(s)
                    .map(Value::Bool)
                    .ok_or_else(|| trf!("\"{value}\" is not a valid boolean for column \"{column}\"", value = s, column = col)),
                TargetKind::Json => serde_json::from_str::<serde_json::Value>(s)
                    .map(Value::Json)
                    .map_err(|e| trf!("invalid JSON for column \"{column}\": {err}", column = col, err = e)),
                TargetKind::Bytes => parse_hex_bytes(s)
                    .map(Value::Bytes)
                    .unwrap_or_else(|| Value::Bytes(s.as_bytes().to_vec()))
                    .into_ok(),
            }
        }
    }
}

trait IntoOk: Sized {
    fn into_ok<E>(self) -> Result<Self, E> {
        Ok(self)
    }
}
impl IntoOk for Value {}

#[cfg(test)]
mod tests {
    use super::*;

    fn col(name: &str, data_type: &str) -> ColumnInfo {
        ColumnInfo {
            name: name.into(),
            data_type: data_type.into(),
            nullable: true,
            is_primary_key: false,
            default_value: None,
            is_auto_generated: false,
            origin: None,
            is_generated: false,
            on_update_expr: None,
            enum_values: Vec::new(),
        }
    }

    #[test]
    fn coerces_primitives_numeric_bool_json_hex_and_reports_column_on_error() {
        let int_col = col("age", "INTEGER");
        assert_eq!(
            coerce_cell(&RawCell::Text(" 42 ".into()), &int_col, true, true).unwrap(),
            Value::Int(42)
        );
        assert_eq!(
            coerce_cell(&RawCell::Text("".into()), &int_col, true, false).unwrap(),
            Value::Null
        );
        let err = coerce_cell(&RawCell::Text("abc".into()), &int_col, true, false).unwrap_err();
        assert!(err.contains("age") && err.contains("abc"), "{err}");

        let num_col = col("amount", "NUMERIC(10,2)");
        assert_eq!(
            coerce_cell(&RawCell::Text("129.90".into()), &num_col, true, false).unwrap(),
            Value::Text("129.90".into())
        );

        let bool_col = col("active", "BOOLEAN");
        assert_eq!(
            coerce_cell(&RawCell::Text("YES".into()), &bool_col, true, false).unwrap(),
            Value::Bool(true)
        );
        assert_eq!(
            coerce_cell(&RawCell::Text("0".into()), &bool_col, true, false).unwrap(),
            Value::Bool(false)
        );

        let json_col = col("meta", "JSONB");
        assert_eq!(
            coerce_cell(&RawCell::Text("{\"a\":1}".into()), &json_col, true, false).unwrap(),
            Value::Json(serde_json::json!({"a": 1}))
        );
        assert!(coerce_cell(&RawCell::Text("{bad".into()), &json_col, true, false).is_err());

        let bin_col = col("raw", "BYTEA");
        assert_eq!(
            coerce_cell(&RawCell::Text("0xdeadbeef".into()), &bin_col, true, false).unwrap(),
            Value::Bytes(vec![0xde, 0xad, 0xbe, 0xef])
        );
    }

    #[test]
    fn tinyint1_is_bool_and_pg_interval_point_arrays_stay_text() {
        let my_bool = col("flag", "tinyint(1)");
        assert_eq!(
            coerce_cell(&RawCell::Text("true".into()), &my_bool, true, false).unwrap(),
            Value::Bool(true)
        );
        let interval = col("dur", "interval");
        assert_eq!(
            coerce_cell(&RawCell::Text("1 day".into()), &interval, true, false).unwrap(),
            Value::Text("1 day".into())
        );
        let point = col("pt", "point");
        assert_eq!(
            coerce_cell(&RawCell::Text("(1,2)".into()), &point, true, false).unwrap(),
            Value::Text("(1,2)".into())
        );
        let arr = col("ids", "integer[]");
        assert_eq!(
            coerce_cell(&RawCell::Text("{1,2}".into()), &arr, true, false).unwrap(),
            Value::Text("{1,2}".into())
        );
    }

    #[test]
    fn document_date_coercion_produces_extjson_date_and_rejects_invalid_while_sql_stays_text() {
        let date_col = col("created_at", "Date");

        // Document model: valid date, datetime, and RFC 3339 strings -> {"$date": "<UTC RFC3339>"}
        assert_eq!(
            coerce_cell_for_model(
                &RawCell::Text("2025-01-15".into()),
                &date_col,
                DataModel::Document,
                true,
                false,
            )
            .unwrap(),
            Value::Json(serde_json::json!({"$date": "2025-01-15T00:00:00Z"}))
        );
        assert_eq!(
            coerce_cell_for_model(
                &RawCell::Text("2025-01-15 10:30:00".into()),
                &date_col,
                DataModel::Document,
                true,
                false,
            )
            .unwrap(),
            Value::Json(serde_json::json!({"$date": "2025-01-15T10:30:00Z"}))
        );
        assert_eq!(
            coerce_cell_for_model(
                &RawCell::Text("2025-01-15T10:30:00+02:00".into()),
                &date_col,
                DataModel::Document,
                true,
                false,
            )
            .unwrap(),
            Value::Json(serde_json::json!({"$date": "2025-01-15T08:30:00Z"}))
        );
        // Empty string with null_empty = true -> Null
        assert_eq!(
            coerce_cell_for_model(
                &RawCell::Text("".into()),
                &date_col,
                DataModel::Document,
                true,
                false,
            )
            .unwrap(),
            Value::Null
        );
        // Invalid date string -> Err mentioning column name
        let err = coerce_cell_for_model(
            &RawCell::Text("not-a-date".into()),
            &date_col,
            DataModel::Document,
            true,
            false,
        )
        .unwrap_err();
        assert!(err.contains("created_at") && err.contains("not-a-date"), "{err}");

        // Relational (SQL) DATE coercion stays unchanged as Value::Text
        let sql_date = col("created_at", "DATE");
        assert_eq!(
            coerce_cell_for_model(
                &RawCell::Text("2025-01-15".into()),
                &sql_date,
                DataModel::Tabular,
                true,
                false,
            )
            .unwrap(),
            Value::Text("2025-01-15".into())
        );
    }
}
