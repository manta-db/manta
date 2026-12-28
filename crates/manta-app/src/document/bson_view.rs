//! Canonical Extended JSON type classification, display formatting, Relaxed conversion,
//! and typed BSON leaf parsing.

use crate::i18n::tr;
use crate::trf;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use chrono::{DateTime, SecondsFormat};
use manta_core::classifier::mql_relax::normalize_relaxed_mql_json;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Number, Value as JsonValue};
use uuid::Uuid;

/// Upper bound of ISO-8601 Relaxed Extended JSON date range (`9999-12-31T23:59:59.999Z`).
const MAX_RELAXED_DATE_MS: i64 = 253_402_300_799_999;

/// Display classification for a BSON / Extended JSON value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum BsonDisplayKind {
    ObjectId,
    Date,
    Int32,
    Int64,
    Double,
    Decimal128,
    Bool,
    String,
    Null,
    Binary,
    Uuid,
    Regex,
    Object,
    Array,
}

impl BsonDisplayKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::ObjectId => "ObjectId",
            Self::Date => "Date",
            Self::Int32 => "Int32",
            Self::Int64 => "Int64",
            Self::Double => "Double",
            Self::Decimal128 => "Decimal128",
            Self::Bool => "Bool",
            Self::String => "String",
            Self::Null => "Null",
            Self::Binary => "Binary",
            Self::Uuid => "UUID",
            Self::Regex => "Regex",
            Self::Object => "Object",
            Self::Array => "Array",
        }
    }
}

/// Classifies a Canonical or Relaxed Extended JSON value into its BSON display kind.
pub fn classify_extjson(val: &JsonValue) -> BsonDisplayKind {
    match val {
        JsonValue::Null => BsonDisplayKind::Null,
        JsonValue::Bool(_) => BsonDisplayKind::Bool,
        JsonValue::String(_) => BsonDisplayKind::String,
        JsonValue::Array(_) => BsonDisplayKind::Array,
        JsonValue::Number(n) => {
            if let Some(i) = n.as_i64() {
                if i32::try_from(i).is_ok() {
                    BsonDisplayKind::Int32
                } else {
                    BsonDisplayKind::Int64
                }
            } else if let Some(u) = n.as_u64() {
                if i32::try_from(u).is_ok() {
                    BsonDisplayKind::Int32
                } else {
                    BsonDisplayKind::Int64
                }
            } else {
                BsonDisplayKind::Double
            }
        }
        JsonValue::Object(map) if map.len() == 1 => {
            if map.get("$oid").is_some_and(JsonValue::is_string) {
                BsonDisplayKind::ObjectId
            } else if map.contains_key("$date") {
                BsonDisplayKind::Date
            } else if map.get("$numberInt").is_some_and(JsonValue::is_string) {
                BsonDisplayKind::Int32
            } else if map.get("$numberLong").is_some_and(JsonValue::is_string) {
                BsonDisplayKind::Int64
            } else if map.get("$numberDouble").is_some_and(JsonValue::is_string) {
                BsonDisplayKind::Double
            } else if map.get("$numberDecimal").is_some_and(JsonValue::is_string) {
                BsonDisplayKind::Decimal128
            } else if map.get("$uuid").is_some_and(JsonValue::is_string) {
                BsonDisplayKind::Uuid
            } else if let Some(bin) = map.get("$binary").and_then(JsonValue::as_object) {
                let sub = bin
                    .get("subType")
                    .and_then(JsonValue::as_str)
                    .unwrap_or("00");
                if sub.eq_ignore_ascii_case("04") || sub.eq_ignore_ascii_case("03") {
                    BsonDisplayKind::Uuid
                } else {
                    BsonDisplayKind::Binary
                }
            } else if map
                .get("$regularExpression")
                .is_some_and(JsonValue::is_object)
            {
                BsonDisplayKind::Regex
            } else {
                BsonDisplayKind::Object
            }
        }
        JsonValue::Object(_) => BsonDisplayKind::Object,
    }
}

