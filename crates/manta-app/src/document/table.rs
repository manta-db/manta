//! Dynamic top-level document column flattening and staged document mutations.

use crate::i18n::tr;
use std::collections::{BTreeMap, BTreeSet, HashSet};

use manta_core::driver::{
    CellEdit, ColumnInfo, QueryResult, RowDelete, RowInsert, RowMutation, Value,
};
use serde_json::{Map, Value as JsonValue};

use crate::document::bson_view::{BsonDisplayKind, classify_extjson};

/// Cell state for a flattened document table cell.
#[derive(Debug, Clone, PartialEq)]
pub enum DocCellState {
    /// Field is absent from this document.
    Missing,
    /// Field is present in this document (including explicit JSON `null`).
    Value(JsonValue),
}

/// Flattened page of documents ready for Table, Tree, or JSON rendering.
#[derive(Debug, Clone, PartialEq)]
pub struct FlattenedDocumentPage {
    pub columns: Vec<ColumnInfo>,
    pub rows: Vec<Vec<DocCellState>>,
    pub raw_docs: Vec<JsonValue>,
    pub ids: Vec<Value>,
}

/// Flattens a `DataModel::Document` `QueryResult` into dynamic top-level columns with `_id`
/// pinned at index `0` and distinct `DocCellState::Missing` vs `DocCellState::Value(Null)` cells.
pub fn flatten_document_page(
    result: &QueryResult,
    default_col_cap: usize,
) -> FlattenedDocumentPage {
    let id_col_idx = result.columns.iter().position(|c| c.name == "_id");
    let doc_col_idx = result.columns.iter().position(|c| c.name == "document");

    let mut raw_docs = Vec::with_capacity(result.rows.len());
    let mut ids = Vec::with_capacity(result.rows.len());

    for row in &result.rows {
        let doc = extract_row_document(row, doc_col_idx, &result.columns);
        let id = if let Some(idx) = id_col_idx
            && let Some(val) = row.get(idx)
        {
            val.clone()
        } else if let Some(v) = doc.get("_id") {
            Value::Json(v.clone())
        } else {
            Value::Null
        };
        raw_docs.push(doc);
        ids.push(id);
    }

    let mut has_id = false;
    let mut seen = HashSet::new();
    let mut ordered_keys: Vec<String> = Vec::new();

    for doc in &raw_docs {
        if let Some(obj) = doc.as_object() {
            for k in obj.keys() {
                if k == "_id" {
                    has_id = true;
                } else if seen.insert(k.clone()) {
                    ordered_keys.push(k.clone());
                }
            }
        }
    }

    let mut col_names: Vec<String> = Vec::with_capacity(ordered_keys.len() + usize::from(has_id));
    if has_id {
        col_names.push("_id".into());
    }
    col_names.extend(ordered_keys);

    if default_col_cap > 0 && col_names.len() > default_col_cap {
        col_names.truncate(default_col_cap);
    }

    let columns: Vec<ColumnInfo> = col_names
        .iter()
        .map(|name| {
            let mut observed: Option<BsonDisplayKind> = None;
            let mut mixed = false;
            for doc in &raw_docs {
                if let Some(v) = doc.as_object().and_then(|m| m.get(name)) {
                    let k = classify_extjson(v);
                    match observed {
                        None => observed = Some(k),
                        Some(prev) if prev != k => {
                            mixed = true;
                            break;
                        }
                        _ => {}
                    }
                }
            }
            let data_type = if mixed {
                "Mixed".to_string()
            } else {
                observed
                    .map(|k| k.label().to_string())
                    .unwrap_or_else(|| "Unknown".to_string())
            };
            ColumnInfo {
                name: name.clone(),
                data_type,
                nullable: name != "_id",
                is_primary_key: name == "_id",
                ..Default::default()
            }
        })
        .collect();

    let rows: Vec<Vec<DocCellState>> = raw_docs
        .iter()
        .map(|doc| {
            let obj = doc.as_object();
            col_names
                .iter()
                .map(|name| match obj.and_then(|m| m.get(name)) {
                    Some(v) => DocCellState::Value(v.clone()),
                    None => DocCellState::Missing,
                })
                .collect()
        })
        .collect();

    FlattenedDocumentPage {
        columns,
        rows,
        raw_docs,
        ids,
    }
}

