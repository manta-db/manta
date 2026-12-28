//! GPUI-free Data Rewind engine: pre-image snapshot capture, encrypted local 7-day storage,
//! live database drift verification, restore mutation planning, and SQL preview generation.

pub mod crypto;
pub mod store;

use crate::i18n::tr;
use crate::trf;
use std::collections::BTreeSet;

use chrono::{DateTime, Local, TimeZone};
use manta_core::connection::EngineKind;
use manta_core::driver::{
    CellEdit, ColumnInfo, ObjectSchema, PG_CTID_COL, QueryResult, RowInsert, RowMutation,
    SQLITE_ROWID_COL, Value,
};
use manta_drivers::sql_util::{
    build_edit_sql_in, build_insert_sql_in, edit_bind_values, quote_ident, quote_qualified,
};
use serde::{Deserialize, Serialize};

use crate::export::value_text::sql_literal;
use crate::grid::split_object_ref;
use crate::row_ops::StagedChanges;

/// Maximum serialized size of a single cell value captured into a rewind snapshot (1 MiB).
pub const MAX_VALUE_BYTES: usize = 1024 * 1024;
/// Maximum primary-key predicates per batched lookup `SELECT`.
pub const LOOKUP_BATCH_SIZE: usize = 100;

/// Metadata shown in the Data Rewind timeline list (unencrypted index columns).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RewindSnapshotMeta {
    pub id: i64,
    pub created_at_ms: u64,
    pub update_count: usize,
    pub delete_count: usize,
    pub insert_count: usize,
    pub skipped_oversized: usize,
    pub byte_len: usize,
}

impl RewindSnapshotMeta {
    /// Human summary for the timeline row, e.g. `"2 updates · 1 delete"`.
    pub fn summary(&self) -> String {
        let mut parts = Vec::new();
        if self.update_count > 0 {
            parts.push(match self.update_count {
                1 => tr("1 update").to_string(),
                count => trf!("{count} updates", count = count),
            });
        }
        if self.delete_count > 0 {
            parts.push(match self.delete_count {
                1 => tr("1 delete").to_string(),
                count => trf!("{count} deletes", count = count),
            });
        }
        if self.insert_count > 0 {
            parts.push(match self.insert_count {
                1 => format!("{}*", tr("1 insert")),
                count => format!("{}*", trf!("{count} inserts", count = count)),
            });
        }
        if parts.is_empty() {
            tr("No rewindable changes").into()
        } else {
            parts.join(" · ")
        }
    }
}

/// Encrypted payload stored for one committed Data Grid save.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RewindPayload {
    pub updates: Vec<RowUpdateDelta>,
    pub deletes: Vec<DeletedRowSnapshot>,
    #[serde(default)]
    pub inserted_count: usize,
    #[serde(default)]
    pub skipped_oversized: usize,
}

/// One updated row's primary key and changed cells (before & after the original commit).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RowUpdateDelta {
    pub primary_key: Vec<(String, Value)>,
    pub changes: Vec<CellDelta>,
}

/// One cell's value before and after the original commit.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CellDelta {
    pub column: String,
    pub before: Value,
    pub after: Value,
}

/// Full non-generated column snapshot of a deleted row so it can be re-inserted on rewind.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DeletedRowSnapshot {
    pub primary_key: Vec<(String, Value)>,
    pub values: Vec<(String, Value)>,
}

/// Result of comparing a snapshot row against the live database right before restoring.
#[derive(Debug, Clone, PartialEq)]
pub enum DriftState {
    /// Database still matches the post-commit state (or deleted PK is still absent).
    Clean,
    /// Database was modified externally since the save; carries current cell values by column.
    Drifted { current: Vec<(String, Value)> },
    /// Database already holds the pre-commit values (already reverted).
    AlreadyRestored,
    /// Target row no longer exists in the database (cannot UPDATE).
    RowMissing,
    /// A row with the deleted primary key already exists again (cannot re-INSERT).
    PkConflict,
}

impl DriftState {
    pub fn is_clean(&self) -> bool {
        matches!(self, Self::Clean)
    }