/// Extracts epoch milliseconds from a `$date` Extended JSON value (canonical or relaxed).
pub(crate) fn extract_date_millis(val: &JsonValue) -> Option<i64> {
    let date_inner = val.as_object()?.get("$date")?;
    match date_inner {
        JsonValue::String(iso) => DateTime::parse_from_rfc3339(iso)
            .ok()
            .map(|dt| dt.timestamp_millis()),
        JsonValue::Number(n) => n.as_i64(),
        JsonValue::Object(obj) => obj
            .get("$numberLong")
            .and_then(JsonValue::as_str)
            .and_then(|s| s.parse::<i64>().ok()),
        _ => None,
    }
}

/// Formats epoch milliseconds as an ISO-8601 UTC string (e.g. `2024-01-15T12:00:00Z`).
fn format_millis_iso(ms: i64) -> Option<String> {
    DateTime::from_timestamp_millis(ms).map(|dt| dt.to_rfc3339_opts(SecondsFormat::AutoSi, true))
}

/// Formats a BSON / Extended JSON value into its `(BsonDisplayKind, display_text)` pair.
pub fn format_bson_badge(val: &JsonValue) -> (BsonDisplayKind, String) {
    let kind = classify_extjson(val);
    let text = match kind {
        BsonDisplayKind::ObjectId => val
            .get("$oid")
            .and_then(JsonValue::as_str)
            .unwrap_or_default()
            .to_string(),
        BsonDisplayKind::Date => {
            if let Some(iso) = val.get("$date").and_then(JsonValue::as_str) {
                iso.to_string()
            } else if let Some(ms) = extract_date_millis(val) {
                format_millis_iso(ms).unwrap_or_else(|| ms.to_string())
            } else {
                val.to_string()
            }
        }
        BsonDisplayKind::Int32 => val
            .get("$numberInt")
            .and_then(JsonValue::as_str)
            .map(ToString::to_string)
            .unwrap_or_else(|| val.to_string()),
        BsonDisplayKind::Int64 => val
            .get("$numberLong")
            .and_then(JsonValue::as_str)
            .map(ToString::to_string)
            .unwrap_or_else(|| val.to_string()),
        BsonDisplayKind::Double => val
            .get("$numberDouble")
            .and_then(JsonValue::as_str)
            .map(ToString::to_string)
            .unwrap_or_else(|| val.to_string()),
        BsonDisplayKind::Decimal128 => val
            .get("$numberDecimal")
            .and_then(JsonValue::as_str)
            .map(ToString::to_string)
            .unwrap_or_else(|| val.to_string()),
        BsonDisplayKind::Bool => val.as_bool().unwrap_or(false).to_string(),
        BsonDisplayKind::String => val.as_str().unwrap_or_default().to_string(),
        BsonDisplayKind::Null => "null".to_string(),
        BsonDisplayKind::Uuid => {
            if let Some(u) = val.get("$uuid").and_then(JsonValue::as_str) {
                u.to_string()
            } else if let Some(b64) = val
                .get("$binary")
                .and_then(|b| b.get("base64"))
                .and_then(JsonValue::as_str)
            {
                BASE64_STANDARD
                    .decode(b64)
                    .ok()
                    .and_then(|bytes| Uuid::from_slice(&bytes).ok())
                    .map(|u| u.to_string())
                    .unwrap_or_else(|| b64.to_string())
            } else {
                val.to_string()
            }
        }
        BsonDisplayKind::Binary => {
            let bin = val.get("$binary").and_then(JsonValue::as_object);
            let sub = bin
                .and_then(|b| b.get("subType"))
                .and_then(JsonValue::as_str)
                .unwrap_or("00");
            let byte_len = bin
                .and_then(|b| b.get("base64"))
                .and_then(JsonValue::as_str)
                .and_then(|b64| BASE64_STANDARD.decode(b64).ok())
                .map(|b| b.len())
                .unwrap_or(0);
            trf!("Binary(0x{sub}, {count} bytes)", sub = sub, count = byte_len)
        }
        BsonDisplayKind::Regex => {
            let re = val.get("$regularExpression").and_then(JsonValue::as_object);
            let pat = re
                .and_then(|r| r.get("pattern"))
                .and_then(JsonValue::as_str)
                .unwrap_or_default();
            let opts = re
                .and_then(|r| r.get("options"))
                .and_then(JsonValue::as_str)
                .unwrap_or_default();
            format!("/{pat}/{opts}")
        }
        BsonDisplayKind::Object => {
            let len = val.as_object().map(Map::len).unwrap_or(0);
            match len {
                0 => "{}".to_string(),
                1 => format!("{{{}}}", tr("1 field")),
                n => trf!("{{{n} fields}}", n = n),
            }
        }
        BsonDisplayKind::Array => {
            let len = val.as_array().map(Vec::len).unwrap_or(0);
            match len {
                0 => "[]".to_string(),
                1 => tr("[1 item]").to_string(),
                n => trf!("[{n} items]", n = n),
            }
        }
    };
    (kind, text)
}

