//! GUI-free staged row operations (inserts, deletes, cell edits), rectangular cell-range
//! selection, duplicate-row PK stripping, draft cell parsing and SQL preview.

use crate::i18n::tr;
use crate::trf;
use manta_core::connection::EngineKind;
use manta_core::driver::{
    CellEdit, ColumnInfo, ObjectSchema, RowDelete, RowInsert, RowMutation, Value,
};
use manta_drivers::sql_util::{
    build_delete_sql_in, build_edit_sql_in, build_insert_sql_in, delete_bind_values,
    edit_bind_values,
};

use crate::export::value_text::sql_literal;
use crate::grid::{DUPLICATE_ORDINAL_COL, split_object_ref};
use crate::state::StagedEdits;

/// Type alias for staged per-cell edits used by grid helpers.
pub use crate::state::StagedEdits as CellEdits;

/// One newly staged row not yet persisted in the database.
#[derive(Debug, Clone, PartialEq)]
pub struct DraftRow {
    pub id: u64,
    /// Only explicitly set columns; absent columns stay DEFAULT.
    pub values: Vec<(String, Value)>,
}

/// Unified staged mutations for one Table tab.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct StagedChanges {
    pub edits: StagedEdits,
    pub inserts: Vec<DraftRow>,
    pub deletes: Vec<Vec<(String, Value)>>,
    next_draft_id: u64,
}

/// `pk` minus the grid-only [`DUPLICATE_ORDINAL_COL`] marker: the row predicate sent to SQL.
fn without_duplicate_ordinal(pk: &[(String, Value)]) -> Vec<(String, Value)> {
    pk.iter()
        .filter(|(col, _)| col != DUPLICATE_ORDINAL_COL)
        .cloned()
        .collect()
}

impl StagedChanges {
    /// Adds an empty draft row (all columns unset / `DEFAULT`) and returns its id.
    pub fn add_empty_draft(&mut self) -> u64 {
        self.next_draft_id += 1;
        let id = self.next_draft_id;
        self.inserts.push(DraftRow {
            id,
            values: Vec::new(),
        });
        id
    }

    /// Adds a draft row copying `shown_row`, omitting auto-generated primary-key columns
    /// (PK columns marked `is_auto_generated`, PK columns with a `default_value`, or a
    /// single-column SQLite `INTEGER PRIMARY KEY`).
    pub fn add_duplicate_draft(
        &mut self,
        engine: EngineKind,
        schema: &ObjectSchema,
        columns: &[ColumnInfo],
        shown_row: &[Value],
    ) -> u64 {
        let pk_count = schema.columns.iter().filter(|c| c.is_primary_key).count();
        let mut values = Vec::new();
        for (col, val) in columns.iter().zip(shown_row.iter()) {
            let schema_col = schema.columns.iter().find(|c| {
                c.name == col.name
                    || (engine
                        .spec()
                        .sql
                        .is_none_or(|s| s.case_insensitive_unquoted_idents)
                        && c.name.eq_ignore_ascii_case(&col.name))
            });
            let is_auto_pk = schema_col.is_some_and(|sc| {
                sc.is_primary_key
                    && (sc.is_auto_generated
                        || sc.default_value.is_some()
                        || (engine == EngineKind::Sqlite
                            && pk_count == 1
                            && sc.data_type.eq_ignore_ascii_case("integer")))
            });
            if !is_auto_pk {
                values.push((col.name.clone(), val.clone()));
            }
        }
        self.next_draft_id += 1;
        let id = self.next_draft_id;
        self.inserts.push(DraftRow { id, values });
        id
    }

    /// Sets or replaces `column`'s value on draft `draft_id`.
    pub fn set_draft_value(&mut self, draft_id: u64, column: String, value: Value) {
        let Some(draft) = self.inserts.iter_mut().find(|d| d.id == draft_id) else {
            return;
        };
        if let Some((_, existing)) = draft.values.iter_mut().find(|(c, _)| *c == column) {
            *existing = value;
        } else {
            draft.values.push((column, value));
        }
    }

    /// Removes `column` from draft `draft_id` so it falls back to `DEFAULT`.
    pub fn clear_draft_value(&mut self, draft_id: u64, column: &str) {
        if let Some(draft) = self.inserts.iter_mut().find(|d| d.id == draft_id) {
            draft.values.retain(|(c, _)| c != column);
        }
    }

    /// Drops draft `draft_id`.
    pub fn remove_draft(&mut self, draft_id: u64) {
        self.inserts.retain(|d| d.id != draft_id);
    }

