//! Bounded streaming row diff, target-type-aware value normalization, and duplicate-key isolation.

use crate::i18n::tr;
use crate::trf;
use std::collections::{BTreeMap, HashMap};
use std::collections::hash_map::Entry;

use manta_core::connection::{AccessMode, EngineKind};
use manta_core::driver::{ColumnInfo, DriverAdapter, ObjectSchema, ReadBatch, ReadSource, Value};
use manta_core::policy::{ExecutionIntent, check_execution};
use manta_core::{MantaError, Result};
use manta_drivers::sql_util::{quote_ident, quote_qualified};

use crate::compare::DiffStatus;
use crate::grid::{check_filter, object_ref};

/// Maximum rows streamed per side before truncating and requiring a narrower `WHERE` filter.
pub const ROW_COMPARE_CAP: usize = 50_000;

const STREAM_BATCH: usize = 500;
const MAX_DECIMAL_EXPONENT: i32 = 10_000;

/// Column aligned between Source and Target `ObjectSchema` metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AlignedColumn {
    pub source_idx: usize,
    pub target_idx: usize,
    pub source_info: ColumnInfo,
    pub target_info: ColumnInfo,
    pub writable: bool,
}

/// One uniquely keyed row comparison result between Source and Target.
#[derive(Debug, Clone, PartialEq)]
pub struct RowDiffEntry {
    pub key_display: String,
    pub status: DiffStatus,
    pub checked: bool,
    pub source_values: Vec<Value>,
    pub target_values: Vec<Value>,
    pub changed_col_indices: Vec<usize>,
}

/// Summary status and selection counts for a [`RowDiffResult`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RowDiffCounts {
    pub only_source: usize,
    pub different: usize,
    pub only_target: usize,
    pub identical: usize,
    pub selected: usize,
}

/// Result of a bounded ordered row comparison between two tables.
#[derive(Debug, Clone, PartialEq)]
pub struct RowDiffResult {
    pub table_name: String,
    pub source_engine: EngineKind,
    pub target_engine: EngineKind,
    pub source_schema: Option<String>,
    pub target_schema: Option<String>,
    pub key_columns: Vec<String>,
    /// Indices into `compared_columns`, preserving `key_columns` order.
    pub key_col_indices: Vec<usize>,
    pub compared_columns: Vec<AlignedColumn>,
    pub source_only_columns: Vec<String>,
    pub target_only_columns: Vec<String>,
    pub entries: Vec<RowDiffEntry>,
    pub source_rows_read: usize,
    pub target_rows_read: usize,
    pub source_truncated: bool,
    pub target_truncated: bool,
    pub duplicate_source_keys: usize,
    pub duplicate_target_keys: usize,
}

impl RowDiffResult {
    /// Returns `true` when either Source or Target hit the streaming row cap.
    pub fn is_truncated(&self) -> bool {
        self.source_truncated || self.target_truncated
    }

    /// Returns status and selection counts across all row diff entries.
    pub fn counts(&self) -> RowDiffCounts {
        let mut counts = RowDiffCounts::default();
        for entry in &self.entries {
            match entry.status {
                DiffStatus::OnlySource => counts.only_source += 1,
                DiffStatus::Different => counts.different += 1,
                DiffStatus::OnlyTarget => counts.only_target += 1,
                DiffStatus::Identical => counts.identical += 1,
            }
            if entry.checked {
                counts.selected += 1;
            }
        }
        counts
    }

    /// Checks non-destructive differences (`OnlySource`, `Different`) and unchecks `OnlyTarget`/`Identical`.
    pub fn select_safe(&mut self) {
        for entry in &mut self.entries {
            entry.checked = matches!(entry.status, DiffStatus::OnlySource | DiffStatus::Different);
        }
    }

    /// Checks all differing rows (`OnlySource`, `Different`, `OnlyTarget`) and keeps `Identical` unchecked.
    pub fn select_all(&mut self) {
        for entry in &mut self.entries {
            entry.checked = entry.status != DiffStatus::Identical;
        }
    }

    /// Unchecks all row diff entries.
    pub fn clear_selection(&mut self) {
        for entry in &mut self.entries {
            entry.checked = false;
        }
    }
}

fn is_case_sensitive(source_engine: EngineKind, target_engine: EngineKind) -> bool {
    source_engine == EngineKind::Postgres && target_engine == EngineKind::Postgres
}

fn names_match(case_sensitive: bool, a: &str, b: &str) -> bool {
    if case_sensitive {
        a.trim() == b.trim()
    } else {
        a.trim().eq_ignore_ascii_case(b.trim())
    }
}

fn effective_schema<'a>(
    engine: EngineKind,
    db: &'a str,
    obj: &'a ObjectSchema,
) -> Option<&'a str> {
    match engine {
        EngineKind::Postgres => obj.schema.as_deref().filter(|s| !s.trim().is_empty()),
        EngineKind::MySql | EngineKind::MariaDb => obj
            .schema
            .as_deref()
            .or_else(|| (!db.trim().is_empty()).then_some(db))
            .filter(|s| !s.trim().is_empty()),
        EngineKind::Sqlite => obj
            .schema
            .as_deref()
            .filter(|s| !s.trim().is_empty() && *s != "main"),
        _ => obj.schema.as_deref().filter(|s| !s.trim().is_empty()),
    }
}

struct ColumnAlignment {
    compared_columns: Vec<AlignedColumn>,
    source_only_columns: Vec<String>,
    target_only_columns: Vec<String>,
    key_col_indices: Vec<usize>,
}

