//! GPUI-free rich value classification, PG array parser/serializer, JSON tree
//! mutations, binary image/hex helpers, and timezone-preserving temporal utilities.

use crate::i18n::tr;
use crate::trf;
use chrono::{DateTime, FixedOffset, Local, NaiveDate, NaiveDateTime, NaiveTime, Timelike, Utc};
use manta_core::driver::{ColumnInfo, Value};
use std::fmt::Write as _;
use std::io::{Cursor, Read};
use std::path::Path;

pub const HEX_CHUNK_BYTES: usize = 64 * 1024;
pub const IMAGE_PREVIEW_MAX_BYTES: usize = 10 * 1024 * 1024;
pub const BINARY_LOAD_MAX_BYTES: usize = 16 * 1024 * 1024;

/// Semantic presentation and editing category for a table cell.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RichKind {
    Bool,
    Enum,
    Set,
    Date,
    Time,
    Timestamp,
    Json,
    Array,
    Binary,
    Number,
    Text,
}

/// Classifies a column and cell value into a [`RichKind`] for inline pickers and the inspector.
pub fn classify_column(col: &ColumnInfo, value: &Value) -> RichKind {
    let full = col.data_type.trim().to_ascii_lowercase();
    let base = full.split('(').next().unwrap_or(&full).trim();
    let word = base.split_whitespace().next().unwrap_or(base);

    if full.starts_with("set(") || (word == "set" && !col.enum_values.is_empty()) {
        return RichKind::Set;
    }
    if full.ends_with("[]") || full.starts_with('_') {
        return RichKind::Array;
    }
    if !col.enum_values.is_empty() || full.starts_with("enum(") || word == "enum" {
        return RichKind::Enum;
    }
    if matches!(value, Value::Bool(_))
        || full == "tinyint(1)"
        || full.starts_with("tinyint(1) ")
        || matches!(word, "bool" | "boolean")
    {
        return RichKind::Bool;
    }
    if word == "date" {
        return RichKind::Date;
    }
    if matches!(word, "time" | "timetz") {
        return RichKind::Time;
    }
    if matches!(
        word,
        "timestamp" | "timestamptz" | "datetime" | "smalldatetime"
    ) {
        return RichKind::Timestamp;
    }
    if matches!(value, Value::Json(_)) || matches!(word, "json" | "jsonb") {
        return RichKind::Json;
    }
    if matches!(value, Value::Bytes(_))
        || matches!(
            word,
            "bytea" | "blob" | "binary" | "varbinary" | "tinyblob" | "mediumblob" | "longblob"
        )
    {
        return RichKind::Binary;
    }
    if matches!(value, Value::Int(_) | Value::Float(_))
        || matches!(
            word,
            "int"
                | "int2"
                | "int4"
                | "int8"
                | "int16"
                | "int32"
                | "int64"
                | "int128"
                | "uint8"
                | "uint16"
                | "uint32"
                | "uint64"
                | "uint128"
                | "integer"
                | "tinyint"
                | "smallint"
                | "mediumint"
                | "bigint"
                | "serial"
                | "serial2"
                | "serial4"
                | "serial8"
                | "smallserial"
                | "bigserial"
                | "float"
                | "float4"
                | "float8"
                | "float32"
                | "float64"
                | "double"
                | "real"
                | "numeric"
                | "decimal"
                | "newdecimal"
                | "dec"
                | "number"
                | "money"
                | "smallmoney"
                | "oid"
                | "year"
        )
    {
        return RichKind::Number;
    }
    RichKind::Text
}