/// Converts Canonical Extended JSON recursively into MongoDB Relaxed Extended JSON.
///
/// Strips `$numberInt`, `$numberLong`, and finite `$numberDouble` wrappers into native JSON
/// numbers and converts in-range `$date` millisecond wrappers to ISO-8601 strings, while
/// keeping `$oid`, `$numberDecimal`, `$binary`, `$uuid`, `$regularExpression`, and non-finite
/// doubles readable and lossless.
pub fn canonical_to_relaxed(val: &JsonValue) -> JsonValue {
    match val {
        JsonValue::Array(items) => {
            JsonValue::Array(items.iter().map(canonical_to_relaxed).collect())
        }
        JsonValue::Object(map) => {
            if map.len() == 1 {
                if let Some(s) = map.get("$numberInt").and_then(JsonValue::as_str)
                    && let Ok(n) = s.parse::<i32>()
                {
                    return JsonValue::Number(Number::from(n));
                }
                if let Some(s) = map.get("$numberLong").and_then(JsonValue::as_str)
                    && let Ok(n) = s.parse::<i64>()
                {
                    return JsonValue::Number(Number::from(n));
                }
                if let Some(s) = map.get("$numberDouble").and_then(JsonValue::as_str) {
                    if !matches!(s, "NaN" | "Infinity" | "-Infinity")
                        && let Ok(f) = s.parse::<f64>()
                        && let Some(num) = Number::from_f64(f)
                    {
                        return JsonValue::Number(num);
                    }
                    return val.clone();
                }
                if let Some(date_obj) = map.get("$date").and_then(JsonValue::as_object)
                    && let Some(s) = date_obj.get("$numberLong").and_then(JsonValue::as_str)
                    && let Ok(ms) = s.parse::<i64>()
                    && (0..=MAX_RELAXED_DATE_MS).contains(&ms)
                    && let Some(iso) = format_millis_iso(ms)
                {
                    let mut out = Map::new();
                    out.insert("$date".into(), JsonValue::String(iso));
                    return JsonValue::Object(out);
                }
                if map.contains_key("$oid")
                    || map.contains_key("$numberDecimal")
                    || map.contains_key("$binary")
                    || map.contains_key("$uuid")
                    || map.contains_key("$regularExpression")
                {
                    return val.clone();
                }
            }

            let mut out = Map::with_capacity(map.len());
            for (k, v) in map {
                out.insert(k.clone(), canonical_to_relaxed(v));
            }
            JsonValue::Object(out)
        }
        other => other.clone(),
    }
}