    /// True when the row can be included in a restore mutation (Clean or user-opted Drifted).
    pub fn can_select(&self) -> bool {
        matches!(self, Self::Clean | Self::Drifted { .. })
    }

    pub fn badge(&self) -> &'static str {
        match self {
            Self::Clean => tr("Clean"),
            Self::Drifted { .. } => tr("Drifted"),
            Self::AlreadyRestored => tr("Restored"),
            Self::RowMissing => tr("Missing"),
            Self::PkConflict => tr("PK exists"),
        }
    }
}

/// One reviewable entry in the Data Rewind diff table.
#[derive(Debug, Clone, PartialEq)]
pub enum ReviewKind {
    Update(RowUpdateDelta),
    Delete(DeletedRowSnapshot),
}

/// Row shown in the Data Rewind review modal, combining snapshot delta, drift check, and
/// selection state.
#[derive(Debug, Clone, PartialEq)]
pub struct RowReview {
    pub primary_key: Vec<(String, Value)>,
    pub kind: ReviewKind,
    pub drift: DriftState,
    pub selected: bool,
}

impl RowReview {
    /// Compact primary-key label, e.g. `"id=1041"` or `"org=3, id=7"`.
    pub fn pk_label(&self) -> String {
        self.primary_key
            .iter()
            .map(|(k, v)| format!("{k}={}", format_value_short(v, 24)))
            .collect::<Vec<_>>()
            .join(", ")
    }
}

// ---------------------------------------------------------------- capture

/// Approximate byte size of a `Value` for enforcing [`MAX_VALUE_BYTES`].
pub fn value_byte_len(v: &Value) -> usize {
    match v {
        Value::Null | Value::Bool(_) => 1,
        Value::Int(_) | Value::Float(_) => 8,
        Value::Text(s) => s.len(),
        Value::Bytes(b) => b.len(),
        Value::Json(j) => serde_json::to_vec(j).map(|b| b.len()).unwrap_or(0),
    }
}

/// Returns true when `pk` refers to real primary-key columns (not synthetic `_rowid_` / `ctid`).
fn is_real_pk(pk: &[(String, Value)]) -> bool {
    !pk.is_empty()
        && pk
            .iter()
            .all(|(col, _)| col != SQLITE_ROWID_COL && col != PG_CTID_COL)
}

/// Returns true when `schema` has at least one real primary key column.
pub fn schema_supports_rewind(schema: &ObjectSchema) -> bool {
    !schema.kind.to_ascii_lowercase().contains("view")
        && schema.columns.iter().any(|c| c.is_primary_key)
}

fn col_matches(engine: EngineKind, a: &str, b: &str) -> bool {
    a == b
        || (engine
            .spec()
            .sql
            .is_none_or(|s| s.case_insensitive_unquoted_idents)
            && a.eq_ignore_ascii_case(b))
}

fn find_col_index(engine: EngineKind, cols: &[ColumnInfo], name: &str) -> Option<usize> {
    cols.iter().position(|c| col_matches(engine, &c.name, name))
}

fn find_page_row<'a>(
    engine: EngineKind,
    page: &'a QueryResult,
    pk: &[(String, Value)],
) -> Option<&'a [Value]> {
    let pk_indices: Vec<(usize, &Value)> = pk
        .iter()
        .map(|(col, val)| Some((find_col_index(engine, &page.columns, col)?, val)))
        .collect::<Option<Vec<_>>>()?;
    page.rows.iter().find_map(|row| {
        let matched = pk_indices
            .iter()
            .all(|(idx, val)| row.get(*idx).is_some_and(|cell| values_equivalent(cell, val)));
        matched.then_some(row.as_slice())
    })
}