/// Parses a 1-dimensional PostgreSQL array literal (`{a,"b,c",NULL}`).
/// Returns `None` for multi-dimensional arrays or malformed syntax so callers can fall back to text.
pub fn parse_pg_array(text: &str) -> Option<Vec<Option<String>>> {
    let trimmed = text.trim();
    let inner = trimmed.strip_prefix('{')?.strip_suffix('}')?;
    if inner.trim().is_empty() {
        return Some(Vec::new());
    }

    let mut items = Vec::new();
    let mut chars = inner.chars().peekable();

    loop {
        while chars.peek().is_some_and(|c| c.is_ascii_whitespace()) {
            chars.next();
        }
        let first = *chars.peek()?;
        match first {
            '"' => {
                chars.next();
                let mut val = String::new();
                loop {
                    match chars.next()? {
                        '"' => break,
                        '\\' => val.push(chars.next()?),
                        c => val.push(c),
                    }
                }
                while chars.peek().is_some_and(|c| c.is_ascii_whitespace()) {
                    chars.next();
                }
                items.push(Some(val));
            }
            '{' | '}' | ',' => return None,
            _ => {
                let mut raw = String::new();
                while let Some(&c) = chars.peek() {
                    if c == ',' {
                        break;
                    }
                    if matches!(c, '{' | '}' | '"') {
                        return None;
                    }
                    chars.next();
                    if c == '\\' {
                        raw.push(chars.next()?);
                    } else {
                        raw.push(c);
                    }
                }
                let item = raw.trim_end_matches(|c: char| c.is_ascii_whitespace());
                if item.is_empty() {
                    return None;
                }
                if item.eq_ignore_ascii_case("null") {
                    items.push(None);
                } else {
                    items.push(Some(item.to_string()));
                }
            }
        }

        match chars.next() {
            None => return Some(items),
            Some(',') => {
                // Reject trailing comma such as `{a,}`.
                if chars.clone().all(|c| c.is_ascii_whitespace()) {
                    return None;
                }
            }
            Some(_) => return None,
        }
    }
}

/// Formats items as a 1-dimensional PostgreSQL array literal (`{a,"b,c",NULL}`).
pub fn format_pg_array(items: &[Option<String>]) -> String {
    let mut out = String::from("{");
    for (idx, item) in items.iter().enumerate() {
        if idx > 0 {
            out.push(',');
        }
        match item {
            None => out.push_str("NULL"),
            Some(s) => {
                let needs_quotes = s.is_empty()
                    || s.eq_ignore_ascii_case("null")
                    || s.chars().any(|c| {
                        matches!(c, '"' | '\\' | ',' | '{' | '}') || c.is_whitespace()
                    });
                if !needs_quotes {
                    out.push_str(s);
                } else {
                    out.push('"');
                    for c in s.chars() {
                        if matches!(c, '"' | '\\') {
                            out.push('\\');
                        }
                        out.push(c);
                    }
                    out.push('"');
                }
            }
        }
    }
    out.push('}');
    out
}

/// Segment navigating into a JSON object key or array index.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JsonPathSegment {
    Key(String),
    Index(usize),
}

/// Parses an inline JSON leaf input into a [`serde_json::Value`], falling back to a string.
pub fn parse_json_leaf(raw: &str) -> serde_json::Value {
    let trimmed = raw.trim();
    if !trimmed.is_empty()
        && let Ok(val) = serde_json::from_str::<serde_json::Value>(trimmed)
    {
        return val;
    }
    serde_json::Value::String(raw.to_string())
}

fn navigate_mut<'a>(
    mut cur: &'a mut serde_json::Value,
    path: &[JsonPathSegment],
) -> Result<&'a mut serde_json::Value, String> {
    for seg in path {
        cur = match (cur, seg) {
            (serde_json::Value::Object(map), JsonPathSegment::Key(k)) => map
                .get_mut(k)
                .ok_or_else(|| trf!("JSON object key '{key}' not found", key = k))?,
            (serde_json::Value::Array(arr), JsonPathSegment::Index(i)) => arr
                .get_mut(*i)
                .ok_or_else(|| trf!("JSON array index {index} out of bounds", index = i))?,
            (_, JsonPathSegment::Key(k)) => {
                return Err(trf!("Expected JSON object for key '{key}'", key = k));
            }
            (_, JsonPathSegment::Index(i)) => {
                return Err(trf!("Expected JSON array for index {index}", index = i));
            }
        };
    }
    Ok(cur)
}

/// Returns a copy of `root` with the value at `path` replaced by `new_val`.
pub fn json_set_path(
    root: &serde_json::Value,
    path: &[JsonPathSegment],
    new_val: serde_json::Value,
) -> Result<serde_json::Value, String> {
    if path.is_empty() {
        return Ok(new_val);
    }
    let mut next = root.clone();
    let (last, parent_path) = path.split_last().expect("non-empty path");
    let parent = navigate_mut(&mut next, parent_path)?;
    match (parent, last) {
        (serde_json::Value::Object(map), JsonPathSegment::Key(k)) => {
            map.insert(k.clone(), new_val);
            Ok(next)
        }
        (serde_json::Value::Array(arr), JsonPathSegment::Index(i)) => {
            let slot = arr
                .get_mut(*i)
                .ok_or_else(|| trf!("JSON array index {index} out of bounds", index = i))?;
            *slot = new_val;
            Ok(next)
        }
        (_, JsonPathSegment::Key(k)) => Err(trf!("Expected JSON object for key '{key}'", key = k)),
        (_, JsonPathSegment::Index(i)) => Err(trf!("Expected JSON array for index {index}", index = i)),
    }
}