fn extract_row_document(
    row: &[Value],
    doc_col_idx: Option<usize>,
    columns: &[ColumnInfo],
) -> JsonValue {
    if let Some(idx) = doc_col_idx
        && let Some(val) = row.get(idx)
    {
        return match val {
            Value::Json(j) => j.clone(),
            Value::Text(s) => serde_json::from_str(s).unwrap_or_else(|_| JsonValue::String(s.clone())),
            other => value_to_json(other),
        };
    }

    let mut obj = Map::new();
    for (col, val) in columns.iter().zip(row.iter()) {
        obj.insert(col.name.clone(), value_to_json(val));
    }
    JsonValue::Object(obj)
}

fn value_to_json(val: &Value) -> JsonValue {
    match val {
        Value::Null => JsonValue::Null,
        Value::Bool(b) => JsonValue::Bool(*b),
        Value::Int(i) => JsonValue::from(*i),
        Value::Float(f) => JsonValue::from(*f),
        Value::Text(s) => JsonValue::String(s.clone()),
        Value::Bytes(b) => JsonValue::String(format!("<{} bytes>", b.len())),
        Value::Json(j) => j.clone(),
    }
}

/// Staged field-level `$set` / `$unset` patch for a single document row.
#[derive(Debug, Clone, PartialEq)]
pub struct RowFieldPatch {
    pub id: Value,
    pub sets: BTreeMap<String, JsonValue>,
    pub unsets: BTreeSet<String>,
}

impl RowFieldPatch {
    pub fn is_empty(&self) -> bool {
        self.sets.is_empty() && self.unsets.is_empty()
    }
}

/// Undo snapshot for a single staged operation.
#[derive(Debug, Clone)]
enum UndoEntry {
    RowPatch {
        row_idx: usize,
        prev: Option<RowFieldPatch>,
    },
    FullReplace {
        row_idx: usize,
        prev: Option<(Value, JsonValue)>,
    },
    Insert,
    Delete {
        row_idx: usize,
        prev: Option<Value>,
    },
}

/// Staged edits, replacements, inserts, and deletes for a `DocumentView` page.
#[derive(Debug, Clone, Default)]
pub struct StagedDocumentChanges {
    field_patches: BTreeMap<usize, RowFieldPatch>,
    full_replaces: BTreeMap<usize, (Value, JsonValue)>,
    inserts: Vec<JsonValue>,
    deletes: BTreeMap<usize, Value>,
    undo_stack: Vec<UndoEntry>,
}

impl StagedDocumentChanges {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_empty(&self) -> bool {
        self.field_patches.is_empty()
            && self.full_replaces.is_empty()
            && self.inserts.is_empty()
            && self.deletes.is_empty()
    }

    pub fn change_count(&self) -> usize {
        self.field_patches.len()
            + self.full_replaces.len()
            + self.inserts.len()
            + self.deletes.len()
    }

    pub fn clear(&mut self) {
        self.field_patches.clear();
        self.full_replaces.clear();
        self.inserts.clear();
        self.deletes.clear();
        self.undo_stack.clear();
    }

    pub fn is_deleted(&self, row_idx: usize) -> bool {
        self.deletes.contains_key(&row_idx)
    }

    pub fn delete_count(&self) -> usize {
        self.deletes.len()
    }

    pub fn deletes_is_empty(&self) -> bool {
        self.deletes.is_empty()
    }

    pub fn field_patch_for(&self, row_idx: usize) -> Option<&RowFieldPatch> {
        self.field_patches.get(&row_idx)
    }

    pub fn full_replace_for(&self, row_idx: usize) -> Option<&JsonValue> {
        self.full_replaces.get(&row_idx).map(|(_, doc)| doc)
    }