/// Builds a [`RewindPayload`] from the pre-commit `page` and `staged` changes right before
/// `driver.apply_mutations` runs. Returns `None` for views, keyless tables, or commits with
/// no rewindable updates/deletes.
pub fn capture_commit_snapshot(
    engine: EngineKind,
    schema: &ObjectSchema,
    page: &QueryResult,
    staged: &StagedChanges,
) -> Option<RewindPayload> {
    if !schema_supports_rewind(schema) {
        return None;
    }

    let mut payload = RewindPayload {
        updates: Vec::new(),
        deletes: Vec::new(),
        inserted_count: staged.inserts.len(),
        skipped_oversized: 0,
    };

    // Group non-deleted edits by primary key, preserving staged order.
    let mut grouped: Vec<RowUpdateDelta> = Vec::new();
    for edit in staged.edits.as_slice() {
        if staged.is_deleted(&edit.primary_key) || !is_real_pk(&edit.primary_key) {
            continue;
        }
        let Some(orig_row) = find_page_row(engine, page, &edit.primary_key) else {
            continue;
        };
        let Some(col_idx) = find_col_index(engine, &page.columns, &edit.column) else {
            continue;
        };
        let before = orig_row.get(col_idx).cloned().unwrap_or(Value::Null);
        let after = edit.new_value.clone();
        if values_equivalent(&before, &after) {
            continue;
        }
        if value_byte_len(&before) > MAX_VALUE_BYTES || value_byte_len(&after) > MAX_VALUE_BYTES {
            payload.skipped_oversized += 1;
            continue;
        }
        let delta = CellDelta {
            column: edit.column.clone(),
            before,
            after,
        };
        if let Some(row_delta) = grouped
            .iter_mut()
            .find(|r| r.primary_key.as_slice() == edit.primary_key.as_slice())
        {
            if let Some(existing) = row_delta
                .changes
                .iter_mut()
                .find(|d| d.column == delta.column)
            {
                existing.after = delta.after;
            } else {
                row_delta.changes.push(delta);
            }
        } else {
            grouped.push(RowUpdateDelta {
                primary_key: edit.primary_key.clone(),
                changes: vec![delta],
            });
        }
    }
    payload.updates = grouped
        .into_iter()
        .filter(|r| !r.changes.is_empty())
        .collect();

    // Capture full non-generated column snapshots for deleted rows.
    for del_pk in &staged.deletes {
        if !is_real_pk(del_pk) {
            continue;
        }
        let Some(orig_row) = find_page_row(engine, page, del_pk) else {
            continue;
        };
        let mut values = Vec::new();
        let mut oversized = false;
        for (col, val) in page.columns.iter().zip(orig_row.iter()) {
            let is_gen = schema
                .columns
                .iter()
                .find(|sc| col_matches(engine, &sc.name, &col.name))
                .is_some_and(|sc| sc.is_generated);
            if is_gen {
                continue;
            }
            if value_byte_len(val) > MAX_VALUE_BYTES {
                oversized = true;
                break;
            }
            values.push((col.name.clone(), val.clone()));
        }
        if oversized {
            payload.skipped_oversized += 1;
        } else if !values.is_empty() {
            payload.deletes.push(DeletedRowSnapshot {
                primary_key: del_pk.clone(),
                values,
            });
        }
    }

    if payload.updates.is_empty() && payload.deletes.is_empty() {
        None
    } else {
        Some(payload)
    }
}

// ---------------------------------------------------------------- drift lookup & evaluation