/// Returns a copy of `root` with a new child appended (array) or inserted (object) at `path`.
pub fn json_add_child(
    root: &serde_json::Value,
    path: &[JsonPathSegment],
    key: Option<String>,
    val: serde_json::Value,
) -> Result<serde_json::Value, String> {
    let mut next = root.clone();
    let target = navigate_mut(&mut next, path)?;
    match target {
        serde_json::Value::Object(map) => {
            let k = key.ok_or_else(|| tr("Adding a field to a JSON object requires a key").to_string())?;
            map.insert(k, val);
            Ok(next)
        }
        serde_json::Value::Array(arr) => {
            if key.is_some() {
                return Err(tr("Cannot add a keyed field to a JSON array").to_string());
            }
            arr.push(val);
            Ok(next)
        }
        _ => Err(tr("Target JSON node is not an object or array").to_string()),
    }
}

/// Returns a copy of `root` with the key or array element at `path` removed.
pub fn json_remove_path(
    root: &serde_json::Value,
    path: &[JsonPathSegment],
) -> Result<serde_json::Value, String> {
    let (last, parent_path) = path
        .split_last()
        .ok_or_else(|| tr("Cannot remove the root JSON value").to_string())?;
    let mut next = root.clone();
    let parent = navigate_mut(&mut next, parent_path)?;
    match (parent, last) {
        (serde_json::Value::Object(map), JsonPathSegment::Key(k)) => {
            if map.remove(k).is_none() {
                return Err(trf!("JSON object key '{key}' not found", key = k));
            }
            Ok(next)
        }
        (serde_json::Value::Array(arr), JsonPathSegment::Index(i)) => {
            if *i >= arr.len() {
                return Err(trf!("JSON array index {index} out of bounds", index = i));
            }
            arr.remove(*i);
            Ok(next)
        }
        (_, JsonPathSegment::Key(k)) => Err(trf!("Expected JSON object for key '{key}'", key = k)),
        (_, JsonPathSegment::Index(i)) => Err(trf!("Expected JSON array for index {index}", index = i)),
    }
}

/// Image container format detected from magic bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DetectedImage {
    Png,
    Jpeg,
    Gif,
    Webp,
}

/// Detects PNG, JPEG, GIF, or WebP from leading magic bytes.
pub fn detect_image_format(bytes: &[u8]) -> Option<DetectedImage> {
    if bytes.starts_with(&[0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A]) {
        Some(DetectedImage::Png)
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some(DetectedImage::Jpeg)
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some(DetectedImage::Gif)
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some(DetectedImage::Webp)
    } else {
        None
    }
}

/// Reads pixel dimensions `(width, height)` for images up to [`IMAGE_PREVIEW_MAX_BYTES`].
pub fn image_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() > IMAGE_PREVIEW_MAX_BYTES {
        return None;
    }
    image::ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .ok()?
        .into_dimensions()
        .ok()
}

/// Formats up to `limit` bytes as a 16-byte-per-line hex + ASCII dump.
pub fn format_hex_dump(bytes: &[u8], limit: usize) -> String {
    let slice = &bytes[..bytes.len().min(limit)];
    if slice.is_empty() {
        return String::new();
    }

    let mut out = String::new();
    for (row, chunk) in slice.chunks(16).enumerate() {
        if row > 0 {
            out.push('\n');
        }
        let _ = write!(out, "{:08x}: ", row * 16);
        for i in 0..16 {
            if let Some(&b) = chunk.get(i) {
                let _ = write!(out, "{b:02x} ");
            } else {
                out.push_str("   ");
            }
        }
        out.push(' ');
        for &b in chunk {
            if (0x20..=0x7E).contains(&b) {
                out.push(b as char);
            } else {
                out.push('.');
            }
        }
    }
    out
}