    pub fn draft(&self, draft_id: u64) -> Option<&DraftRow> {
        self.inserts.iter().find(|d| d.id == draft_id)
    }

    pub fn draft_value(&self, draft_id: u64, column: &str) -> Option<&Value> {
        self.draft(draft_id)?
            .values
            .iter()
            .find(|(c, _)| c == column)
            .map(|(_, v)| v)
    }

    /// Marks the row with `pk` for deletion (idempotent).
    pub fn mark_deleted(&mut self, pk: Vec<(String, Value)>) {
        if !self.is_deleted(&pk) {
            self.deletes.push(pk);
        }
    }

    /// Unmarks the row with `pk` so it will not be deleted.
    pub fn unmark_deleted(&mut self, pk: &[(String, Value)]) {
        self.deletes.retain(|d| d.as_slice() != pk);
    }

    pub fn is_deleted(&self, pk: &[(String, Value)]) -> bool {
        self.deletes.iter().any(|d| d.as_slice() == pk)
    }

    fn active_edit_count(&self) -> usize {
        self.edits
            .as_slice()
            .iter()
            .filter(|e| !self.is_deleted(&e.primary_key))
            .count()
    }

    /// Total pending actions (deletes + non-deleted cell edits + inserts).
    pub fn len(&self) -> usize {
        self.deletes.len() + self.active_edit_count() + self.inserts.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn delete_count(&self) -> usize {
        self.deletes.len()
    }

    /// Human summary for the bottom staged-changes bar, e.g.
    /// `"1 staged edit"` or `"2 edits · 1 insert · 1 delete"`.
    pub fn summary_label(&self) -> String {
        let edits = self.active_edit_count();
        let inserts = self.inserts.len();
        let deletes = self.deletes.len();
        let non_zero = usize::from(edits > 0) + usize::from(inserts > 0) + usize::from(deletes > 0);
        if non_zero == 0 {
            return String::new();
        }
        if non_zero == 1 {
            if edits > 0 {
                return if edits == 1 {
                    tr("1 staged edit").to_string()
                } else {
                    trf!("{n} staged edits", n = edits)
                };
            }
            if inserts > 0 {
                return if inserts == 1 {
                    tr("1 staged insert").to_string()
                } else {
                    trf!("{n} staged inserts", n = inserts)
                };
            }
            return if deletes == 1 {
                tr("1 staged delete").to_string()
            } else {
                trf!("{n} staged deletes", n = deletes)
            };
        }
        let mut parts = Vec::with_capacity(non_zero);
        if edits > 0 {
            parts.push(if edits == 1 {
                tr("1 edit").to_string()
            } else {
                trf!("{n} edits", n = edits)
            });
        }
        if inserts > 0 {
            parts.push(if inserts == 1 {
                tr("1 insert").to_string()
            } else {
                trf!("{n} inserts", n = inserts)
            });
        }
        if deletes > 0 {
            parts.push(if deletes == 1 {
                tr("1 delete").to_string()
            } else {
                trf!("{n} deletes", n = deletes)
            });
        }
        parts.join(" · ")
    }

    /// Ordered `Delete`s → coalesced `Update`s (excluding deleted keys) → `Insert`s.
    pub fn mutations(&self) -> Vec<RowMutation> {
        self.mutations_with_limit(false)
    }

    /// Like [`Self::mutations`], coalescing multiple staged cell edits targeting the same
    /// row into a single multi-column `UPDATE` and tagging `UPDATE`/`DELETE` with
    /// `limit_one` when matching all columns on MySQL/MariaDB.
    pub fn mutations_with_limit(&self, limit_one: bool) -> Vec<RowMutation> {
        let mut out = Vec::with_capacity(self.len());
        for pk in &self.deletes {
            out.push(RowMutation::Delete(RowDelete {
                primary_key: without_duplicate_ordinal(pk),
                limit_one,
            }));
        }
        let mut coalesced: Vec<CellEdit> = Vec::new();
        for edit in self.edits.as_slice() {
            if self.is_deleted(&edit.primary_key) {
                continue;
            }
            if let Some(existing) = coalesced
                .iter_mut()
                .find(|c| c.primary_key == edit.primary_key)
            {
                existing
                    .extra_sets
                    .push((edit.column.clone(), edit.new_value.clone()));
            } else {
                let mut cloned = edit.clone();
                cloned.limit_one = limit_one;
                coalesced.push(cloned);
            }
        }
        for mut edit in coalesced {
            edit.primary_key = without_duplicate_ordinal(&edit.primary_key);
            out.push(RowMutation::Update(edit));
        }
        for draft in &self.inserts {
            out.push(RowMutation::Insert(RowInsert {
                values: draft.values.clone(),
            }));
        }
        out
    }

    /// Parameterised SQL preview lines matching [`Self::mutations`] order. Display only.
    pub fn preview_sql(&self, engine: EngineKind, table: &str) -> Vec<String> {
        self.preview_sql_with_limit(engine, table, false)
    }

    /// Like [`Self::preview_sql`], forwarding `limit_one` to [`Self::mutations_with_limit`].
    pub fn preview_sql_with_limit(
        &self,
        engine: EngineKind,
        table: &str,
        limit_one: bool,
    ) -> Vec<String> {
        let (schema, name) = split_object_ref(engine, table);
        self.mutations_with_limit(limit_one)
            .into_iter()
            .map(|mutation| match mutation {
                RowMutation::Delete(delete) => {
                    let params: Vec<String> = delete_bind_values(&delete)
                        .into_iter()
                        .map(|v| preview_param(engine, v))
                        .collect();
                    match build_delete_sql_in(engine, schema, name, &delete) {
                        Ok(sql) if params.is_empty() => format!("{sql};").replace('\n', "\\n"),
                        Ok(sql) => format!("{sql}; -- {}", params.join(", ")).replace('\n', "\\n"),
                        Err(err) => format!("-- {err}"),
                    }
                }
                RowMutation::Update(edit) => {
                    let params: Vec<String> = edit_bind_values(&edit)
                        .into_iter()
                        .map(|v| preview_param(engine, v))
                        .collect();
                    match build_edit_sql_in(engine, schema, name, &edit) {
                        Ok(sql) => format!("{sql}; -- {}", params.join(", ")).replace('\n', "\\n"),
                        Err(err) => format!("-- {err}"),
                    }
                }
                RowMutation::Insert(insert) => {
                    let sql = build_insert_sql_in(engine, schema, name, &insert);
                    if insert.values.is_empty() {
                        format!("{sql};")
                    } else {
                        let params: Vec<String> = insert
                            .values
                            .iter()
                            .map(|(_, v)| preview_param(engine, v))
                            .collect();
                        format!("{sql}; -- {}", params.join(", ")).replace('\n', "\\n")
                    }
                }
            })
            .collect()
    }

    /// Clears all staged updates, draft inserts and deletes.
    pub fn discard(&mut self) {
        self.edits.discard();
        self.inserts.clear();
        self.deletes.clear();
    }

    /// Extracts all staged changes for an atomic commit while keeping `next_draft_id` monotonic.
    pub fn take_snapshot(&mut self) -> StagedChanges {
        StagedChanges {
            edits: std::mem::take(&mut self.edits),
            inserts: std::mem::take(&mut self.inserts),
            deletes: std::mem::take(&mut self.deletes),
            next_draft_id: self.next_draft_id,
        }
    }

    /// Restores a previously taken snapshot (e.g. when a commit fails and rolls back).
    pub fn restore(&mut self, prev: StagedChanges) {
        self.edits = prev.edits;
        self.inserts = prev.inserts;
        self.deletes = prev.deletes;
        self.next_draft_id = self.next_draft_id.max(prev.next_draft_id);
    }
}

fn preview_param(engine: EngineKind, v: &Value) -> String {
    match v {
        Value::Bytes(b) => format!("<{} bytes>", b.len()),
        other => sql_literal(engine, other, false),
    }
}

/// Rectangular cell selection over loaded page rows (0-based): an anchor and a focus corner.
/// With `whole_rows` the range spans every visible column (gutter selection).
#[derive(Debug, Clone, Default)]
pub struct GridSelection {
    anchor: Option<(usize, usize)>,
    focus: Option<(usize, usize)>,
    whole_rows: bool,
}

impl GridSelection {
    pub fn select_cell(&mut self, row: usize, col: usize) {
        self.anchor = Some((row, col));
        self.focus = Some((row, col));
        self.whole_rows = false;
    }