/// Builds batched read-only `SELECT` statements fetching the current DB values for all rows
/// referenced in `payload`.
pub fn build_lookup_queries(
    engine: EngineKind,
    object: &str,
    payload: &RewindPayload,
) -> Vec<String> {
    let mut select_cols: Vec<String> = Vec::new();
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let mut push_col = |name: &str| {
        let key = if engine
            .spec()
            .sql
            .is_none_or(|s| s.case_insensitive_unquoted_idents)
        {
            name.to_ascii_lowercase()
        } else {
            name.to_string()
        };
        if seen.insert(key) {
            select_cols.push(name.to_string());
        }
    };

    let mut pks: Vec<&[(String, Value)]> = Vec::new();
    for u in &payload.updates {
        pks.push(&u.primary_key);
        for (k, _) in &u.primary_key {
            push_col(k);
        }
        for c in &u.changes {
            push_col(&c.column);
        }
    }
    for d in &payload.deletes {
        pks.push(&d.primary_key);
        for (k, _) in &d.primary_key {
            push_col(k);
        }
    }
    if pks.is_empty() || select_cols.is_empty() {
        return Vec::new();
    }

    let (schema, name) = split_object_ref(engine, object);
    let table_sql = quote_qualified(engine, schema, name);
    let cols_sql = select_cols
        .iter()
        .map(|c| quote_ident(engine, c))
        .collect::<Vec<_>>()
        .join(", ");

    pks.chunks(LOOKUP_BATCH_SIZE)
        .map(|chunk| {
            let where_sql = chunk
                .iter()
                .map(|pk| {
                    let clauses = pk
                        .iter()
                        .map(|(col, val)| match val {
                            Value::Null => format!("{} IS NULL", quote_ident(engine, col)),
                            other => format!(
                                "{} = {}",
                                quote_ident(engine, col),
                                sql_literal(engine, other, false)
                            ),
                        })
                        .collect::<Vec<_>>()
                        .join(" AND ");
                    format!("({clauses})")
                })
                .collect::<Vec<_>>()
                .join(" OR ");
            format!("SELECT {cols_sql} FROM {table_sql} WHERE {where_sql}")
        })
        .collect()
}

/// Evaluates `payload` against the live rows returned by [`build_lookup_queries`], flagging
/// externally modified rows as [`DriftState::Drifted`] and pre-selecting only [`DriftState::Clean`].
pub fn evaluate_drift(
    engine: EngineKind,
    payload: &RewindPayload,
    current_batches: &[QueryResult],
) -> Vec<RowReview> {
    let find_current = |pk: &[(String, Value)]| -> Option<(&[ColumnInfo], &[Value])> {
        for batch in current_batches {
            if let Some(row) = find_page_row(engine, batch, pk) {
                return Some((batch.columns.as_slice(), row));
            }
        }
        None
    };

    let mut reviews = Vec::with_capacity(payload.updates.len() + payload.deletes.len());

    for u in &payload.updates {
        let drift = match find_current(&u.primary_key) {
            None => DriftState::RowMissing,
            Some((cols, row)) => {
                let mut current_vals = Vec::with_capacity(u.changes.len());
                let mut all_match_after = true;
                let mut all_match_before = true;
                for c in &u.changes {
                    let cur = find_col_index(engine, cols, &c.column)
                        .and_then(|i| row.get(i))
                        .cloned()
                        .unwrap_or(Value::Null);
                    if !values_equivalent(&cur, &c.after) {
                        all_match_after = false;
                    }
                    if !values_equivalent(&cur, &c.before) {
                        all_match_before = false;
                    }
                    current_vals.push((c.column.clone(), cur));
                }
                if all_match_after {
                    DriftState::Clean
                } else if all_match_before {
                    DriftState::AlreadyRestored
                } else {
                    DriftState::Drifted {
                        current: current_vals,
                    }
                }
            }
        };
        let selected = drift.is_clean();
        reviews.push(RowReview {
            primary_key: u.primary_key.clone(),
            kind: ReviewKind::Update(u.clone()),
            drift,
            selected,
        });
    }

    for d in &payload.deletes {
        let drift = if find_current(&d.primary_key).is_some() {
            DriftState::PkConflict
        } else {
            DriftState::Clean
        };
        let selected = drift.is_clean();
        reviews.push(RowReview {
            primary_key: d.primary_key.clone(),
            kind: ReviewKind::Delete(d.clone()),
            drift,
            selected,
        });
    }

    reviews
}