fn align_columns(
    source_engine: EngineKind,
    target_engine: EngineKind,
    source_schema: &ObjectSchema,
    target_schema: &ObjectSchema,
    key_columns: &[String],
) -> Result<ColumnAlignment> {
    if key_columns.is_empty() {
        return Err(MantaError::QueryRejected(
            tr("at least one key column is required for row comparison").into(),
        ));
    }

    let case_sensitive = is_case_sensitive(source_engine, target_engine);
    let mut matched_targets = vec![false; target_schema.columns.len()];
    let mut compared_columns = Vec::new();
    let mut source_only_columns = Vec::new();

    for (source_idx, src_col) in source_schema.columns.iter().enumerate() {
        let matched = target_schema
            .columns
            .iter()
            .enumerate()
            .position(|(idx, tgt_col)| {
                !matched_targets[idx] && names_match(case_sensitive, &src_col.name, &tgt_col.name)
            });

        if let Some(target_idx) = matched {
            matched_targets[target_idx] = true;
            let tgt_col = &target_schema.columns[target_idx];
            compared_columns.push(AlignedColumn {
                source_idx,
                target_idx,
                source_info: src_col.clone(),
                target_info: tgt_col.clone(),
                writable: !tgt_col.is_generated,
            });
        } else {
            source_only_columns.push(src_col.name.clone());
        }
    }

    let mut target_only_columns = Vec::new();
    for (idx, tgt_col) in target_schema.columns.iter().enumerate() {
        if !matched_targets[idx] {
            target_only_columns.push(tgt_col.name.clone());
        }
    }

    let mut key_col_indices = Vec::with_capacity(key_columns.len());
    for key_name in key_columns {
        let Some(col_idx) = compared_columns
            .iter()
            .position(|c| names_match(case_sensitive, &c.source_info.name, key_name))
        else {
            return Err(MantaError::QueryRejected(trf!("key column '{column}' must exist in both source and target tables", column = key_name)));
        };
        if key_col_indices.contains(&col_idx) {
            return Err(MantaError::QueryRejected(trf!("duplicate key column '{column}' in key specification", column = key_name)));
        }
        key_col_indices.push(col_idx);
    }

    Ok(ColumnAlignment {
        compared_columns,
        source_only_columns,
        target_only_columns,
        key_col_indices,
    })
}

/// Builds and policy-validates a deterministic ordered `SELECT` query for bounded row streaming.
pub fn build_ordered_select_sql(
    engine: EngineKind,
    schema: Option<&str>,
    table: &str,
    columns: &[String],
    key_columns: &[String],
    where_filter: Option<&str>,
) -> Result<String> {
    if columns.is_empty() {
        return Err(MantaError::QueryRejected(
            tr("at least one column is required for row comparison").into(),
        ));
    }
    if key_columns.is_empty() {
        return Err(MantaError::QueryRejected(
            tr("at least one key column is required for ordered row streaming").into(),
        ));
    }

    let validated_filter = match where_filter {
        Some(raw) => {
            let obj = object_ref(engine, schema, table);
            check_filter(engine, AccessMode::ReadOnly, &obj, raw)
                .map_err(MantaError::QueryRejected)?
        }
        None => None,
    };

    let projection = columns
        .iter()
        .map(|c| quote_ident(engine, c))
        .collect::<Vec<_>>()
        .join(", ");
    let qualified = quote_qualified(engine, schema, table);
    let where_clause = match validated_filter {
        Some(f) => format!(" WHERE ({f})"),
        None => String::new(),
    };
    let order_by = key_columns
        .iter()
        .map(|k| format!("{} ASC", quote_ident(engine, k)))
        .collect::<Vec<_>>()
        .join(", ");

    let sql = format!("SELECT {projection} FROM {qualified}{where_clause} ORDER BY {order_by}");
    check_execution(engine, AccessMode::ReadOnly, ExecutionIntent::Read, &sql)?;
    Ok(sql)
}

fn base_type_word(data_type: &str) -> (String, String) {
    let full = data_type.trim().to_ascii_lowercase();
    let base = full.split('(').next().unwrap_or(&full).trim().to_string();
    let word = base.split_whitespace().next().unwrap_or(&base).to_string();
    (full, word)
}

fn is_bool_type(data_type: &str) -> bool {
    let (full, word) = base_type_word(data_type);
    full == "tinyint(1)"
        || full.starts_with("tinyint(1) ")
        || matches!(word.as_str(), "bool" | "boolean")
}

fn is_json_type(data_type: &str) -> bool {
    let (_, word) = base_type_word(data_type);
    matches!(word.as_str(), "json" | "jsonb")
}

fn is_numeric_type(data_type: &str) -> bool {
    if is_bool_type(data_type) {
        return false;
    }
    let (full, word) = base_type_word(data_type);
    let base = full.split('(').next().unwrap_or(&full).trim();
    matches!(
        word.as_str(),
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
            | "decimal"
            | "numeric"
            | "dec"
            | "fixed"
            | "money"
            | "smallmoney"
            | "number"
            | "float"
            | "float4"
            | "float8"
            | "double"
            | "real"
    ) || base.contains("decimal")
        || base.contains("numeric")
        || base.contains("double")
        || base.contains("float")
}

fn canonical_json_string(value: &serde_json::Value) -> String {
    match value {
        serde_json::Value::Null => "null".to_string(),
        serde_json::Value::Bool(b) => b.to_string(),
        serde_json::Value::Number(n) => n.to_string(),
        serde_json::Value::String(s) => serde_json::to_string(s).unwrap_or_default(),
        serde_json::Value::Array(items) => {
            let parts: Vec<String> = items.iter().map(canonical_json_string).collect();
            format!("[{}]", parts.join(","))
        }
        serde_json::Value::Object(map) => {
            let sorted: BTreeMap<&str, &serde_json::Value> =
                map.iter().map(|(k, v)| (k.as_str(), v)).collect();
            let parts: Vec<String> = sorted
                .into_iter()
                .map(|(k, v)| {
                    let key_json = serde_json::to_string(k).unwrap_or_default();
                    format!("{key_json}:{}", canonical_json_string(v))
                })
                .collect();
            format!("{{{}}}", parts.join(","))
        }
    }
}