    /// Keeps the anchor (or sets it) and moves the focus; `whole_rows` is unchanged.
    pub fn extend_to(&mut self, row: usize, col: usize) {
        if self.anchor.is_none() {
            self.anchor = Some((row, col));
        }
        self.focus = Some((row, col));
    }

    /// Gutter click: one whole row, `col` stays the focus column.
    pub fn select_rows(&mut self, row: usize, col: usize) {
        self.select_cell(row, col);
        self.whole_rows = true;
    }

    pub fn select_all(&mut self, row_count: usize, focus_col: usize) {
        if row_count == 0 {
            return;
        }
        self.anchor = Some((0, focus_col));
        self.focus = Some((row_count - 1, focus_col));
        self.whole_rows = true;
    }

    pub fn clear(&mut self) {
        *self = Self::default();
    }

    pub fn is_empty(&self) -> bool {
        self.anchor.is_none() || self.focus.is_none()
    }

    pub fn is_whole_rows(&self) -> bool {
        !self.is_empty() && self.whole_rows
    }

    pub fn is_single_cell(&self) -> bool {
        !self.is_empty() && self.anchor == self.focus && !self.whole_rows
    }

    pub fn anchor(&self) -> Option<(usize, usize)> {
        self.anchor
    }

    pub fn focus(&self) -> Option<(usize, usize)> {
        self.focus
    }