/// Reads a file into memory after checking its metadata length against `max_bytes`.
pub fn read_binary_file_capped(path: &Path, max_bytes: usize) -> Result<Vec<u8>, String> {
    let meta = std::fs::metadata(path)
        .map_err(|e| trf!("Failed to inspect {path}: {err}", path = path.display(), err = e))?;
    if meta.len() > max_bytes as u64 {
        return Err(trf!("File size ({size} bytes) exceeds maximum allowed ({max} bytes)", size = meta.len(), max = max_bytes));
    }

    let file =
        std::fs::File::open(path).map_err(|e| trf!("Failed to open {path}: {err}", path = path.display(), err = e))?;
    let mut buf = Vec::with_capacity((meta.len() as usize).min(max_bytes));
    file.take(max_bytes as u64 + 1)
        .read_to_end(&mut buf)
        .map_err(|e| trf!("Failed to read {path}: {err}", path = path.display(), err = e))?;
    if buf.len() > max_bytes {
        return Err(trf!("File size exceeds maximum allowed ({max} bytes)", max = max_bytes));
    }
    Ok(buf)
}

/// Reference clock mode for temporal `Now`/`Today` defaults.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TzMode {
    Utc,
    Local,
}

/// Decomposed temporal value preserving an optional timezone offset across edits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedTemporal {
    pub date: NaiveDate,
    pub time: NaiveTime,
    pub offset: Option<FixedOffset>,
}

fn parse_offset_datetime(s: &str) -> Option<DateTime<FixedOffset>> {
    if let Ok(dt) = DateTime::parse_from_rfc3339(s) {
        return Some(dt);
    }
    for fmt in ["%Y-%m-%d %H:%M:%S%.f%:z", "%Y-%m-%d %H:%M:%S%.f%#z"] {
        if let Ok(dt) = DateTime::parse_from_str(s, fmt) {
            return Some(dt);
        }
    }
    if let Some(stem) = s.strip_suffix('Z').or_else(|| s.strip_suffix('z'))
        && let Ok(ndt) = NaiveDateTime::parse_from_str(stem, "%Y-%m-%d %H:%M:%S%.f")
        && let Some(utc) = FixedOffset::east_opt(0)
    {
        return chrono::TimeZone::from_local_datetime(&utc, &ndt).single();
    }
    None
}

/// Parses a temporal literal according to `kind`, preserving explicit offsets when present.
pub fn parse_temporal(kind: RichKind, text: &str) -> Option<ParsedTemporal> {
    let s = text.trim();
    if s.is_empty() {
        return None;
    }

    if let Some(dt) = parse_offset_datetime(s) {
        return Some(ParsedTemporal {
            date: dt.date_naive(),
            time: dt.time(),
            offset: Some(*dt.offset()),
        });
    }

    for fmt in ["%Y-%m-%d %H:%M:%S%.f", "%Y-%m-%dT%H:%M:%S%.f"] {
        if let Ok(ndt) = NaiveDateTime::parse_from_str(s, fmt) {
            return Some(ParsedTemporal {
                date: ndt.date(),
                time: ndt.time(),
                offset: None,
            });
        }
    }

    if let Ok(date) = NaiveDate::parse_from_str(s, "%Y-%m-%d") {
        return Some(ParsedTemporal {
            date,
            time: NaiveTime::MIN,
            offset: None,
        });
    }

    for fmt in ["%H:%M:%S%.f", "%H:%M"] {
        if let Ok(time) = NaiveTime::parse_from_str(s, fmt) {
            let epoch = NaiveDate::from_ymd_opt(1970, 1, 1)?;
            return Some(ParsedTemporal {
                date: epoch,
                time,
                offset: None,
            });
        }
    }

    if kind == RichKind::Time {
        let synthetic = format!("1970-01-01 {s}");
        if let Some(dt) = parse_offset_datetime(&synthetic) {
            return Some(ParsedTemporal {
                date: dt.date_naive(),
                time: dt.time(),
                offset: Some(*dt.offset()),
            });
        }
    }

    None
}

fn format_naive_time(time: NaiveTime) -> String {
    let base = time.format("%H:%M:%S").to_string();
    let ns = time.nanosecond();
    if ns == 0 {
        return base;
    }
    let frac_full = format!("{ns:09}");
    let frac = frac_full.trim_end_matches('0');
    format!("{base}.{frac}")
}