    pub fn inserts(&self) -> &[JsonValue] {
        &self.inserts
    }

    pub fn has_full_replace(&self) -> bool {
        self.full_replaces
            .keys()
            .any(|row_idx| !self.deletes.contains_key(row_idx))
    }

    /// Stages a field-level `$set` mutation on `row_idx`.
    pub fn stage_field_set(
        &mut self,
        row_idx: usize,
        id: Value,
        field_path: String,
        value: JsonValue,
    ) -> Result<(), String> {
        validate_patch_field_path(&field_path)?;
        let prev = self.field_patches.get(&row_idx).cloned();
        let entry = self
            .field_patches
            .entry(row_idx)
            .or_insert_with(|| RowFieldPatch {
                id,
                sets: BTreeMap::new(),
                unsets: BTreeSet::new(),
            });
        entry.unsets.remove(&field_path);
        entry.sets.insert(field_path, value);
        self.undo_stack.push(UndoEntry::RowPatch { row_idx, prev });
        Ok(())
    }

    /// Stages a field-level `$unset` mutation on `row_idx`.
    pub fn stage_field_unset(
        &mut self,
        row_idx: usize,
        id: Value,
        field_path: String,
    ) -> Result<(), String> {
        validate_patch_field_path(&field_path)?;
        let prev = self.field_patches.get(&row_idx).cloned();
        let entry = self
            .field_patches
            .entry(row_idx)
            .or_insert_with(|| RowFieldPatch {
                id,
                sets: BTreeMap::new(),
                unsets: BTreeSet::new(),
            });
        entry.sets.remove(&field_path);
        entry.unsets.insert(field_path);
        self.undo_stack.push(UndoEntry::RowPatch { row_idx, prev });
        Ok(())
    }

    /// Stages a whole-document replacement (`replace_one`) for JSON Mode.
    pub fn stage_full_replace(
        &mut self,
        row_idx: usize,
        id: Value,
        replacement: JsonValue,
    ) -> Result<(), String> {
        if !replacement.is_object() {
            return Err(tr("full-document replacement must be a JSON object").into());
        }
        let prev = self.full_replaces.insert(row_idx, (id, replacement));
        self.undo_stack
            .push(UndoEntry::FullReplace { row_idx, prev });
        Ok(())
    }

    /// Stages a new document to insert.
    pub fn stage_insert(&mut self, doc: JsonValue) -> Result<usize, String> {
        if !doc.is_object() {
            return Err(tr("inserted document must be a JSON object").into());
        }
        let idx = self.inserts.len();
        self.inserts.push(doc);
        self.undo_stack.push(UndoEntry::Insert);
        Ok(idx)
    }

    /// Toggles deletion of `row_idx`. Returns `true` if now marked for deletion.
    pub fn toggle_delete(&mut self, row_idx: usize, id: Value) -> bool {
        let prev = self.deletes.get(&row_idx).cloned();
        let now_deleted = if prev.is_some() {
            self.deletes.remove(&row_idx);
            false
        } else {
            self.deletes.insert(row_idx, id);
            true
        };
        self.undo_stack.push(UndoEntry::Delete { row_idx, prev });
        now_deleted
    }

    /// Reverts staged `$set` / `$unset` mutations for a single `field_path` on `row_idx`.
    /// Returns `true` if a staged entry existed and was reverted.
    pub fn revert_field(&mut self, row_idx: usize, field_path: &str) -> bool {
        let Some(existing) = self.field_patches.get(&row_idx) else {
            return false;
        };
        if !existing.sets.contains_key(field_path) && !existing.unsets.contains(field_path) {
            return false;
        }
        let prev = Some(existing.clone());
        let entry = self
            .field_patches
            .get_mut(&row_idx)
            .expect("checked exists");
        entry.sets.remove(field_path);
        entry.unsets.remove(field_path);
        if entry.is_empty() {
            self.field_patches.remove(&row_idx);
        }
        self.undo_stack.push(UndoEntry::RowPatch { row_idx, prev });
        true
    }