    fn row_bounds(&self) -> Option<(usize, usize)> {
        let (a, f) = (self.anchor?, self.focus?);
        Some((a.0.min(f.0), a.0.max(f.0)))
    }

    /// Selected 0-based row indices in ascending order.
    pub fn rows(&self) -> Vec<usize> {
        match self.row_bounds() {
            Some((lo, hi)) => (lo..=hi).collect(),
            None => Vec::new(),
        }
    }

    pub fn len(&self) -> usize {
        self.row_bounds().map_or(0, |(lo, hi)| hi - lo + 1)
    }

    pub fn contains(&self, row: usize) -> bool {
        self.row_bounds()
            .is_some_and(|(lo, hi)| (lo..=hi).contains(&row))
    }

    /// Data column indices covered by the range, in display order. A hidden end falls back
    /// to the other end; both hidden yields nothing.
    pub fn columns(&self, visible_order: &[usize]) -> Vec<usize> {
        let (Some(a), Some(f)) = (self.anchor, self.focus) else {
            return Vec::new();
        };
        if self.whole_rows {
            return visible_order.to_vec();
        }
        let pos = |c: usize| visible_order.iter().position(|&v| v == c);
        let (pa, pf) = match (pos(a.1), pos(f.1)) {
            (Some(x), Some(y)) => (x, y),
            (Some(x), None) | (None, Some(x)) => (x, x),
            (None, None) => return Vec::new(),
        };
        visible_order[pa.min(pf)..=pa.max(pf)].to_vec()
    }