fn normalize_decimal_str(raw: &str) -> Option<String> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }

    let (negative, unsigned) = if let Some(rest) = s.strip_prefix('-') {
        (true, rest)
    } else if let Some(rest) = s.strip_prefix('+') {
        (false, rest)
    } else {
        (false, s)
    };

    let (mantissa, exp) = match unsigned.split_once(['e', 'E']) {
        Some((m, e)) => {
            if e.is_empty() {
                return None;
            }
            let parsed_exp: i32 = e.parse().ok()?;
            if parsed_exp.abs() > MAX_DECIMAL_EXPONENT {
                return None;
            }
            (m, parsed_exp)
        }
        None => (unsigned, 0),
    };

    let (int_part, frac_part) = match mantissa.split_once('.') {
        Some((i, f)) => (i, f),
        None => (mantissa, ""),
    };

    if int_part.is_empty() && frac_part.is_empty() {
        return None;
    }
    if !int_part.bytes().all(|b| b.is_ascii_digit())
        || !frac_part.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }

    let mut digits = String::with_capacity(int_part.len() + frac_part.len());
    digits.push_str(int_part);
    digits.push_str(frac_part);

    if digits.bytes().all(|b| b == b'0') {
        return Some("0".to_string());
    }

    let point = int_part.len() as i32 + exp;
    let (int_raw, frac_raw) = if point <= 0 {
        let mut frac = "0".repeat((-point) as usize);
        frac.push_str(&digits);
        ("0".to_string(), frac)
    } else if (point as usize) >= digits.len() {
        let mut whole = digits;
        whole.push_str(&"0".repeat(point as usize - whole.len()));
        (whole, String::new())
    } else {
        let idx = point as usize;
        (digits[..idx].to_string(), digits[idx..].to_string())
    };

    let int_trimmed = int_raw.trim_start_matches('0');
    let int_norm = if int_trimmed.is_empty() {
        "0"
    } else {
        int_trimmed
    };
    let frac_norm = frac_raw.trim_end_matches('0');

    let mut out = String::new();
    if negative {
        out.push('-');
    }
    out.push_str(int_norm);
    if !frac_norm.is_empty() {
        out.push('.');
        out.push_str(frac_norm);
    }
    Some(out)
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum CanonicalValue {
    Null,
    Bool(bool),
    Decimal(String),
    Json(String),
    FloatNan,
    FloatInf(bool),
    FloatBits(u64),
    Int(i64),
    Text(String),
    Bytes(Vec<u8>),
}

impl CanonicalValue {
    fn from_value(value: &Value, src_type: &str, dst_type: &str) -> Self {
        if matches!(value, Value::Null) {
            return Self::Null;
        }

        if is_bool_type(src_type) || is_bool_type(dst_type) {
            match value {
                Value::Bool(b) => return Self::Bool(*b),
                Value::Int(1) => return Self::Bool(true),
                Value::Int(0) => return Self::Bool(false),
                _ => {}
            }
        }

        if is_json_type(src_type) || is_json_type(dst_type) {
            match value {
                Value::Json(j) => return Self::Json(canonical_json_string(j)),
                Value::Text(s) => {
                    if let Ok(j) = serde_json::from_str::<serde_json::Value>(s) {
                        return Self::Json(canonical_json_string(&j));
                    }
                    return Self::Text(s.clone());
                }
                _ => {}
            }
        }

        if is_numeric_type(src_type) || is_numeric_type(dst_type) {
            match value {
                Value::Int(i) => return Self::Decimal(i.to_string()),
                Value::Float(f) => {
                    if f.is_nan() {
                        return Self::FloatNan;
                    }
                    if f.is_infinite() {
                        return Self::FloatInf(f.is_sign_positive());
                    }
                    if f.fract() == 0.0
                        && *f >= -9_223_372_036_854_775_808.0_f64
                        && *f < 9_223_372_036_854_775_808.0_f64
                    {
                        return Self::Decimal((*f as i128).to_string());
                    }
                    if let Some(d) = normalize_decimal_str(&f.to_string()) {
                        return Self::Decimal(d);
                    }
                    return Self::FloatBits(f.to_bits());
                }
                Value::Text(s) => {
                    if let Some(d) = normalize_decimal_str(s) {
                        return Self::Decimal(d);
                    }
                    return Self::Text(s.clone());
                }
                _ => {}
            }
        }

        match value {
            Value::Null => Self::Null,
            Value::Bool(b) => Self::Bool(*b),
            Value::Int(i) => Self::Int(*i),
            Value::Float(f) => {
                if f.is_nan() {
                    Self::FloatNan
                } else if f.is_infinite() {
                    Self::FloatInf(f.is_sign_positive())
                } else if *f == 0.0 {
                    Self::FloatBits(0.0_f64.to_bits())
                } else {
                    Self::FloatBits(f.to_bits())
                }
            }
            Value::Text(s) => Self::Text(s.clone()),
            Value::Bytes(b) => Self::Bytes(b.clone()),
            Value::Json(j) => Self::Json(canonical_json_string(j)),
        }
    }
}

/// Compares two cell values with target-type-aware cross-engine normalization.
pub fn values_equal(a: &Value, b: &Value, src_type: &str, dst_type: &str) -> bool {
    match (a, b) {
        (Value::Null, Value::Null) => true,
        (Value::Null, _) | (_, Value::Null) => false,
        (Value::Bool(x), Value::Bool(y)) => x == y,
        (Value::Int(x), Value::Int(y)) => x == y,
        (Value::Bytes(x), Value::Bytes(y)) => x == y,
        _ => {
            CanonicalValue::from_value(a, src_type, dst_type)
                == CanonicalValue::from_value(b, src_type, dst_type)
        }
    }
}

type RowKey = Vec<CanonicalValue>;

enum KeyBucket {
    Unique(Vec<Value>),
    Duplicate,
}

fn build_key(row: &[Value], key_col_indices: &[usize], columns: &[AlignedColumn]) -> RowKey {
    key_col_indices
        .iter()
        .map(|&idx| {
            let col = &columns[idx];
            CanonicalValue::from_value(
                &row[idx],
                &col.source_info.data_type,
                &col.target_info.data_type,
            )
        })
        .collect()
}

fn format_key_display(row: &[Value], key_col_indices: &[usize]) -> String {
    if key_col_indices.len() == 1 {
        return row[key_col_indices[0]].to_string();
    }
    key_col_indices
        .iter()
        .map(|&idx| row[idx].to_string())
        .collect::<Vec<_>>()
        .join(" | ")
}

fn index_rows_by_key(
    rows: Vec<Vec<Value>>,
    key_col_indices: &[usize],
    columns: &[AlignedColumn],
) -> (HashMap<RowKey, KeyBucket>, usize) {
    let mut map: HashMap<RowKey, KeyBucket> = HashMap::with_capacity(rows.len());
    let mut duplicate_keys = 0usize;

    for row in rows {
        let key = build_key(&row, key_col_indices, columns);
        match map.entry(key) {
            Entry::Vacant(slot) => {
                slot.insert(KeyBucket::Unique(row));
            }
            Entry::Occupied(mut slot) => {
                if matches!(slot.get(), KeyBucket::Unique(_)) {
                    *slot.get_mut() = KeyBucket::Duplicate;
                    duplicate_keys += 1;
                }
            }
        }
    }

    (map, duplicate_keys)
}