    /// Reverts the most recently staged action. Returns `true` if an action was undone.
    pub fn undo(&mut self) -> bool {
        let Some(entry) = self.undo_stack.pop() else {
            return false;
        };
        match entry {
            UndoEntry::RowPatch { row_idx, prev } => match prev {
                Some(p) => {
                    self.field_patches.insert(row_idx, p);
                }
                None => {
                    self.field_patches.remove(&row_idx);
                }
            },
            UndoEntry::FullReplace { row_idx, prev } => match prev {
                Some(p) => {
                    self.full_replaces.insert(row_idx, p);
                }
                None => {
                    self.full_replaces.remove(&row_idx);
                }
            },
            UndoEntry::Insert => {
                self.inserts.pop();
            }
            UndoEntry::Delete { row_idx, prev } => match prev {
                Some(id) => {
                    self.deletes.insert(row_idx, id);
                }
                None => {
                    self.deletes.remove(&row_idx);
                }
            },
        }
        true
    }

    /// Compiles all staged changes into driver [`RowMutation`]s.
    ///
    /// When `projection_active` is `true`, any non-deleted full-document replacement is rejected
    /// so projected fields can never overwrite omitted fields on the server.
    pub fn to_mutations(&self, projection_active: bool) -> Result<Vec<RowMutation>, String> {
        if projection_active && self.has_full_replace() {
            return Err(
                tr("Cannot perform full-document replacement while a Projection is active; clear the projection or edit individual fields instead.")
                    .into(),
            );
        }

        let mut out = Vec::new();

        for id in self.deletes.values() {
            out.push(RowMutation::Delete(RowDelete {
                primary_key: vec![("_id".into(), id.clone())],
                limit_one: false,
            }));
        }

        let mut edited_rows: BTreeSet<usize> = BTreeSet::new();
        edited_rows.extend(self.full_replaces.keys().copied());
        edited_rows.extend(self.field_patches.keys().copied());

        for row_idx in edited_rows {
            if self.deletes.contains_key(&row_idx) {
                continue;
            }
            if let Some((id, doc)) = self.full_replaces.get(&row_idx) {
                out.push(RowMutation::Update(CellEdit {
                    primary_key: vec![("_id".into(), id.clone())],
                    column: "document".into(),
                    new_value: Value::Json(doc.clone()),
                    extra_sets: Vec::new(),
                    limit_one: false,
                    unset_columns: Vec::new(),
                }));
            } else if let Some(patch) = self.field_patches.get(&row_idx) {
                if patch.is_empty() {
                    continue;
                }
                let mut sets_iter = patch.sets.iter();
                let (column, new_value, extra_sets) = match sets_iter.next() {
                    Some((first_col, first_val)) => (
                        first_col.clone(),
                        Value::Json(first_val.clone()),
                        sets_iter
                            .map(|(k, v)| (k.clone(), Value::Json(v.clone())))
                            .collect(),
                    ),
                    None => (String::new(), Value::Null, Vec::new()),
                };
                out.push(RowMutation::Update(CellEdit {
                    primary_key: vec![("_id".into(), patch.id.clone())],
                    column,
                    new_value,
                    extra_sets,
                    limit_one: false,
                    unset_columns: patch.unsets.iter().cloned().collect(),
                }));
            }
        }

        for doc in &self.inserts {
            out.push(RowMutation::Insert(RowInsert {
                values: vec![("document".into(), Value::Json(doc.clone()))],
            }));
        }

        Ok(out)
    }
}