/// Converts selected review rows into atomic [`RowMutation`] operations for `driver.apply_mutations`.
pub fn build_restore_mutations(reviews: &[RowReview]) -> Vec<RowMutation> {
    let mut out = Vec::new();
    for r in reviews {
        if !r.selected || !r.drift.can_select() {
            continue;
        }
        match &r.kind {
            ReviewKind::Update(u) => {
                let Some((first, rest)) = u.changes.split_first() else {
                    continue;
                };
                out.push(RowMutation::Update(CellEdit {
                    primary_key: u.primary_key.clone(),
                    column: first.column.clone(),
                    new_value: first.before.clone(),
                    extra_sets: rest
                        .iter()
                        .map(|c| (c.column.clone(), c.before.clone()))
                        .collect(),
                    limit_one: false,
                    unset_columns: Vec::new(),
                }));
            }
            ReviewKind::Delete(d) => {
                out.push(RowMutation::Insert(RowInsert {
                    values: d.values.clone(),
                }));
            }
        }
    }
    out
}

/// Builds a reverse [`RewindPayload`] representing the restore itself, so a restore can be
/// rewound if needed.
pub fn build_reverse_payload(reviews: &[RowReview]) -> Option<RewindPayload> {
    let mut updates = Vec::new();
    let mut inserted_count = 0usize;
    for r in reviews {
        if !r.selected || !r.drift.can_select() {
            continue;
        }
        match &r.kind {
            ReviewKind::Update(u) => {
                let current_map: Option<&[(String, Value)]> = match &r.drift {
                    DriftState::Drifted { current } => Some(current.as_slice()),
                    _ => None,
                };
                let changes: Vec<CellDelta> = u
                    .changes
                    .iter()
                    .map(|c| {
                        let pre_restore = current_map
                            .and_then(|m| m.iter().find(|(col, _)| col == &c.column))
                            .map(|(_, v)| v.clone())
                            .unwrap_or_else(|| c.after.clone());
                        CellDelta {
                            column: c.column.clone(),
                            before: pre_restore,
                            after: c.before.clone(),
                        }
                    })
                    .collect();
                if !changes.is_empty() {
                    updates.push(RowUpdateDelta {
                        primary_key: u.primary_key.clone(),
                        changes,
                    });
                }
            }
            ReviewKind::Delete(_) => {
                inserted_count += 1;
            }
        }
    }
    if updates.is_empty() {
        None
    } else {
        Some(RewindPayload {
            updates,
            deletes: Vec::new(),
            inserted_count,
            skipped_oversized: 0,
        })
    }
}

/// Renders human-readable SQL preview statements for `mutations` on `object`.
pub fn build_restore_preview_sql(
    engine: EngineKind,
    object: &str,
    mutations: &[RowMutation],
) -> String {
    let (schema, name) = split_object_ref(engine, object);
    let mut lines = Vec::with_capacity(mutations.len());
    for m in mutations {
        match m {
            RowMutation::Update(edit) => {
                if let Ok(template) = build_edit_sql_in(engine, schema, name, edit) {
                    let binds = edit_bind_values(edit);
                    lines.push(format!(
                        "{};",
                        inline_preview_params(engine, &template, &binds)
                    ));
                }
            }
            RowMutation::Insert(ins) => {
                let template = build_insert_sql_in(engine, schema, name, ins);
                let binds: Vec<&Value> = ins.values.iter().map(|(_, v)| v).collect();
                lines.push(format!(
                    "{};",
                    inline_preview_params(engine, &template, &binds)
                ));
            }
            RowMutation::Delete(_) => {}
        }
    }
    lines.join("\n")
}

fn inline_preview_params(engine: EngineKind, sql: &str, values: &[&Value]) -> String {
    if engine == EngineKind::Postgres {
        let mut out = sql.to_string();
        // Replace highest placeholder index first so `$1` never matches `$10`.
        for (idx, val) in values.iter().enumerate().rev() {
            let ph = format!("${}", idx + 1);
            out = out.replace(&ph, &sql_literal(engine, val, false));
        }
        out
    } else {
        let mut out = String::with_capacity(sql.len() + 32);
        let mut iter = values.iter();
        for ch in sql.chars() {
            if ch == '?'
                && let Some(v) = iter.next()
            {
                out.push_str(&sql_literal(engine, v, false));
            } else {
                out.push(ch);
            }
        }
        out
    }
}