/// Formats a [`ParsedTemporal`] back to SQL text, preserving any [`FixedOffset`].
pub fn format_temporal(kind: RichKind, t: &ParsedTemporal) -> String {
    match kind {
        RichKind::Date => t.date.format("%Y-%m-%d").to_string(),
        RichKind::Time => {
            let time_str = format_naive_time(t.time);
            match t.offset {
                Some(off) => format!("{time_str}{off}"),
                None => time_str,
            }
        }
        _ => {
            let dt = format!("{} {}", t.date.format("%Y-%m-%d"), format_naive_time(t.time));
            match t.offset {
                Some(off) => format!("{dt}{off}"),
                None => dt,
            }
        }
    }
}

/// Returns the current date/time formatted for `kind`, honoring `has_tz` and `mode`.
pub fn temporal_now(kind: RichKind, has_tz: bool, mode: TzMode) -> String {
    let parsed = match mode {
        TzMode::Utc => {
            let now = Utc::now();
            let time = now.time().with_nanosecond(0).unwrap_or(now.time());
            ParsedTemporal {
                date: now.date_naive(),
                time,
                offset: if has_tz { FixedOffset::east_opt(0) } else { None },
            }
        }
        TzMode::Local => {
            let now = Local::now();
            let time = now.time().with_nanosecond(0).unwrap_or(now.time());
            ParsedTemporal {
                date: now.date_naive(),
                time,
                offset: if has_tz { Some(*now.offset()) } else { None },
            }
        }
    };
    format_temporal(kind, &parsed)
}