fn validate_patch_field_path(field_path: &str) -> Result<(), String> {
    let trimmed = field_path.trim();
    if trimmed.is_empty() {
        return Err(tr("field path cannot be empty").into());
    }
    if trimmed == "_id" || trimmed.starts_with("_id.") {
        return Err(tr("cannot modify or unset immutable `_id` field").into());
    }
    if trimmed == "document" {
        return Err(tr("cannot patch reserved synthetic column name `document`").into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use manta_core::driver::{CellEdit, ColumnInfo, QueryResult, RowMutation, Value};
    use serde_json::json;

    fn doc_result(docs: Vec<(Value, serde_json::Value)>) -> QueryResult {
        QueryResult {
            columns: vec![
                ColumnInfo {
                    name: "_id".into(),
                    data_type: "ObjectId".into(),
                    nullable: false,
                    is_primary_key: true,
                    ..Default::default()
                },
                ColumnInfo {
                    name: "document".into(),
                    data_type: "Document".into(),
                    nullable: false,
                    ..Default::default()
                },
            ],
            rows: docs
                .into_iter()
                .map(|(id, doc)| vec![id, Value::Json(doc)])
                .collect(),
            ..Default::default()
        }
    }

    #[test]
    fn flatten_pins_id_and_distinguishes_missing_from_explicit_null() {
        let res = doc_result(vec![
            (
                Value::Json(json!("507f1f77bcf86cd799439011")),
                json!({
                    "name": "Alice",
                    "_id": "507f1f77bcf86cd799439011",
                    "nickname": null
                }),
            ),
            (
                Value::Json(json!({"$oid": "507f1f77bcf86cd799439012"})),
                json!({
                    "_id": {"$oid": "507f1f77bcf86cd799439012"},
                    "name": "Bob",
                    "age": {"$numberInt": "30"}
                }),
            ),
        ]);

        let page = flatten_document_page(&res, 24);
        assert_eq!(page.columns[0].name, "_id");
        assert!(page.columns[0].is_primary_key);

        let nick_idx = page
            .columns
            .iter()
            .position(|c| c.name == "nickname")
            .unwrap();
        let age_idx = page.columns.iter().position(|c| c.name == "age").unwrap();

        // Row 0 has explicit null for nickname, missing age
        assert_eq!(page.rows[0][nick_idx], DocCellState::Value(json!(null)));
        assert_eq!(page.rows[0][age_idx], DocCellState::Missing);

        // Row 1 has missing nickname, present Int32 age
        assert_eq!(page.rows[1][nick_idx], DocCellState::Missing);
        assert_eq!(
            page.rows[1][age_idx],
            DocCellState::Value(json!({"$numberInt": "30"}))
        );

        // Review Focus #1: exact _id Value preserved (24-hex string vs ObjectId)
        assert_eq!(page.ids[0], Value::Json(json!("507f1f77bcf86cd799439011")));
        assert_eq!(
            page.ids[1],
            Value::Json(json!({"$oid": "507f1f77bcf86cd799439012"}))
        );
    }

    #[test]
    fn flatten_respects_default_col_cap() {
        let mut obj = Map::new();
        obj.insert("_id".into(), json!("id1"));
        for i in 0..30 {
            obj.insert(format!("f{i:02}"), json!(i));
        }
        let res = doc_result(vec![(Value::Json(json!("id1")), JsonValue::Object(obj))]);
        let page = flatten_document_page(&res, 10);
        assert_eq!(page.columns.len(), 10);
        assert_eq!(page.columns[0].name, "_id");
    }

    #[test]
    fn projection_guard_allows_field_patch_and_blocks_full_replace() {
        let id = Value::Json(json!({"$oid": "507f1f77bcf86cd799439011"}));

        // Field $set + $unset under active projection succeeds and emits column != "document"
        let mut staged = StagedDocumentChanges::new();
        staged
            .stage_field_set(0, id.clone(), "profile.name".into(), json!("Alice"))
            .unwrap();
        staged
            .stage_field_unset(0, id.clone(), "legacy_flag".into())
            .unwrap();

        let muts = staged
            .to_mutations(true)
            .expect("field patch allowed under projection");
        assert_eq!(muts.len(), 1);
        match &muts[0] {
            RowMutation::Update(CellEdit {
                primary_key,
                column,
                new_value,
                unset_columns,
                ..
            }) => {
                assert_eq!(primary_key, &vec![("_id".into(), id.clone())]);
                assert_ne!(column, "document");
                assert_eq!(column, "profile.name");
                assert_eq!(new_value, &Value::Json(json!("Alice")));
                assert_eq!(unset_columns, &vec!["legacy_flag".to_string()]);
            }
            other => panic!("expected Update, got {other:?}"),
        }

        // Full-document replace under active projection is rejected
        let mut staged_replace = StagedDocumentChanges::new();
        staged_replace
            .stage_full_replace(
                0,
                id.clone(),
                json!({"_id": {"$oid": "507f1f77bcf86cd799439011"}, "name": "Alice"}),
            )
            .unwrap();
        assert!(
            staged_replace.to_mutations(true).is_err(),
            "full replace must be blocked when projection is active"
        );
        // Allowed when projection is NOT active
        let full_muts = staged_replace.to_mutations(false).unwrap();
        assert_eq!(full_muts.len(), 1);
        match &full_muts[0] {
            RowMutation::Update(edit) => assert_eq!(edit.column, "document"),
            other => panic!("expected Update, got {other:?}"),
        }
    }

    #[test]
    fn staged_changes_support_unset_only_insert_delete_and_undo() {
        let id = Value::Json(json!("24hex_string_id_00000001"));
        let mut staged = StagedDocumentChanges::new();
        assert!(
            staged
                .stage_field_set(0, id.clone(), "_id".into(), json!("x"))
                .is_err()
        );
        staged
            .stage_field_unset(0, id.clone(), "obsolete".into())
            .unwrap();
        let muts = staged.to_mutations(true).unwrap();
        assert_eq!(muts.len(), 1);
        match &muts[0] {
            RowMutation::Update(edit) => {
                assert_eq!(edit.column, "");
                assert_eq!(edit.unset_columns, vec!["obsolete".to_string()]);
            }
            other => panic!("expected Update, got {other:?}"),
        }

        assert!(staged.undo());
        assert!(staged.to_mutations(false).unwrap().is_empty());

        staged.stage_insert(json!({"name": "New"})).unwrap();
        assert!(staged.toggle_delete(1, id.clone()));
        assert_eq!(staged.to_mutations(false).unwrap().len(), 2);
        assert!(staged.undo());
        assert_eq!(staged.to_mutations(false).unwrap().len(), 1);
    }

    #[test]
    fn revert_field_reverts_only_target_field_and_supports_undo() {
        let id0 = Value::Json(json!("id0"));
        let id1 = Value::Json(json!("id1"));
        let mut staged = StagedDocumentChanges::new();
        staged
            .stage_field_set(0, id0.clone(), "name".into(), json!("Alice"))
            .unwrap();
        staged
            .stage_field_set(0, id0.clone(), "role".into(), json!("admin"))
            .unwrap();
        staged
            .stage_field_set(1, id1.clone(), "name".into(), json!("Bob"))
            .unwrap();

        // Reverting a non-existent field returns false and touches nothing
        assert!(!staged.revert_field(0, "nonexistent"));

        // Reverting `name` on row 0 keeps `role` on row 0 and `name` on row 1 intact
        assert!(staged.revert_field(0, "name"));
        let p0 = staged.field_patch_for(0).unwrap();
        assert!(!p0.sets.contains_key("name"));
        assert_eq!(p0.sets.get("role"), Some(&json!("admin")));
        assert_eq!(
            staged.field_patch_for(1).unwrap().sets.get("name"),
            Some(&json!("Bob"))
        );

        // Reverting the last remaining field on row 0 removes row 0's patch entry completely
        assert!(staged.revert_field(0, "role"));
        assert!(staged.field_patch_for(0).is_none());
        assert!(staged.field_patch_for(1).is_some());

        // Undo restores the reverted `role` patch
        assert!(staged.undo());
        assert_eq!(
            staged.field_patch_for(0).unwrap().sets.get("role"),
            Some(&json!("admin"))
        );
    }
}