/// Parses a user-edited string into a lossless Canonical Extended JSON value for `kind`.
pub fn parse_typed_bson_input(kind: BsonDisplayKind, raw: &str) -> Result<JsonValue, String> {
    let trimmed = raw.trim();
    match kind {
        BsonDisplayKind::Null => {
            if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("null") {
                Ok(JsonValue::Null)
            } else {
                Err(trf!("expected `null`, got `{value}`", value = trimmed))
            }
        }
        BsonDisplayKind::Bool => match trimmed.to_ascii_lowercase().as_str() {
            "true" => Ok(JsonValue::Bool(true)),
            "false" => Ok(JsonValue::Bool(false)),
            _ => Err(trf!("expected `true` or `false`, got `{value}`", value = trimmed)),
        },
        BsonDisplayKind::String => Ok(JsonValue::String(raw.to_string())),
        BsonDisplayKind::Int32 => {
            let n = trimmed
                .parse::<i32>()
                .map_err(|_| trf!("invalid Int32 value `{value}`", value = trimmed))?;
            Ok(serde_json::json!({ "$numberInt": n.to_string() }))
        }
        BsonDisplayKind::Int64 => {
            let n = trimmed
                .parse::<i64>()
                .map_err(|_| trf!("invalid Int64 value `{value}`", value = trimmed))?;
            Ok(serde_json::json!({ "$numberLong": n.to_string() }))
        }
        BsonDisplayKind::Double => {
            if matches!(trimmed, "NaN" | "Infinity" | "-Infinity") {
                return Ok(serde_json::json!({ "$numberDouble": trimmed }));
            }
            let f = trimmed
                .parse::<f64>()
                .map_err(|_| trf!("invalid Double value `{value}`", value = trimmed))?;
            if !f.is_finite() {
                return Err(trf!("invalid Double value `{value}`", value = trimmed));
            }
            Ok(serde_json::json!({ "$numberDouble": trimmed }))
        }
        BsonDisplayKind::Decimal128 => {
            if !is_valid_decimal128_str(trimmed) {
                return Err(trf!("invalid Decimal128 value `{value}`", value = trimmed));
            }
            Ok(serde_json::json!({ "$numberDecimal": trimmed }))
        }
        BsonDisplayKind::ObjectId => {
            if trimmed.len() != 24 || !trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(trf!("ObjectId must be exactly 24 hex characters, got `{value}`", value = trimmed));
            }
            Ok(serde_json::json!({ "$oid": trimmed.to_ascii_lowercase() }))
        }
        BsonDisplayKind::Date => {
            let ms = if let Ok(dt) = DateTime::parse_from_rfc3339(trimmed) {
                dt.timestamp_millis()
            } else if let Ok(n) = trimmed.parse::<i64>() {
                n
            } else {
                return Err(trf!("Date must be RFC3339 ISO-8601 (e.g. 2024-01-15T12:00:00Z) or epoch ms, got `{value}`", value = trimmed));
            };
            Ok(serde_json::json!({ "$date": { "$numberLong": ms.to_string() } }))
        }
        BsonDisplayKind::Uuid => {
            let parsed = Uuid::parse_str(trimmed)
                .map_err(|e| trf!("invalid UUID `{value}`: {err}", value = trimmed, err = e))?;
            let b64 = BASE64_STANDARD.encode(parsed.as_bytes());
            Ok(serde_json::json!({ "$binary": { "base64": b64, "subType": "04" } }))
        }
        BsonDisplayKind::Binary => {
            let (sub_type, b64) = match trimmed.split_once(':') {
                Some((sub, data)) if sub.len() == 2 && sub.bytes().all(|b| b.is_ascii_hexdigit()) => {
                    (sub.to_ascii_lowercase(), data.trim())
                }
                _ => ("00".to_string(), trimmed),
            };
            BASE64_STANDARD
                .decode(b64)
                .map_err(|e| trf!("invalid base64 Binary payload: {err}", err = e))?;
            Ok(serde_json::json!({ "$binary": { "base64": b64, "subType": sub_type } }))
        }
        BsonDisplayKind::Regex => {
            let (pattern, options) = if let Some(rest) = trimmed.strip_prefix('/')
                && let Some(last_slash) = rest.rfind('/')
            {
                (&rest[..last_slash], &rest[last_slash + 1..])
            } else {
                (trimmed, "")
            };
            Ok(serde_json::json!({
                "$regularExpression": {
                    "pattern": pattern,
                    "options": options
                }
            }))
        }
        BsonDisplayKind::Object => {
            let normalized = normalize_relaxed_mql_json(trimmed)?;
            let parsed: JsonValue = serde_json::from_str(&normalized)
                .map_err(|e| trf!("invalid Object JSON: {err}", err = e))?;
            if !parsed.is_object() {
                return Err(tr("expected a JSON object `{ ... }`").into());
            }
            Ok(parsed)
        }
        BsonDisplayKind::Array => {
            let normalized = normalize_relaxed_mql_json(trimmed)?;
            let parsed: JsonValue = serde_json::from_str(&normalized)
                .map_err(|e| trf!("invalid Array JSON: {err}", err = e))?;
            if !parsed.is_array() {
                return Err(tr("expected a JSON array `[ ... ]`").into());
            }
            Ok(parsed)
        }
    }
}