fn status_rank(status: DiffStatus) -> u8 {
    match status {
        DiffStatus::Different => 0,
        DiffStatus::OnlySource => 1,
        DiffStatus::OnlyTarget => 2,
        DiffStatus::Identical => 3,
    }
}

#[allow(clippy::too_many_arguments)]
fn diff_aligned_rows(
    source_engine: EngineKind,
    source_schema: &ObjectSchema,
    source_rows: Vec<Vec<Value>>,
    target_engine: EngineKind,
    target_schema: &ObjectSchema,
    target_rows: Vec<Vec<Value>>,
    key_columns: &[String],
    alignment: ColumnAlignment,
    source_truncated: bool,
    target_truncated: bool,
) -> RowDiffResult {
    let source_rows_read = source_rows.len();
    let target_rows_read = target_rows.len();

    let (src_map, duplicate_source_keys) = index_rows_by_key(
        source_rows,
        &alignment.key_col_indices,
        &alignment.compared_columns,
    );
    let (mut tgt_map, duplicate_target_keys) = index_rows_by_key(
        target_rows,
        &alignment.key_col_indices,
        &alignment.compared_columns,
    );

    let mut entries = Vec::with_capacity(src_map.len().max(tgt_map.len()));

    for (key, src_bucket) in src_map {
        let tgt_bucket = tgt_map.remove(&key);
        let src_row = match src_bucket {
            KeyBucket::Unique(row) => row,
            KeyBucket::Duplicate => continue,
        };

        match tgt_bucket {
            Some(KeyBucket::Duplicate) => continue,
            Some(KeyBucket::Unique(tgt_row)) => {
                let mut changed_col_indices = Vec::new();
                for (col_idx, col) in alignment.compared_columns.iter().enumerate() {
                    if !values_equal(
                        &src_row[col_idx],
                        &tgt_row[col_idx],
                        &col.source_info.data_type,
                        &col.target_info.data_type,
                    ) {
                        changed_col_indices.push(col_idx);
                    }
                }
                let key_display = format_key_display(&src_row, &alignment.key_col_indices);
                let (status, checked) = if changed_col_indices.is_empty() {
                    (DiffStatus::Identical, false)
                } else {
                    (DiffStatus::Different, true)
                };
                entries.push(RowDiffEntry {
                    key_display,
                    status,
                    checked,
                    source_values: src_row,
                    target_values: tgt_row,
                    changed_col_indices,
                });
            }
            None => {
                let key_display = format_key_display(&src_row, &alignment.key_col_indices);
                entries.push(RowDiffEntry {
                    key_display,
                    status: DiffStatus::OnlySource,
                    checked: true,
                    source_values: src_row,
                    target_values: Vec::new(),
                    changed_col_indices: Vec::new(),
                });
            }
        }
    }

    for (_key, tgt_bucket) in tgt_map {
        let KeyBucket::Unique(tgt_row) = tgt_bucket else {
            continue;
        };
        let key_display = format_key_display(&tgt_row, &alignment.key_col_indices);
        entries.push(RowDiffEntry {
            key_display,
            status: DiffStatus::OnlyTarget,
            checked: false,
            source_values: Vec::new(),
            target_values: tgt_row,
            changed_col_indices: Vec::new(),
        });
    }

    entries.sort_by(|a, b| {
        status_rank(a.status)
            .cmp(&status_rank(b.status))
            .then_with(|| a.key_display.cmp(&b.key_display))
    });

    RowDiffResult {
        table_name: source_schema.name.clone(),
        source_engine,
        target_engine,
        source_schema: source_schema.schema.clone(),
        target_schema: target_schema.schema.clone(),
        key_columns: key_columns.to_vec(),
        key_col_indices: alignment.key_col_indices,
        compared_columns: alignment.compared_columns,
        source_only_columns: alignment.source_only_columns,
        target_only_columns: alignment.target_only_columns,
        entries,
        source_rows_read,
        target_rows_read,
        source_truncated,
        target_truncated,
        duplicate_source_keys,
        duplicate_target_keys,
    }
}

fn project_rows(
    side: &str,
    rows: Vec<Vec<Value>>,
    columns: &[AlignedColumn],
    pick_source: bool,
) -> Result<Vec<Vec<Value>>> {
    let mut projected = Vec::with_capacity(rows.len());
    for (row_idx, row) in rows.into_iter().enumerate() {
        let mut aligned = Vec::with_capacity(columns.len());
        for col in columns {
            let idx = if pick_source {
                col.source_idx
            } else {
                col.target_idx
            };
            let val = row.get(idx).cloned().ok_or_else(|| {
                MantaError::Driver(format!(
                    "{side} row {row_idx} has {} values, expected index {idx}",
                    row.len()
                ))
            })?;
            aligned.push(val);
        }
        projected.push(aligned);
    }
    Ok(projected)
}

/// Diffs already-fetched rows in memory using `ObjectSchema` column alignment and canonical key matching.
#[allow(clippy::too_many_arguments)]
pub fn diff_rows_in_memory(
    source_engine: EngineKind,
    source_schema: &ObjectSchema,
    source_rows: Vec<Vec<Value>>,
    target_engine: EngineKind,
    target_schema: &ObjectSchema,
    target_rows: Vec<Vec<Value>>,
    key_columns: &[String],
    source_truncated: bool,
    target_truncated: bool,
) -> Result<RowDiffResult> {
    let alignment = align_columns(
        source_engine,
        target_engine,
        source_schema,
        target_schema,
        key_columns,
    )?;
    let aligned_source = project_rows("source", source_rows, &alignment.compared_columns, true)?;
    let aligned_target = project_rows("target", target_rows, &alignment.compared_columns, false)?;
    Ok(diff_aligned_rows(
        source_engine,
        source_schema,
        aligned_source,
        target_engine,
        target_schema,
        aligned_target,
        key_columns,
        alignment,
        source_truncated,
        target_truncated,
    ))
}