    pub fn contains_cell(&self, row: usize, col: usize, visible_order: &[usize]) -> bool {
        self.contains(row) && self.columns(visible_order).contains(&col)
    }
}

/// Parses typed text for a new draft cell using the schema column's `data_type`.
pub fn parse_new_cell_input(data_type: &str, text: &str) -> Result<Value, String> {
    let base = data_type
        .split('(')
        .next()
        .unwrap_or(data_type)
        .trim()
        .to_ascii_lowercase();
    let base = base.strip_suffix(" unsigned").unwrap_or(&base).trim();
    match base {
        "int" | "int2" | "int4" | "int8" | "integer" | "smallint" | "bigint" | "tinyint"
        | "mediumint" | "serial" | "bigserial" | "smallserial" | "oid" => text
            .trim()
            .parse::<i64>()
            .map(Value::Int)
            .map_err(|_| trf!("“{text}” is not an integer", text = text)),
        "real" | "float" | "float4" | "float8" | "double" | "double precision" => text
            .trim()
            .parse::<f64>()
            .map(Value::Float)
            .map_err(|_| trf!("“{text}” is not a number", text = text)),
        "bool" | "boolean" => match text.trim().to_ascii_lowercase().as_str() {
            "true" | "t" | "1" | "yes" => Ok(Value::Bool(true)),
            "false" | "f" | "0" | "no" => Ok(Value::Bool(false)),
            _ => Err(trf!("“{text}” is not true or false", text = text)),
        },
        "json" | "jsonb" => serde_json::from_str(text)
            .map(Value::Json)
            .map_err(|e| trf!("invalid JSON: {err}", err = e)),
        "bytea" | "blob" | "binary" | "varbinary" | "tinyblob" | "mediumblob" | "longblob" => {
            Err(tr("binary values cannot be edited as text").into())
        }
        _ => Ok(Value::Text(text.to_string())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::grid::insert_block_reason;
    use manta_core::connection::AccessMode;
    use manta_core::driver::CellEdit;

    fn col(name: &str, data_type: &str, pk: bool, default: Option<&str>) -> ColumnInfo {
        ColumnInfo {
            name: name.into(),
            data_type: data_type.into(),
            nullable: !pk,
            is_primary_key: pk,
            default_value: default.map(String::from),
            is_auto_generated: false,
            origin: None,
            is_generated: false,
            on_update_expr: None,
            enum_values: Vec::new(),
        }
    }

    fn schema(kind: &str, columns: Vec<ColumnInfo>) -> ObjectSchema {
        ObjectSchema {
            name: "items".into(),
            schema: Some("public".into()),
            kind: kind.into(),
            columns,
            indexes: vec![],
            foreign_keys: vec![],
        }
    }

    #[test]
    fn insert_block_reason_allows_table_without_pk_but_blocks_view_and_read_only() {
        let no_pk = schema("table", vec![col("note", "text", false, None)]);
        assert_eq!(insert_block_reason(&no_pk, AccessMode::AutoApprove), None);
        assert_eq!(
            insert_block_reason(&no_pk, AccessMode::ApprovalRequired),
            None
        );
        assert!(insert_block_reason(&no_pk, AccessMode::ReadOnly).is_some());

        let view = schema("view", vec![col("id", "int", true, None)]);
        assert!(insert_block_reason(&view, AccessMode::AutoApprove).is_some());

        let mview = schema("materialized view", vec![col("id", "int", true, None)]);
        assert!(insert_block_reason(&mview, AccessMode::AutoApprove).is_some());
    }

    #[test]
    fn draft_row_set_clear_and_remove() {
        let mut s = StagedChanges::default();
        let d1 = s.add_empty_draft();
        let d2 = s.add_empty_draft();
        assert_ne!(d1, d2);
        assert_eq!(s.inserts.len(), 2);
        assert_eq!(s.draft_value(d1, "name"), None);

        s.set_draft_value(d1, "name".into(), Value::Text("Ada".into()));
        assert_eq!(s.draft_value(d1, "name"), Some(&Value::Text("Ada".into())));

        // Updating same column replaces in place.
        s.set_draft_value(d1, "name".into(), Value::Text("Grace".into()));
        assert_eq!(s.draft(d1).unwrap().values.len(), 1);
        assert_eq!(
            s.draft_value(d1, "name"),
            Some(&Value::Text("Grace".into()))
        );

        // Clearing returns column to DEFAULT.
        s.clear_draft_value(d1, "name");
        assert_eq!(s.draft_value(d1, "name"), None);
        assert!(s.draft(d1).unwrap().values.is_empty());

        s.remove_draft(d1);
        assert!(s.draft(d1).is_none());
        assert_eq!(s.inserts.len(), 1);
        assert_eq!(s.inserts[0].id, d2);
    }

    #[test]
    fn duplicate_row_strips_auto_pk_only() {
        // PostgreSQL serial / identity PK (has default_value) is omitted.
        let pg_cols = vec![
            col(
                "id",
                "integer",
                true,
                Some("nextval('items_id_seq'::regclass)"),
            ),
            col("name", "text", false, None),
        ];
        let pg_schema = schema("table", pg_cols.clone());
        let mut s = StagedChanges::default();
        let d_pg = s.add_duplicate_draft(
            EngineKind::Postgres,
            &pg_schema,
            &pg_cols,
            &[Value::Int(42), Value::Text("Widget".into())],
        );
        assert_eq!(
            s.draft(d_pg).unwrap().values,
            vec![("name".into(), Value::Text("Widget".into()))]
        );

        // SQLite INTEGER PRIMARY KEY (even without default_value) is auto rowid -> omitted.
        let sq_cols = vec![
            col("id", "INTEGER", true, None),
            col("name", "TEXT", false, None),
        ];
        let sq_schema = schema("table", sq_cols.clone());
        let d_sq = s.add_duplicate_draft(
            EngineKind::Sqlite,
            &sq_schema,
            &sq_cols,
            &[Value::Int(7), Value::Text("Bolt".into())],
        );
        assert_eq!(
            s.draft(d_sq).unwrap().values,
            vec![("name".into(), Value::Text("Bolt".into()))]
        );

        // Manual non-default TEXT PRIMARY KEY is kept so user can edit it.
        let man_cols = vec![
            col("code", "TEXT", true, None),
            col("name", "TEXT", false, None),
        ];
        let man_schema = schema("table", man_cols.clone());
        let d_man = s.add_duplicate_draft(
            EngineKind::Sqlite,
            &man_schema,
            &man_cols,
            &[Value::Text("VN".into()), Value::Text("Vietnam".into())],
        );
        assert_eq!(
            s.draft(d_man).unwrap().values,
            vec![
                ("code".into(), Value::Text("VN".into())),
                ("name".into(), Value::Text("Vietnam".into())),
            ]
        );

        // MySQL AUTO_INCREMENT PK (no default_value, is_auto_generated = true) is omitted.
        let my_cols = vec![
            ColumnInfo {
                is_auto_generated: true,
                ..col("id", "int", true, None)
            },
            col("name", "varchar(64)", false, None),
        ];
        let my_schema = schema("table", my_cols.clone());
        let d_my = s.add_duplicate_draft(
            EngineKind::MySql,
            &my_schema,
            &my_cols,
            &[Value::Int(10), Value::Text("Gizmo".into())],
        );
        assert_eq!(
            s.draft(d_my).unwrap().values,
            vec![("name".into(), Value::Text("Gizmo".into()))]
        );

        // PostgreSQL GENERATED AS IDENTITY PK (no default_value, is_auto_generated = true) is omitted.
        let pg_id_cols = vec![
            ColumnInfo {
                is_auto_generated: true,
                ..col("id", "bigint", true, None)
            },
            col("name", "text", false, None),
        ];
        let pg_id_schema = schema("table", pg_id_cols.clone());
        let d_pg_id = s.add_duplicate_draft(
            EngineKind::Postgres,
            &pg_id_schema,
            &pg_id_cols,
            &[Value::Int(99), Value::Text("Ident".into())],
        );
        assert_eq!(
            s.draft(d_pg_id).unwrap().values,
            vec![("name".into(), Value::Text("Ident".into()))]
        );

        // SQLite composite INTEGER PK is NOT auto-generated -> both PK columns kept.
        let comp_cols = vec![
            col("a", "INTEGER", true, None),
            col("b", "INTEGER", true, None),
            col("note", "TEXT", false, None),
        ];
        let comp_schema = schema("table", comp_cols.clone());
        let d_comp = s.add_duplicate_draft(
            EngineKind::Sqlite,
            &comp_schema,
            &comp_cols,
            &[Value::Int(1), Value::Int(2), Value::Text("pair".into())],
        );
        assert_eq!(
            s.draft(d_comp).unwrap().values,
            vec![
                ("a".into(), Value::Int(1)),
                ("b".into(), Value::Int(2)),
                ("note".into(), Value::Text("pair".into())),
            ]
        );
    }

    #[test]
    fn delete_suppresses_cell_edits_for_same_row() {
        let pk1 = vec![("id".into(), Value::Int(1))];
        let pk2 = vec![("id".into(), Value::Int(2))];
        let mut s = StagedChanges::default();
        s.edits
            .stage(pk1.clone(), "name", Value::Text("Edited".into()));
        assert_eq!(s.len(), 1);

        s.mark_deleted(pk1.clone());
        assert!(s.is_deleted(&pk1));
        assert!(!s.is_deleted(&pk2));
        // Duplicate mark_deleted is idempotent.
        s.mark_deleted(pk1.clone());
        assert_eq!(s.delete_count(), 1);
        assert_eq!(s.len(), 1);
        assert_eq!(
            s.mutations(),
            vec![RowMutation::Delete(RowDelete {
                primary_key: pk1.clone(),
                limit_one: false,
            })]
        );

        // Restoring row makes the staged edit visible again.
        s.unmark_deleted(&pk1);
        assert!(!s.is_deleted(&pk1));
        assert_eq!(s.len(), 1);
        assert_eq!(
            s.mutations(),
            vec![RowMutation::Update(CellEdit {
                primary_key: pk1,
                column: "name".into(),
                new_value: Value::Text("Edited".into()),
                extra_sets: vec![],
                limit_one: false,
                unset_columns: Vec::new(),
            })]
        );
    }

    #[test]
    fn mutations_and_preview_order_is_deletes_updates_inserts() {
        let mut s = StagedChanges::default();
        let d = s.add_empty_draft();
        s.set_draft_value(d, "name".into(), Value::Text("New".into()));
        s.edits.stage(
            vec![("id".into(), Value::Int(1))],
            "name",
            Value::Text("Upd".into()),
        );
        s.mark_deleted(vec![("id".into(), Value::Int(2))]);

        assert_eq!(s.len(), 3);
        assert_eq!(s.summary_label(), "1 edit · 1 insert · 1 delete");
        assert_eq!(
            s.mutations(),
            vec![
                RowMutation::Delete(RowDelete {
                    primary_key: vec![("id".into(), Value::Int(2))],
                    limit_one: false,
                }),
                RowMutation::Update(CellEdit {
                    primary_key: vec![("id".into(), Value::Int(1))],
                    column: "name".into(),
                    new_value: Value::Text("Upd".into()),
                    extra_sets: vec![],
                    limit_one: false,
                    unset_columns: Vec::new(),
                }),
                RowMutation::Insert(RowInsert {
                    values: vec![("name".into(), Value::Text("New".into()))],
                }),
            ]
        );

        let sql = s.preview_sql(EngineKind::Postgres, "public.items");
        assert_eq!(sql.len(), 3);
        assert!(
            sql[0].starts_with("DELETE FROM \"public\".\"items\""),
            "{}",
            sql[0]
        );
        assert!(
            sql[1].starts_with("UPDATE \"public\".\"items\""),
            "{}",
            sql[1]
        );
        assert!(
            sql[2].starts_with("INSERT INTO \"public\".\"items\""),
            "{}",
            sql[2]
        );
    }

    #[test]
    fn commit_snapshot_and_restore_preserves_everything() {
        let mut s = StagedChanges::default();
        let d = s.add_empty_draft();
        s.set_draft_value(d, "name".into(), Value::Text("New".into()));
        s.edits.stage(
            vec![("id".into(), Value::Int(1))],
            "name",
            Value::Text("Upd".into()),
        );
        s.mark_deleted(vec![("id".into(), Value::Int(2))]);

        let snap = s.take_snapshot();
        assert!(s.is_empty());
        assert_eq!(snap.len(), 3);

        s.restore(snap);
        assert_eq!(s.len(), 3);
        assert_eq!(s.draft_value(d, "name"), Some(&Value::Text("New".into())));
        assert!(s.is_deleted(&[("id".into(), Value::Int(2))]));
        // Next draft ID stays monotonic after restore.
        let d2 = s.add_empty_draft();
        assert!(d2 > d);
    }

    #[test]
    fn parse_new_cell_input_handles_int_float_bool_json_text() {
        assert_eq!(parse_new_cell_input("integer", " 42 "), Ok(Value::Int(42)));
        assert_eq!(parse_new_cell_input("BIGINT", "-7"), Ok(Value::Int(-7)));
        assert!(parse_new_cell_input("int4", "abc").is_err());

        assert_eq!(
            parse_new_cell_input("double precision", "3.5"),
            Ok(Value::Float(3.5))
        );
        assert!(parse_new_cell_input("float8", "nope").is_err());

        assert_eq!(
            parse_new_cell_input("boolean", "true"),
            Ok(Value::Bool(true))
        );
        assert_eq!(parse_new_cell_input("bool", "0"), Ok(Value::Bool(false)));
        assert!(parse_new_cell_input("bool", "maybe").is_err());

        assert_eq!(
            parse_new_cell_input("jsonb", r#"{"a":1}"#),
            Ok(Value::Json(serde_json::json!({"a": 1})))
        );
        assert!(parse_new_cell_input("json", "{bad").is_err());

        // Decimal/numeric stay exact text; plain text keeps exact whitespace & empty string.
        assert_eq!(
            parse_new_cell_input("numeric(10,2)", "12.30"),
            Ok(Value::Text("12.30".into()))
        );
        assert_eq!(
            parse_new_cell_input("text", ""),
            Ok(Value::Text(String::new()))
        );
        assert_eq!(
            parse_new_cell_input("varchar(50)", "hello"),
            Ok(Value::Text("hello".into()))
        );
    }

    #[test]
    fn extend_to_makes_rectangle() {
        let mut s = GridSelection::default();
        s.select_cell(1, 2);
        s.extend_to(3, 0);
        assert_eq!(s.rows(), vec![1, 2, 3]);
        assert_eq!(s.columns(&[0, 1, 2, 3]), vec![0, 1, 2]);
        assert!(!s.is_whole_rows());
        assert_eq!(s.anchor(), Some((1, 2)));
        assert_eq!(s.focus(), Some((3, 0)));
    }

    #[test]
    fn columns_follow_display_order() {
        let mut s = GridSelection::default();
        s.select_cell(0, 3);
        s.extend_to(0, 1);
        // display order 3, 0, 1, 2 -> between positions of 3 (0) and 1 (2)
        assert_eq!(s.columns(&[3, 0, 1, 2]), vec![3, 0, 1]);
    }

    #[test]
    fn columns_with_hidden_anchor_col() {
        let mut s = GridSelection::default();
        s.select_cell(0, 1);
        s.extend_to(0, 3);
        // col 1 hidden: range resolves to the visible end(s) only, never col 1
        let cols = s.columns(&[0, 2, 3]);
        assert_eq!(cols, vec![3]);
    }

    #[test]
    fn whole_rows_cover_every_visible_column() {
        let mut s = GridSelection::default();
        s.select_rows(2, 0);
        s.extend_to(4, 0);
        assert!(s.is_whole_rows());
        assert_eq!(s.rows(), vec![2, 3, 4]);
        assert_eq!(s.columns(&[2, 0, 1]), vec![2, 0, 1]);
    }

    #[test]
    fn select_all_and_single_cell() {
        let mut s = GridSelection::default();
        s.select_all(5, 1);
        assert_eq!(s.rows(), vec![0, 1, 2, 3, 4]);
        assert!(s.is_whole_rows());
        s.select_cell(2, 2);
        assert!(s.is_single_cell());
        assert_eq!(s.len(), 1);
        let mut e = GridSelection::default();
        e.select_all(0, 0);
        assert!(e.is_empty());
    }

    #[test]
    fn contains_cell_respects_range_and_display_order() {
        let mut s = GridSelection::default();
        s.select_cell(1, 3);
        s.extend_to(2, 1);
        let order = [3, 0, 1, 2];
        assert!(s.contains_cell(1, 3, &order));
        assert!(s.contains_cell(2, 0, &order));
        assert!(s.contains_cell(1, 1, &order));
        assert!(!s.contains_cell(1, 2, &order)); // outside columns
        assert!(!s.contains_cell(0, 3, &order)); // outside rows
        assert!(!s.contains_cell(3, 3, &order));
        let mut one_row = GridSelection::default();
        one_row.select_cell(0, 0);
        one_row.extend_to(0, 2);
        assert!(!one_row.is_single_cell());
        assert!(one_row.contains_cell(0, 1, &[0, 1, 2]));
    }

    #[test]
    fn delete_targets_only_whole_rows() {
        let mut s = GridSelection::default();
        s.select_cell(0, 0);
        s.extend_to(3, 0);
        assert!(!s.is_whole_rows()); // Delete paths gate on this
    }

    #[test]
    fn mutations_coalesce_same_row_edits_and_render_keyless_preview() {
        use manta_core::driver::PG_CTID_COL;

        let mut pg = StagedChanges::default();
        let ctid = vec![(PG_CTID_COL.into(), Value::Text("(0,1)".into()))];
        pg.edits
            .stage(ctid.clone(), "title", Value::Text("New".into()));
        pg.edits.stage(ctid.clone(), "body", Value::Null);
        let muts = pg.mutations_with_limit(false);
        assert_eq!(muts.len(), 1);
        assert_eq!(
            muts[0],
            RowMutation::Update(CellEdit {
                primary_key: ctid,
                column: "title".into(),
                new_value: Value::Text("New".into()),
                extra_sets: vec![("body".into(), Value::Null)],
                limit_one: false,
                unset_columns: Vec::new(),
            })
        );
        let pg_sql = pg.preview_sql_with_limit(EngineKind::Postgres, "public.notes", false);
        assert_eq!(
            pg_sql,
            vec![
                r#"UPDATE "public"."notes" SET "title" = $1, "body" = $2 WHERE ctid = $3::tid; -- 'New', NULL, '(0,1)'"#
            ]
        );

        let mut my = StagedChanges::default();
        let all_cols = vec![
            ("title".into(), Value::Text("Old".into())),
            ("body".into(), Value::Null),
        ];
        my.edits
            .stage(all_cols.clone(), "title", Value::Text("Updated".into()));
        my.edits
            .stage(all_cols, "body", Value::Text("Filled".into()));
        let my_sql = my.preview_sql_with_limit(EngineKind::MySql, "notes", true);
        assert_eq!(
            my_sql,
            vec![
                "UPDATE `notes` SET `title` = ?, `body` = ? WHERE `title` = ? AND `body` IS NULL LIMIT 1; -- 'Updated', 'Filled', 'Old'"
            ]
        );
    }

    #[test]
    fn duplicate_rows_stage_separately_and_their_ordinal_never_reaches_sql() {
        let base = vec![
            ("kind".to_string(), Value::Text("dup".into())),
            ("payload".to_string(), Value::Text("same".into())),
        ];
        let mut second = base.clone();
        second.push((DUPLICATE_ORDINAL_COL.to_string(), Value::Int(1)));

        let mut staged = StagedChanges::default();
        staged.edits.stage(base.clone(), "payload", Value::Text("a".into()));
        assert_eq!(staged.edits.get(&second, "payload"), None);
        staged.edits.stage(second.clone(), "payload", Value::Text("b".into()));
        staged.deletes.push(second);

        let muts = staged.mutations_with_limit(true);
        assert_eq!(muts.len(), 2);
        for m in &muts {
            let key = match m {
                RowMutation::Update(u) => &u.primary_key,
                RowMutation::Delete(d) => &d.primary_key,
                RowMutation::Insert(_) => unreachable!(),
            };
            assert_eq!(key, &base);
        }
    }
}