/// Structural value comparison tolerant of cross-driver numeric/JSON representation differences.
pub fn values_equivalent(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Null, Value::Null) => true,
        (Value::Bool(x), Value::Bool(y)) => x == y,
        (Value::Bool(x), Value::Int(y)) | (Value::Int(y), Value::Bool(x)) => {
            (*x && *y == 1) || (!*x && *y == 0)
        }
        (Value::Int(x), Value::Int(y)) => x == y,
        (Value::Float(x), Value::Float(y)) => (x - y).abs() <= f64::EPSILON || (x.is_nan() && y.is_nan()),
        (Value::Int(x), Value::Float(y)) | (Value::Float(y), Value::Int(x)) => (*x as f64) == *y,
        (Value::Text(x), Value::Text(y)) => x == y,
        (Value::Bytes(x), Value::Bytes(y)) => x == y,
        (Value::Json(x), Value::Json(y)) => x == y,
        (Value::Json(j), Value::Text(s)) | (Value::Text(s), Value::Json(j)) => {
            serde_json::from_str::<serde_json::Value>(s).is_ok_and(|parsed| &parsed == j)
        }
        _ => false,
    }
}

/// Compact human-readable preview of a cell value capped at `max_chars`.
pub fn format_value_short(v: &Value, max_chars: usize) -> String {
    let raw = match v {
        Value::Null => return "NULL".into(),
        Value::Bool(b) => return b.to_string(),
        Value::Int(i) => return i.to_string(),
        Value::Float(f) => return f.to_string(),
        Value::Bytes(b) => return format!("<{}>", trf!("{count} bytes", count = b.len())),
        Value::Text(s) => s.replace('\n', " "),
        Value::Json(j) => j.to_string(),
    };
    if raw.chars().count() <= max_chars {
        raw
    } else {
        format!("{}…", raw.chars().take(max_chars).collect::<String>())
    }
}