async fn stream_table_capped(
    driver: &dyn DriverAdapter,
    db: &str,
    sql: String,
    expected_width: usize,
    cap: usize,
) -> Result<(Vec<Vec<Value>>, bool)> {
    let (tx, mut rx) = tokio::sync::mpsc::channel(4);
    let source = ReadSource::Query(sql);
    let stream_fut = driver.stream_read(db, source, STREAM_BATCH, tx);
    let recv_fut = async move {
        let mut rows = Vec::new();
        let mut truncated = false;
        while let Some(batch) = rx.recv().await {
            match batch {
                ReadBatch::Columns(_) => {}
                ReadBatch::Rows(batch_rows) => {
                    for row in batch_rows {
                        if row.len() != expected_width {
                            return Err(MantaError::Driver(format!(
                                "streamed row width {} does not match expected {expected_width} aligned columns",
                                row.len()
                            )));
                        }
                        if rows.len() >= cap {
                            truncated = true;
                            drop(rx);
                            return Ok((rows, truncated));
                        }
                        rows.push(row);
                    }
                }
            }
        }
        Ok((rows, truncated))
    };

    let (stream_res, recv_res) = tokio::join!(stream_fut, recv_fut);
    let (rows, truncated) = recv_res?;
    if !truncated {
        stream_res?;
    }
    Ok((rows, truncated))
}

/// Concurrently streams Source and Target rows in deterministic key order up to `cap` rows per side and diffs them.
#[allow(clippy::too_many_arguments)]
pub async fn fetch_and_diff_rows(
    source_driver: &dyn DriverAdapter,
    source_db: &str,
    source_engine: EngineKind,
    source_schema: &ObjectSchema,
    target_driver: &dyn DriverAdapter,
    target_db: &str,
    target_engine: EngineKind,
    target_schema: &ObjectSchema,
    key_columns: &[String],
    where_filter: Option<&str>,
    cap: usize,
) -> Result<RowDiffResult> {
    let alignment = align_columns(
        source_engine,
        target_engine,
        source_schema,
        target_schema,
        key_columns,
    )?;

    let src_cols: Vec<String> = alignment
        .compared_columns
        .iter()
        .map(|c| c.source_info.name.clone())
        .collect();
    let tgt_cols: Vec<String> = alignment
        .compared_columns
        .iter()
        .map(|c| c.target_info.name.clone())
        .collect();
    let src_keys: Vec<String> = alignment
        .key_col_indices
        .iter()
        .map(|&idx| alignment.compared_columns[idx].source_info.name.clone())
        .collect();
    let tgt_keys: Vec<String> = alignment
        .key_col_indices
        .iter()
        .map(|&idx| alignment.compared_columns[idx].target_info.name.clone())
        .collect();

    let src_sql = build_ordered_select_sql(
        source_engine,
        effective_schema(source_engine, source_db, source_schema),
        &source_schema.name,
        &src_cols,
        &src_keys,
        where_filter,
    )?;
    let tgt_sql = build_ordered_select_sql(
        target_engine,
        effective_schema(target_engine, target_db, target_schema),
        &target_schema.name,
        &tgt_cols,
        &tgt_keys,
        where_filter,
    )?;

    let width = alignment.compared_columns.len();
    let ((src_rows, src_truncated), (tgt_rows, tgt_truncated)) = tokio::try_join!(
        stream_table_capped(source_driver, source_db, src_sql, width, cap),
        stream_table_capped(target_driver, target_db, tgt_sql, width, cap),
    )?;

    Ok(diff_aligned_rows(
        source_engine,
        source_schema,
        src_rows,
        target_engine,
        target_schema,
        tgt_rows,
        key_columns,
        alignment,
        src_truncated,
        tgt_truncated,
    ))
}

#[cfg(test)]
mod tests {
    use std::future::Future;
    use std::path::Path;
    use std::pin::Pin;

    use manta_core::connection::{ConnectionConfig, EngineKind, EnvTag, ResolvedSecrets};
    use manta_core::driver::{
        ColumnInfo, DriverAdapter, DriverCapabilities, ObjectSchema, PageRequest, QueryResult,
        ReadBatch, ReadSource, SchemaSummary, Value,
    };
    use manta_drivers::sqlite::SqliteDriver;
    use tempfile::TempDir;

    use super::*;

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