/// Returns `true` when `data_type` represents a timezone-aware temporal column.
pub fn column_has_timezone(data_type: &str) -> bool {
    let lower = data_type.trim().to_ascii_lowercase();
    let word = lower
        .split('(')
        .next()
        .unwrap_or(&lower)
        .split_whitespace()
        .next()
        .unwrap_or("");
    matches!(word, "timestamptz" | "timetz")
        || (lower.contains("with time zone") && !lower.contains("without time zone"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn col(data_type: &str, enum_values: Vec<&str>) -> ColumnInfo {
        ColumnInfo {
            name: "c".into(),
            data_type: data_type.into(),
            nullable: true,
            is_primary_key: false,
            default_value: None,
            is_auto_generated: false,
            origin: None,
            is_generated: false,
            on_update_expr: None,
            enum_values: enum_values.into_iter().map(String::from).collect(),
        }
    }

    #[test]
    fn classify_column_distinguishes_enum_set_bool_temporal_json_array_binary() {
        assert_eq!(
            classify_column(&col("set('a','b')", vec!["a", "b"]), &Value::Text("a".into())),
            RichKind::Set
        );
        assert_eq!(
            classify_column(&col("enum('x','y')", vec!["x", "y"]), &Value::Text("x".into())),
            RichKind::Enum
        );
        assert_eq!(
            classify_column(&col("mood", vec!["happy", "sad"]), &Value::Text("happy".into())),
            RichKind::Enum
        );
        assert_eq!(
            classify_column(&col("jsonb", vec![]), &Value::Null),
            RichKind::Json
        );
        assert_eq!(
            classify_column(
                &col("text", vec![]),
                &Value::Json(serde_json::json!({"a": 1}))
            ),
            RichKind::Json
        );
        assert_eq!(
            classify_column(&col("text[]", vec![]), &Value::Text("{a,b}".into())),
            RichKind::Array
        );
        assert_eq!(
            classify_column(&col("_int4", vec![]), &Value::Null),
            RichKind::Array
        );
        assert_eq!(
            classify_column(&col("timestamptz[]", vec![]), &Value::Null),
            RichKind::Array
        );
        assert_eq!(
            classify_column(&col("bytea", vec![]), &Value::Null),
            RichKind::Binary
        );
        assert_eq!(
            classify_column(&col("text", vec![]), &Value::Bytes(vec![1, 2])),
            RichKind::Binary
        );
        assert_eq!(
            classify_column(&col("timestamptz", vec![]), &Value::Null),
            RichKind::Timestamp
        );
        assert_eq!(
            classify_column(&col("datetime", vec![]), &Value::Null),
            RichKind::Timestamp
        );
        assert_eq!(
            classify_column(&col("date", vec![]), &Value::Null),
            RichKind::Date
        );
        assert_eq!(
            classify_column(&col("time without time zone", vec![]), &Value::Null),
            RichKind::Time
        );
        assert_eq!(
            classify_column(&col("tinyint(1)", vec![]), &Value::Int(1)),
            RichKind::Bool
        );
        assert_eq!(
            classify_column(&col("tinyint(1) unsigned", vec![]), &Value::Int(0)),
            RichKind::Bool
        );
        assert_eq!(
            classify_column(&col("tinyint(4)", vec![]), &Value::Int(42)),
            RichKind::Number
        );
        assert_eq!(
            classify_column(&col("boolean", vec![]), &Value::Null),
            RichKind::Bool
        );
        assert_eq!(
            classify_column(&col("varchar(255)", vec![]), &Value::Text("hi".into())),
            RichKind::Text
        );
    }

    #[test]
    fn pg_array_round_trips_commas_quotes_backslashes_and_null() {
        let raw = r#"{alpha,"a,b","say \"hi\"",NULL,"NULL",""}"#;
        let parsed = parse_pg_array(raw).unwrap();
        assert_eq!(
            parsed,
            vec![
                Some("alpha".into()),
                Some("a,b".into()),
                Some(r#"say "hi""#.into()),
                None,
                Some("NULL".into()),
                Some(String::new())
            ]
        );
        assert_eq!(parse_pg_array(&format_pg_array(&parsed)).unwrap(), parsed);
        assert!(parse_pg_array("{{1,2},{3,4}}").is_none());

        let with_backslash = vec![Some(r"C:\path\to\file".into()), Some("{braces}".into())];
        let formatted = format_pg_array(&with_backslash);
        assert_eq!(parse_pg_array(&formatted).unwrap(), with_backslash);
        assert_eq!(parse_pg_array("{}").unwrap(), Vec::<Option<String>>::new());
        assert!(parse_pg_array("{a,}").is_none());
        assert!(parse_pg_array(r#"{"unterminated}"#).is_none());
    }

    #[test]
    fn json_tree_set_add_remove_preserves_siblings() {
        let root = serde_json::json!({
            "user": { "name": "Ada", "age": 30 },
            "tags": ["db", "rust"],
            "active": true
        });

        let updated = json_set_path(
            &root,
            &[
                JsonPathSegment::Key("user".into()),
                JsonPathSegment::Key("name".into()),
            ],
            parse_json_leaf("Grace"),
        )
        .unwrap();
        assert_eq!(updated["user"]["name"], serde_json::json!("Grace"));
        assert_eq!(updated["user"]["age"], serde_json::json!(30));
        assert_eq!(updated["active"], serde_json::json!(true));

        let with_root_field = json_add_child(
            &updated,
            &[],
            Some("role".into()),
            parse_json_leaf("admin"),
        )
        .unwrap();
        assert_eq!(with_root_field["role"], serde_json::json!("admin"));
        assert_eq!(with_root_field["user"]["name"], serde_json::json!("Grace"));

        let with_array_item = json_add_child(
            &with_root_field,
            &[JsonPathSegment::Key("tags".into())],
            None,
            parse_json_leaf("42"),
        )
        .unwrap();
        assert_eq!(
            with_array_item["tags"],
            serde_json::json!(["db", "rust", 42])
        );

        let removed = json_remove_path(
            &with_array_item,
            &[
                JsonPathSegment::Key("user".into()),
                JsonPathSegment::Key("age".into()),
            ],
        )
        .unwrap();
        assert!(removed["user"].get("age").is_none());
        assert_eq!(removed["user"]["name"], serde_json::json!("Grace"));

        assert_eq!(parse_json_leaf("null"), serde_json::Value::Null);
        assert_eq!(parse_json_leaf("true"), serde_json::json!(true));
        assert_eq!(parse_json_leaf("42"), serde_json::json!(42));
        assert_eq!(parse_json_leaf(r#""42""#), serde_json::json!("42"));
    }

    #[test]
    fn detect_image_magic_bytes_and_windowed_hex_dump() {
        assert_eq!(
            detect_image_format(&[0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A]),
            Some(DetectedImage::Png)
        );
        assert_eq!(
            detect_image_format(&[0xFF, 0xD8, 0xFF, 0xE0]),
            Some(DetectedImage::Jpeg)
        );
        assert_eq!(
            detect_image_format(b"GIF89a......"),
            Some(DetectedImage::Gif)
        );
        assert_eq!(
            detect_image_format(b"RIFF\x00\x00\x00\x00WEBP"),
            Some(DetectedImage::Webp)
        );
        assert_eq!(detect_image_format(b"plain"), None);

        let dump = format_hex_dump(&[0x41u8; 200], 32);
        assert!(dump.starts_with("00000000: 41 41"));
        assert_eq!(dump.lines().count(), 2);

        let mut png_bytes = Vec::new();
        let img = image::RgbaImage::new(2, 3);
        img.write_to(&mut std::io::Cursor::new(&mut png_bytes), image::ImageFormat::Png)
            .unwrap();
        assert_eq!(image_dimensions(&png_bytes), Some((2, 3)));

        for fmt in [
            image::ImageFormat::Jpeg,
            image::ImageFormat::Gif,
            image::ImageFormat::WebP,
        ] {
            let mut buf = Vec::new();
            image::DynamicImage::ImageRgb8(image::RgbImage::new(4, 5))
                .write_to(&mut std::io::Cursor::new(&mut buf), fmt)
                .unwrap();
            assert_eq!(image_dimensions(&buf), Some((4, 5)));
        }

        let oversized = vec![0u8; IMAGE_PREVIEW_MAX_BYTES + 1];
        assert_eq!(image_dimensions(&oversized), None);

        let dir = tempfile::tempdir().unwrap();
        let small_path = dir.path().join("small.bin");
        std::fs::write(&small_path, b"hello").unwrap();
        assert_eq!(read_binary_file_capped(&small_path, 16).unwrap(), b"hello");

        let big_path = dir.path().join("big.bin");
        let mut f = std::fs::File::create(&big_path).unwrap();
        f.write_all(&[0xAB; 1025]).unwrap();
        assert!(read_binary_file_capped(&big_path, 1024).is_err());
    }

    #[test]
    fn timestamptz_preserves_existing_offset_on_edit() {
        let mut parsed = parse_temporal(RichKind::Timestamp, "2026-12-01 16:16:19+07:00").unwrap();
        assert_eq!(parsed.offset, chrono::FixedOffset::east_opt(7 * 3600));
        parsed.date = chrono::NaiveDate::from_ymd_opt(2026, 12, 15).unwrap();
        assert_eq!(
            format_temporal(RichKind::Timestamp, &parsed),
            "2026-12-15 16:16:19+07:00"
        );

        let pg_short = parse_temporal(RichKind::Timestamp, "2026-12-01 16:16:19.25+00").unwrap();
        assert_eq!(pg_short.offset, chrono::FixedOffset::east_opt(0));
        assert_eq!(
            format_temporal(RichKind::Timestamp, &pg_short),
            "2026-12-01 16:16:19.25+00:00"
        );

        let z_ts = parse_temporal(RichKind::Timestamp, "2026-12-01T16:16:19Z").unwrap();
        assert_eq!(z_ts.offset, chrono::FixedOffset::east_opt(0));

        assert!(column_has_timezone("timestamptz"));
        assert!(column_has_timezone("timestamp with time zone"));
        assert!(column_has_timezone("timestamp(6) with time zone"));
        assert!(!column_has_timezone("timestamp without time zone"));
        assert!(!column_has_timezone("datetime"));
        assert!(!column_has_timezone("date"));

        let now_utc = temporal_now(RichKind::Timestamp, true, TzMode::Utc);
        assert!(now_utc.ends_with("+00:00"));
        assert!(parse_temporal(RichKind::Timestamp, &now_utc).is_some());

        let naive_date = parse_temporal(RichKind::Date, "2026-12-01").unwrap();
        assert_eq!(format_temporal(RichKind::Date, &naive_date), "2026-12-01");

        let naive_time = parse_temporal(RichKind::Time, "08:09:10").unwrap();
        assert_eq!(format_temporal(RichKind::Time, &naive_time), "08:09:10");

        let timetz = parse_temporal(RichKind::Time, "08:09:10+05:30").unwrap();
        assert_eq!(timetz.offset, chrono::FixedOffset::east_opt(5 * 3600 + 1800));
        assert_eq!(format_temporal(RichKind::Time, &timetz), "08:09:10+05:30");

        let naive_ts = parse_temporal(RichKind::Timestamp, "2026-12-01 08:09:10").unwrap();
        assert_eq!(naive_ts.offset, None);
        assert_eq!(
            format_temporal(RichKind::Timestamp, &naive_ts),
            "2026-12-01 08:09:10"
        );
    }
}