fn is_valid_decimal128_str(s: &str) -> bool {
    if s.is_empty() {
        return false;
    }
    if matches!(
        s,
        "NaN" | "Infinity" | "+Infinity" | "-Infinity" | "Inf" | "+Inf" | "-Inf"
    ) {
        return true;
    }
    let s = s.strip_prefix(['+', '-']).unwrap_or(s);
    if s.is_empty() {
        return false;
    }
    let (mantissa, exp) = match s.find(['e', 'E']) {
        Some(idx) => (&s[..idx], Some(&s[idx + 1..])),
        None => (s, None),
    };
    let mut parts = mantissa.split('.');
    let int_part = parts.next().unwrap_or("");
    let frac_part = parts.next();
    if parts.next().is_some() {
        return false;
    }
    let has_digit = !int_part.is_empty() || frac_part.is_some_and(|f| !f.is_empty());
    if !has_digit {
        return false;
    }
    if !int_part.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    if let Some(frac) = frac_part
        && !frac.bytes().all(|b| b.is_ascii_digit())
    {
        return false;
    }
    if let Some(e) = exp {
        let e = e.strip_prefix(['+', '-']).unwrap_or(e);
        if e.is_empty() || !e.bytes().all(|b| b.is_ascii_digit()) {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn classifies_all_canonical_and_relaxed_bson_types() {
        assert_eq!(
            classify_extjson(&json!({"$oid": "507f1f77bcf86cd799439011"})),
            BsonDisplayKind::ObjectId
        );
        assert_eq!(
            classify_extjson(&json!({"$date": {"$numberLong": "1705320000000"}})),
            BsonDisplayKind::Date
        );
        assert_eq!(
            classify_extjson(&json!({"$date": "2024-01-15T12:00:00Z"})),
            BsonDisplayKind::Date
        );
        assert_eq!(
            classify_extjson(&json!({"$numberInt": "42"})),
            BsonDisplayKind::Int32
        );
        assert_eq!(
            classify_extjson(&json!({"$numberLong": "9000000000"})),
            BsonDisplayKind::Int64
        );
        assert_eq!(
            classify_extjson(&json!({"$numberDouble": "3.14"})),
            BsonDisplayKind::Double
        );
        assert_eq!(
            classify_extjson(&json!({"$numberDecimal": "12345.6789"})),
            BsonDisplayKind::Decimal128
        );
        assert_eq!(classify_extjson(&json!(true)), BsonDisplayKind::Bool);
        assert_eq!(
            classify_extjson(&json!("507f1f77bcf86cd799439011")),
            BsonDisplayKind::String
        );
        assert_eq!(classify_extjson(&json!(null)), BsonDisplayKind::Null);
        assert_eq!(
            classify_extjson(&json!({"$uuid": "550e8400-e29b-41d4-a716-446655440000"})),
            BsonDisplayKind::Uuid
        );
        assert_eq!(
            classify_extjson(&json!({
                "$binary": {"base64": "VQ6EAOKbQdSnFkRmVUQAAA==", "subType": "04"}
            })),
            BsonDisplayKind::Uuid
        );
        assert_eq!(
            classify_extjson(&json!({
                "$binary": {"base64": "AQID", "subType": "00"}
            })),
            BsonDisplayKind::Binary
        );
        assert_eq!(
            classify_extjson(&json!({
                "$regularExpression": {"pattern": "^foo", "options": "i"}
            })),
            BsonDisplayKind::Regex
        );
        assert_eq!(classify_extjson(&json!({"a": 1})), BsonDisplayKind::Object);
        assert_eq!(classify_extjson(&json!([1, 2])), BsonDisplayKind::Array);
    }

    #[test]
    fn formats_bson_badges_for_dates_numbers_uuid_and_binary() {
        let (kind, text) = format_bson_badge(&json!({"$oid": "507f1f77bcf86cd799439011"}));
        assert_eq!(kind, BsonDisplayKind::ObjectId);
        assert_eq!(text, "507f1f77bcf86cd799439011");

        let (kind, text) = format_bson_badge(&json!({"$date": {"$numberLong": "1705320000000"}}));
        assert_eq!(kind, BsonDisplayKind::Date);
        assert_eq!(text, "2024-01-15T12:00:00Z");

        let (kind, text) = format_bson_badge(&json!({"$numberLong": "9000000000"}));
        assert_eq!(kind, BsonDisplayKind::Int64);
        assert_eq!(text, "9000000000");

        let (kind, text) = format_bson_badge(&json!({"$numberDecimal": "99.95"}));
        assert_eq!(kind, BsonDisplayKind::Decimal128);
        assert_eq!(text, "99.95");

        let (kind, text) = format_bson_badge(&json!({
            "$binary": {"base64": "VQ6EAOKbQdSnFkRmVUQAAA==", "subType": "04"}
        }));
        assert_eq!(kind, BsonDisplayKind::Uuid);
        assert_eq!(text, "550e8400-e29b-41d4-a716-446655440000");

        let (kind, text) = format_bson_badge(&json!({
            "$binary": {"base64": "AQID", "subType": "00"}
        }));
        assert_eq!(kind, BsonDisplayKind::Binary);
        assert!(text.contains("3 bytes"), "unexpected binary badge: {text}");
    }

    #[test]
    fn canonical_to_relaxed_strips_numeric_wrappers_and_keeps_oid_date_decimal() {
        let canonical = json!({
            "_id": {"$oid": "507f1f77bcf86cd799439011"},
            "i32": {"$numberInt": "42"},
            "i64": {"$numberLong": "9000000000"},
            "dbl": {"$numberDouble": "3.5"},
            "nan": {"$numberDouble": "NaN"},
            "dec": {"$numberDecimal": "12.34"},
            "ts": {"$date": {"$numberLong": "1705320000000"}},
            "nested": [{"n": {"$numberInt": "7"}}]
        });

        let relaxed = canonical_to_relaxed(&canonical);
        assert_eq!(relaxed["_id"], json!({"$oid": "507f1f77bcf86cd799439011"}));
        assert_eq!(relaxed["i32"], json!(42));
        assert_eq!(relaxed["i64"], json!(9_000_000_000i64));
        assert_eq!(relaxed["dbl"], json!(3.5));
        assert_eq!(relaxed["nan"], json!({"$numberDouble": "NaN"}));
        assert_eq!(relaxed["dec"], json!({"$numberDecimal": "12.34"}));
        assert_eq!(relaxed["ts"], json!({"$date": "2024-01-15T12:00:00Z"}));
        assert_eq!(relaxed["nested"][0]["n"], json!(7));
    }

    #[test]
    fn parse_typed_bson_input_preserves_canonical_types_and_validates() {
        assert_eq!(
            parse_typed_bson_input(BsonDisplayKind::Int32, "42").unwrap(),
            json!({"$numberInt": "42"})
        );
        assert_eq!(
            parse_typed_bson_input(BsonDisplayKind::Int64, "42").unwrap(),
            json!({"$numberLong": "42"})
        );
        assert_eq!(
            parse_typed_bson_input(BsonDisplayKind::Double, "3.14").unwrap(),
            json!({"$numberDouble": "3.14"})
        );
        assert_eq!(
            parse_typed_bson_input(BsonDisplayKind::Decimal128, "0.0100").unwrap(),
            json!({"$numberDecimal": "0.0100"})
        );
        assert_eq!(
            parse_typed_bson_input(BsonDisplayKind::ObjectId, "507f1f77bcf86cd799439011").unwrap(),
            json!({"$oid": "507f1f77bcf86cd799439011"})
        );
        assert!(parse_typed_bson_input(BsonDisplayKind::ObjectId, "not-an-oid").is_err());

        assert_eq!(
            parse_typed_bson_input(BsonDisplayKind::String, "507f1f77bcf86cd799439011").unwrap(),
            json!("507f1f77bcf86cd799439011")
        );
        assert_eq!(
            parse_typed_bson_input(BsonDisplayKind::Date, "2024-01-15T12:00:00Z").unwrap(),
            json!({"$date": {"$numberLong": "1705320000000"}})
        );
        assert_eq!(
            parse_typed_bson_input(BsonDisplayKind::Uuid, "550e8400-e29b-41d4-a716-446655440000")
                .unwrap(),
            json!({"$binary": {"base64": "VQ6EAOKbQdSnFkRmVUQAAA==", "subType": "04"}})
        );
        assert_eq!(
            parse_typed_bson_input(BsonDisplayKind::Object, "{ a: 1, }").unwrap(),
            json!({"a": 1})
        );
        assert!(parse_typed_bson_input(BsonDisplayKind::Int32, "9000000000").is_err());
    }
}