    fn schema_with_cols(name: &str, columns: Vec<ColumnInfo>) -> ObjectSchema {
        ObjectSchema {
            name: name.to_string(),
            schema: None,
            kind: "table".to_string(),
            columns,
            indexes: Vec::new(),
            foreign_keys: Vec::new(),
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
    fn classifies_rows_and_defaults_only_target_unchecked() {
        let src_schema = schema_with_cols(
            "items",
            vec![
                col("id", "integer", true),
                col("name", "text", false),
                col("price", "integer", false),
            ],
        );
        let tgt_schema = schema_with_cols(
            "items",
            vec![
                col("id", "integer", true),
                col("name", "text", false),
                col("price", "integer", false),
            ],
        );

        let src_rows = vec![
            vec![Value::Int(1), Value::Text("same".into()), Value::Int(10)],
            vec![Value::Int(2), Value::Text("changed".into()), Value::Int(25)],
            vec![Value::Int(3), Value::Text("new".into()), Value::Int(30)],
        ];
        let tgt_rows = vec![
            vec![Value::Int(1), Value::Text("same".into()), Value::Int(10)],
            vec![Value::Int(2), Value::Text("changed".into()), Value::Int(20)],
            vec![Value::Int(4), Value::Text("stale".into()), Value::Int(40)],
        ];

        let mut diff = diff_rows_in_memory(
            EngineKind::Sqlite,
            &src_schema,
            src_rows,
            EngineKind::Sqlite,
            &tgt_schema,
            tgt_rows,
            &["id".to_string()],
            false,
            false,
        )
        .expect("diff rows");

        assert_eq!(diff.key_col_indices, vec![0]);
        assert!(!diff.is_truncated());

        let statuses: Vec<DiffStatus> = diff.entries.iter().map(|e| e.status).collect();
        assert_eq!(
            statuses,
            vec![
                DiffStatus::Different,
                DiffStatus::OnlySource,
                DiffStatus::OnlyTarget,
                DiffStatus::Identical,
            ]
        );

        // Different
        assert!(diff.entries[0].checked);
        assert_eq!(diff.entries[0].key_display, "2");
        assert_eq!(diff.entries[0].changed_col_indices, vec![2]);
        assert_eq!(diff.entries[0].source_values.len(), 3);
        assert_eq!(diff.entries[0].target_values.len(), 3);

        // OnlySource
        assert!(diff.entries[1].checked);
        assert_eq!(diff.entries[1].key_display, "3");
        assert_eq!(diff.entries[1].source_values.len(), 3);
        assert!(diff.entries[1].target_values.is_empty());

        // OnlyTarget (destructive -> unchecked by default)
        assert!(!diff.entries[2].checked);
        assert_eq!(diff.entries[2].key_display, "4");
        assert!(diff.entries[2].source_values.is_empty());
        assert_eq!(diff.entries[2].target_values.len(), 3);

        // Identical
        assert!(!diff.entries[3].checked);
        assert_eq!(diff.entries[3].key_display, "1");

        let counts = diff.counts();
        assert_eq!(
            counts,
            RowDiffCounts {
                only_source: 1,
                different: 1,
                only_target: 1,
                identical: 1,
                selected: 2,
            }
        );

        diff.select_all();
        assert_eq!(diff.counts().selected, 3);
        diff.select_safe();
        assert_eq!(diff.counts().selected, 2);
        diff.clear_selection();
        assert_eq!(diff.counts().selected, 0);
    }

    #[test]
    fn cross_engine_value_normalization_handles_bool_json_and_decimal() {
        assert!(values_equal(
            &Value::Bool(true),
            &Value::Int(1),
            "boolean",
            "tinyint(1)"
        ));
        assert!(values_equal(
            &Value::Bool(false),
            &Value::Int(0),
            "boolean",
            "tinyint(1)"
        ));
        assert!(values_equal(
            &Value::Json(serde_json::json!({"b": 2, "a": 1})),
            &Value::Text(r#"{"a":1, "b":2}"#.into()),
            "jsonb",
            "text"
        ));
        assert!(values_equal(
            &Value::Text("12.50".into()),
            &Value::Float(12.5),
            "numeric",
            "real"
        ));
        assert!(values_equal(
            &Value::Text("42.00".into()),
            &Value::Int(42),
            "numeric",
            "integer"
        ));
        assert!(values_equal(
            &Value::Float(f64::NAN),
            &Value::Float(f64::NAN),
            "double precision",
            "real"
        ));
        assert!(!values_equal(
            &Value::Int(1),
            &Value::Int(0),
            "integer",
            "integer"
        ));
        // Text columns must not normalize numeric formatting.
        assert!(!values_equal(
            &Value::Text("00123".into()),
            &Value::Text("123".into()),
            "text",
            "text"
        ));
    }

    #[test]
    fn duplicate_keys_are_flagged_and_excluded_from_diff_entries() {
        let schema = schema_with_cols(
            "logs",
            vec![col("k", "text", false), col("val", "text", false)],
        );

        let src_rows = vec![
            vec![Value::Text("dup".into()), Value::Text("a".into())],
            vec![Value::Text("dup".into()), Value::Text("b".into())],
            vec![Value::Text("uniq".into()), Value::Text("src".into())],
        ];
        let tgt_rows = vec![
            vec![Value::Text("dup".into()), Value::Text("a".into())],
            vec![Value::Text("tdup".into()), Value::Text("x".into())],
            vec![Value::Text("tdup".into()), Value::Text("y".into())],
            vec![Value::Text("uniq".into()), Value::Text("tgt".into())],
        ];

        let diff = diff_rows_in_memory(
            EngineKind::Sqlite,
            &schema,
            src_rows,
            EngineKind::Sqlite,
            &schema,
            tgt_rows,
            &["k".to_string()],
            false,
            false,
        )
        .expect("diff rows with duplicates");

        assert_eq!(diff.duplicate_source_keys, 1);
        assert_eq!(diff.duplicate_target_keys, 1);
        assert_eq!(diff.entries.len(), 1);
        assert_eq!(diff.entries[0].key_display, "uniq");
        assert_eq!(diff.entries[0].status, DiffStatus::Different);
    }

    #[test]
    fn rejects_invalid_where_filter_and_builds_deterministic_order_by() {
        let cols = vec!["k1".into(), "k2".into(), "val".into()];
        let keys = vec!["k1".into(), "k2".into()];

        let bad = build_ordered_select_sql(
            EngineKind::Postgres,
            Some("public"),
            "users",
            &cols,
            &keys,
            Some("1=1; DROP TABLE users"),
        );
        assert!(bad.is_err(), "expected malicious filter to be rejected");

        let sneaky_parens = build_ordered_select_sql(
            EngineKind::Postgres,
            Some("public"),
            "users",
            &cols,
            &keys,
            Some("1=1) UNION SELECT 1, 2, 3 --"),
        );
        assert!(
            sneaky_parens.is_err(),
            "expected unbalanced paren filter to be rejected"
        );

        let ok = build_ordered_select_sql(
            EngineKind::Postgres,
            Some("public"),
            "users",
            &cols,
            &keys,
            Some("active = true"),
        )
        .expect("valid filter");
        assert_eq!(
            ok,
            r#"SELECT "k1", "k2", "val" FROM "public"."users" WHERE (active = true) ORDER BY "k1" ASC, "k2" ASC"#
        );
    }

    #[test]
    fn aligns_reordered_columns_tracks_only_columns_and_matches_cross_engine_keys() {
        let mut gen_col = col("computed", "integer", false);
        gen_col.is_generated = true;

        let src_schema = schema_with_cols(
            "metrics",
            vec![
                col("src_extra", "text", false),
                col("flag", "boolean", true),
                col("amount", "numeric", true),
                col("computed", "integer", false),
            ],
        );
        let tgt_schema = schema_with_cols(
            "metrics",
            vec![
                col("amount", "real", true),
                col("tgt_extra", "text", false),
                col("flag", "tinyint(1)", true),
                gen_col,
            ],
        );

        let src_rows = vec![vec![
            Value::Text("ignored_src".into()),
            Value::Bool(true),
            Value::Text("42.00".into()),
            Value::Int(99),
        ]];
        let tgt_rows = vec![vec![
            Value::Float(42.0),
            Value::Text("ignored_tgt".into()),
            Value::Int(1),
            Value::Int(99),
        ]];

        let diff = diff_rows_in_memory(
            EngineKind::Postgres,
            &src_schema,
            src_rows,
            EngineKind::MySql,
            &tgt_schema,
            tgt_rows,
            &["amount".to_string(), "flag".to_string()],
            false,
            false,
        )
        .expect("cross-engine aligned diff");

        assert_eq!(diff.source_only_columns, vec!["src_extra"]);
        assert_eq!(diff.target_only_columns, vec!["tgt_extra"]);
        // compared_columns follow source order: [flag, amount, computed]
        assert_eq!(diff.compared_columns.len(), 3);
        assert!(diff.compared_columns[0].writable);
        assert!(diff.compared_columns[1].writable);
        assert!(!diff.compared_columns[2].writable);
        // key_col_indices preserve key_columns order: [amount -> 1, flag -> 0]
        assert_eq!(diff.key_col_indices, vec![1, 0]);
        assert_eq!(diff.entries.len(), 1);
        assert_eq!(diff.entries[0].status, DiffStatus::Identical);
    }

    #[tokio::test]
    async fn sqlite_e2e_streaming_diff_and_truncation_cap() {
        let dir = TempDir::new().unwrap();
        let src_drv = open_sqlite(dir.path(), "src.db").await;
        let tgt_drv = open_sqlite(dir.path(), "tgt.db").await;

        let create_sql = "CREATE TABLE events (
            tenant_id INTEGER NOT NULL,
            seq INTEGER NOT NULL,
            payload TEXT NOT NULL,
            region TEXT NOT NULL,
            PRIMARY KEY (tenant_id, seq)
        )";
        src_drv.execute_write("main", create_sql).await.unwrap();
        tgt_drv.execute_write("main", create_sql).await.unwrap();

        // Insert 15 rows in tenant 1 (plus 2 rows in tenant 2 filtered out by WHERE).
        let mut src_inserts = Vec::new();
        let mut tgt_inserts = Vec::new();
        for i in 1..=15 {
            src_inserts.push(format!(
                "INSERT INTO events VALUES (1, {i}, 'src_{i}', 'us')"
            ));
            let tgt_payload = if i == 5 {
                "tgt_changed".to_string()
            } else {
                format!("src_{i}")
            };
            if i != 15 {
                tgt_inserts.push(format!(
                    "INSERT INTO events VALUES (1, {i}, '{tgt_payload}', 'us')"
                ));
            }
        }
        // Row only in target within filter
        tgt_inserts.push("INSERT INTO events VALUES (1, 16, 'only_tgt', 'us')".into());
        // Extra tenant rows outside WHERE filter
        src_inserts.push("INSERT INTO events VALUES (2, 1, 'ignored', 'eu')".into());
        tgt_inserts.push("INSERT INTO events VALUES (2, 2, 'ignored', 'eu')".into());

        src_drv
            .execute_script("main", &src_inserts, true, None)
            .await
            .unwrap();
        tgt_drv
            .execute_script("main", &tgt_inserts, true, None)
            .await
            .unwrap();

        let src_schema = src_drv
            .get_schema("main", Some("events"))
            .await
            .unwrap()
            .objects
            .into_iter()
            .next()
            .unwrap();
        let tgt_schema = tgt_drv
            .get_schema("main", Some("events"))
            .await
            .unwrap()
            .objects
            .into_iter()
            .next()
            .unwrap();

        let keys = vec!["tenant_id".to_string(), "seq".to_string()];

        // Cap = 10 -> truncated
        let truncated_diff = fetch_and_diff_rows(
            &src_drv,
            "main",
            EngineKind::Sqlite,
            &src_schema,
            &tgt_drv,
            "main",
            EngineKind::Sqlite,
            &tgt_schema,
            &keys,
            Some("tenant_id = 1"),
            10,
        )
        .await
        .expect("truncated fetch_and_diff_rows");

        assert!(truncated_diff.source_truncated);
        assert!(truncated_diff.target_truncated);
        assert!(truncated_diff.is_truncated());
        assert_eq!(truncated_diff.source_rows_read, 10);
        assert_eq!(truncated_diff.target_rows_read, 10);

        // Cap = ROW_COMPARE_CAP (50_000) -> full accurate diff of filtered slice (15 src, 15 tgt)
        let full_diff = fetch_and_diff_rows(
            &src_drv,
            "main",
            EngineKind::Sqlite,
            &src_schema,
            &tgt_drv,
            "main",
            EngineKind::Sqlite,
            &tgt_schema,
            &keys,
            Some("tenant_id = 1"),
            ROW_COMPARE_CAP,
        )
        .await
        .expect("full fetch_and_diff_rows");

        assert!(!full_diff.source_truncated);
        assert!(!full_diff.target_truncated);
        assert!(!full_diff.is_truncated());
        assert_eq!(full_diff.source_rows_read, 15);
        assert_eq!(full_diff.target_rows_read, 15);
        assert_eq!(full_diff.key_col_indices, vec![0, 1]);

        let counts = full_diff.counts();
        assert_eq!(
            counts,
            RowDiffCounts {
                only_source: 1, // (1, 15)
                different: 1,   // (1, 5)
                only_target: 1, // (1, 16)
                identical: 13,  // (1, 1..=4, 6..=14)
                selected: 2,
            }
        );
    }

    struct ClosedChannelErrorDriver {
        total_rows: usize,
    }

    impl DriverAdapter for ClosedChannelErrorDriver {
        fn engine(&self) -> EngineKind {
            EngineKind::Sqlite
        }

        fn capabilities(&self) -> DriverCapabilities {
            DriverCapabilities::default()
        }

        fn list_databases<'life0, 'async_trait>(
            &'life0 self,
        ) -> Pin<Box<dyn Future<Output = Result<Vec<String>>> + Send + 'async_trait>>
        where
            'life0: 'async_trait,
            Self: 'async_trait,
        {
            Box::pin(async { unimplemented!() })
        }

        fn get_schema<'life0, 'life1, 'life2, 'async_trait>(
            &'life0 self,
            _database: &'life1 str,
            _object: Option<&'life2 str>,
        ) -> Pin<Box<dyn Future<Output = Result<SchemaSummary>> + Send + 'async_trait>>
        where
            'life0: 'async_trait,
            'life1: 'async_trait,
            'life2: 'async_trait,
            Self: 'async_trait,
        {
            Box::pin(async { unimplemented!() })
        }

        fn fetch_page<'life0, 'life1, 'async_trait>(
            &'life0 self,
            _database: &'life1 str,
            _req: PageRequest,
        ) -> Pin<Box<dyn Future<Output = Result<QueryResult>> + Send + 'async_trait>>
        where
            'life0: 'async_trait,
            'life1: 'async_trait,
            Self: 'async_trait,
        {
            Box::pin(async { unimplemented!() })
        }

        fn execute_read<'life0, 'life1, 'life2, 'async_trait>(
            &'life0 self,
            _database: &'life1 str,
            _query: &'life2 str,
            _limit: Option<usize>,
        ) -> Pin<Box<dyn Future<Output = Result<QueryResult>> + Send + 'async_trait>>
        where
            'life0: 'async_trait,
            'life1: 'async_trait,
            'life2: 'async_trait,
            Self: 'async_trait,
        {
            Box::pin(async { unimplemented!() })
        }

        fn stream_read<'life0, 'life1, 'async_trait>(
            &'life0 self,
            _database: &'life1 str,
            _source: ReadSource,
            batch: usize,
            tx: tokio::sync::mpsc::Sender<ReadBatch>,
        ) -> Pin<Box<dyn Future<Output = Result<u64>> + Send + 'async_trait>>
        where
            'life0: 'async_trait,
            'life1: 'async_trait,
            Self: 'async_trait,
        {
            let total_rows = self.total_rows;
            Box::pin(async move {
                let batch = batch.max(1);
                if tx.send(ReadBatch::Columns(Vec::new())).await.is_err() {
                    return Err(MantaError::Driver("receiver dropped on columns".into()));
                }
                let mut idx = 0usize;
                while idx < total_rows {
                    let end = (idx + batch).min(total_rows);
                    let rows: Vec<Vec<Value>> = (idx..end)
                        .map(|i| vec![Value::Int(i as i64), Value::Text(format!("row_{i}"))])
                        .collect();
                    if tx.send(ReadBatch::Rows(rows)).await.is_err() {
                        return Err(MantaError::Driver("receiver dropped mid-stream".into()));
                    }
                    idx = end;
                }
                Ok(total_rows as u64)
            })
        }

        fn execute_write<'life0, 'life1, 'life2, 'async_trait>(
            &'life0 self,
            _database: &'life1 str,
            _statement: &'life2 str,
        ) -> Pin<Box<dyn Future<Output = Result<QueryResult>> + Send + 'async_trait>>
        where
            'life0: 'async_trait,
            'life1: 'async_trait,
            'life2: 'async_trait,
            Self: 'async_trait,
        {
            Box::pin(async { unimplemented!() })
        }

        fn apply_edits<'life0, 'life1, 'life2, 'life3, 'async_trait>(
            &'life0 self,
            _database: &'life1 str,
            _table: &'life2 str,
            _edits: &'life3 [manta_core::driver::CellEdit],
        ) -> Pin<Box<dyn Future<Output = Result<u64>> + Send + 'async_trait>>
        where
            'life0: 'async_trait,
            'life1: 'async_trait,
            'life2: 'async_trait,
            'life3: 'async_trait,
            Self: 'async_trait,
        {
            Box::pin(async { unimplemented!() })
        }