/// Formats a snapshot timestamp (`created_at_ms`) relative to `now_ms`.
pub fn format_snapshot_time(created_at_ms: u64, now_ms: u64) -> String {
    let Some(dt) = Local.timestamp_millis_opt(created_at_ms as i64).single() else {
        return tr("Unknown time").into();
    };
    let Some(now_dt): Option<DateTime<Local>> = Local.timestamp_millis_opt(now_ms as i64).single()
    else {
        return dt.format("%Y-%m-%d %H:%M").to_string();
    };
    let today = now_dt.date_naive();
    let d = dt.date_naive();
    if d == today {
        trf!("Today, {time}", time = dt.format("%H:%M:%S"))
    } else if today.signed_duration_since(d).num_days() == 1 {
        trf!("Yesterday, {time}", time = dt.format("%H:%M"))
    } else {
        dt.format("%b %d, %H:%M").to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_schema() -> ObjectSchema {
        ObjectSchema {
            name: "orders".into(),
            schema: Some("public".into()),
            kind: "table".into(),
            columns: vec![
                ColumnInfo {
                    name: "id".into(),
                    data_type: "bigint".into(),
                    is_primary_key: true,
                    ..Default::default()
                },
                ColumnInfo {
                    name: "status".into(),
                    data_type: "text".into(),
                    ..Default::default()
                },
                ColumnInfo {
                    name: "total".into(),
                    data_type: "integer".into(),
                    ..Default::default()
                },
                ColumnInfo {
                    name: "computed".into(),
                    data_type: "text".into(),
                    is_generated: true,
                    ..Default::default()
                },
            ],
            indexes: Vec::new(),
            foreign_keys: Vec::new(),
        }
    }

    fn sample_page() -> QueryResult {
        QueryResult {
            columns: sample_schema().columns,
            rows: vec![
                vec![
                    Value::Int(1041),
                    Value::Text("paid".into()),
                    Value::Int(450),
                    Value::Text("gen1".into()),
                ],
                vec![
                    Value::Int(1042),
                    Value::Text("paid".into()),
                    Value::Int(1200),
                    Value::Text("gen2".into()),
                ],
                vec![
                    Value::Int(1043),
                    Value::Text("pending".into()),
                    Value::Int(890),
                    Value::Text("gen3".into()),
                ],
            ],
            ..Default::default()
        }
    }

    #[test]
    fn captures_updates_deletes_skips_generated_and_oversized() {
        let schema = sample_schema();
        let page = sample_page();
        let mut staged = StagedChanges::default();
        staged.edits.stage(
            vec![("id".into(), Value::Int(1041))],
            "status",
            Value::Text("cancelled".into()),
        );
        staged.edits.stage(
            vec![("id".into(), Value::Int(1042))],
            "status",
            Value::Text("x".repeat(MAX_VALUE_BYTES + 1)),
        );
        staged.mark_deleted(vec![("id".into(), Value::Int(1043))]);
        staged.add_empty_draft();

        let payload =
            capture_commit_snapshot(EngineKind::Postgres, &schema, &page, &staged).unwrap();
        assert_eq!(payload.updates.len(), 1);
        assert_eq!(payload.updates[0].changes[0].before, Value::Text("paid".into()));
        assert_eq!(payload.updates[0].changes[0].after, Value::Text("cancelled".into()));
        assert_eq!(payload.deletes.len(), 1);
        // Generated column `computed` is excluded from re-insert snapshot.
        assert_eq!(payload.deletes[0].values.len(), 3);
        assert_eq!(payload.inserted_count, 1);
        assert_eq!(payload.skipped_oversized, 1);
    }

    #[test]
    fn drift_detection_and_restore_sql_generation() {
        let payload = RewindPayload {
            updates: vec![
                RowUpdateDelta {
                    primary_key: vec![("id".into(), Value::Int(1041))],
                    changes: vec![CellDelta {
                        column: "status".into(),
                        before: Value::Text("paid".into()),
                        after: Value::Text("cancelled".into()),
                    }],
                },
                RowUpdateDelta {
                    primary_key: vec![("id".into(), Value::Int(1042))],
                    changes: vec![CellDelta {
                        column: "status".into(),
                        before: Value::Text("paid".into()),
                        after: Value::Text("pending".into()),
                    }],
                },
            ],
            deletes: vec![DeletedRowSnapshot {
                primary_key: vec![("id".into(), Value::Int(1043))],
                values: vec![
                    ("id".into(), Value::Int(1043)),
                    ("status".into(), Value::Text("pending".into())),
                ],
            }],
            inserted_count: 0,
            skipped_oversized: 0,
        };

        let queries = build_lookup_queries(EngineKind::Postgres, "public.orders", &payload);
        assert_eq!(queries.len(), 1);
        assert!(queries[0].contains(r#"FROM "public"."orders""#));

        // 1041 matches post-commit ("cancelled" -> Clean), 1042 changed externally to "refunded" (Drifted),
        // 1043 is absent (Clean re-insert).
        let current = QueryResult {
            columns: vec![
                ColumnInfo {
                    name: "id".into(),
                    ..Default::default()
                },
                ColumnInfo {
                    name: "status".into(),
                    ..Default::default()
                },
            ],
            rows: vec![
                vec![Value::Int(1041), Value::Text("cancelled".into())],
                vec![Value::Int(1042), Value::Text("refunded".into())],
            ],
            ..Default::default()
        };

        let reviews = evaluate_drift(EngineKind::Postgres, &payload, &[current]);
        assert_eq!(reviews.len(), 3);
        assert!(reviews[0].drift.is_clean() && reviews[0].selected);
        assert!(matches!(reviews[1].drift, DriftState::Drifted { .. }) && !reviews[1].selected);
        assert!(reviews[2].drift.is_clean() && reviews[2].selected);

        let mutations = build_restore_mutations(&reviews);
        assert_eq!(mutations.len(), 2);
        let sql = build_restore_preview_sql(EngineKind::Postgres, "public.orders", &mutations);
        assert!(sql.contains(r#"UPDATE "public"."orders" SET "status" = 'paid' WHERE "id" = 1041;"#), "{sql}");
        assert!(sql.contains(r#"INSERT INTO "public"."orders" ("id", "status") VALUES (1043, 'pending');"#), "{sql}");
    }
}