        fn close<'life0, 'async_trait>(
            &'life0 self,
        ) -> Pin<Box<dyn Future<Output = Result<()>> + Send + 'async_trait>>
        where
            'life0: 'async_trait,
            Self: 'async_trait,
        {
            Box::pin(async { Ok(()) })
        }
    }

    #[tokio::test]
    async fn multi_batch_truncation_succeeds_even_when_driver_errors_on_closed_channel() {
        let schema = schema_with_cols(
            "big_tbl",
            vec![col("id", "integer", true), col("name", "text", false)],
        );
        // > STREAM_BATCH * channel_capacity (500 * 4 = 2000) so tx.send blocks and hits closed rx.
        let src_drv = ClosedChannelErrorDriver { total_rows: 3_500 };
        let tgt_drv = ClosedChannelErrorDriver { total_rows: 10 };

        let diff = fetch_and_diff_rows(
            &src_drv,
            "main",
            EngineKind::Sqlite,
            &schema,
            &tgt_drv,
            "main",
            EngineKind::Sqlite,
            &schema,
            &["id".to_string()],
            None,
            550,
        )
        .await
        .expect("truncation should succeed even if driver returns Err on dropped rx");

        assert!(diff.source_truncated);
        assert!(!diff.target_truncated);
        assert!(diff.is_truncated());
        assert_eq!(diff.source_rows_read, 550);
        assert_eq!(diff.target_rows_read, 10);
    }

    #[tokio::test]
    async fn sqlite_e2e_multi_batch_truncation_over_stream_batch() {
        let dir = TempDir::new().unwrap();
        let src_drv = open_sqlite(dir.path(), "src_big.db").await;
        let tgt_drv = open_sqlite(dir.path(), "tgt_big.db").await;

        let seed = "CREATE TABLE big_events (id INTEGER PRIMARY KEY, val TEXT NOT NULL);
            WITH RECURSIVE seq(i) AS (
                SELECT 1 UNION ALL SELECT i + 1 FROM seq WHERE i < 650
            )
            INSERT INTO big_events SELECT i, 'v' || i FROM seq;";
        src_drv.execute_write("main", seed).await.unwrap();
        tgt_drv.execute_write("main", seed).await.unwrap();

        let src_schema = src_drv
            .get_schema("main", Some("big_events"))
            .await
            .unwrap()
            .objects
            .into_iter()
            .next()
            .unwrap();
        let tgt_schema = tgt_drv
            .get_schema("main", Some("big_events"))
            .await
            .unwrap()
            .objects
            .into_iter()
            .next()
            .unwrap();

        let diff = fetch_and_diff_rows(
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
            550,
        )
        .await
        .expect("multi-batch sqlite truncation");

        assert!(diff.source_truncated);
        assert!(diff.target_truncated);
        assert!(diff.is_truncated());
        assert_eq!(diff.source_rows_read, 550);
        assert_eq!(diff.target_rows_read, 550);
    }
}
