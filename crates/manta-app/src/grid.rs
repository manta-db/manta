//! GPUI-free logic behind the data grid and schema inspector: object references, the WHERE-bar
//! policy check, paging, sorting, cell parsing and the reconstructed DDL.

use std::ops::Range;

use manta_core::connection::{AccessMode, EngineKind};
use manta_core::driver::{ColumnInfo, ObjectSchema, SortDirection, SortSpec, Value};
use manta_core::policy::{ExecutionIntent, check_execution};
use manta_drivers::sql_util::{quote_ident, quote_qualified};

/// Rows fetched per page.
pub const PAGE_SIZE: usize = 500;

/// Longest cell text rendered in the grid, in characters.
const PREVIEW_CHARS: usize = 200;

/// How drivers address an object: `schema.name` on PostgreSQL, where a database holds
/// several schemas; the bare name elsewhere (the database is the schema).
pub fn object_ref(engine: EngineKind, schema: Option<&str>, name: &str) -> String {
    match (engine, schema) {
        (EngineKind::Postgres, Some(schema)) => format!("{schema}.{name}"),
        _ => name.to_string(),
    }
}

/// Splits an [`object_ref`] back into its schema and name.
pub fn split_object_ref(engine: EngineKind, object: &str) -> (Option<&str>, &str) {
    match (engine, object.split_once('.')) {
        (EngineKind::Postgres, Some((schema, name))) => (Some(schema), name),
        _ => (None, object),
    }
}

/// Validates the WHERE-bar text as `SELECT * FROM <object> WHERE <filter>` with the shared
/// execution policy (read intent, so `; DELETE …` and session switches are rejected).
/// Returns the trimmed filter, `None` for an empty bar, or the rejection to show.
pub fn check_filter(
    engine: EngineKind,
    access: AccessMode,
    object: &str,
    filter: &str,
) -> Result<Option<String>, String> {
    let filter = filter.trim();
    if filter.is_empty() {
        return Ok(None);
    }
    let (schema, name) = split_object_ref(engine, object);
    let qualified = quote_qualified(engine, schema, name);
    check_execution(
        engine,
        access,
        ExecutionIntent::Read,
        &format!("SELECT * FROM {qualified} WHERE {filter}"),
    )
    .map(|_| Some(filter.to_string()))
    .map_err(|e| e.to_string())
}

/// Sort after a click on `column`'s header: ascending, then descending, then unsorted.
pub fn next_sort(current: Option<&SortSpec>, column: &str) -> Option<SortSpec> {
    let direction = match current {
        Some(s) if s.column == column => match s.direction {
            SortDirection::Asc => SortDirection::Desc,
            SortDirection::Desc => return None,
        },
        _ => SortDirection::Asc,
    };
    Some(SortSpec {
        column: column.to_string(),
        direction,
    })
}

/// `rows X–Y of N` for a page of `shown` rows starting at `offset`.
pub fn page_label(offset: u64, shown: usize, total: Option<u64>) -> String {
    if shown == 0 {
        return "0 rows".into();
    }
    let range = format!(
        "rows {}–{}",
        thousands(offset + 1),
        thousands(offset + shown as u64)
    );
    match total {
        Some(n) => format!("{range} of {}", thousands(n)),
        None => range,
    }
}

/// Whether a page after this one exists. Without a total, a full page suggests more rows.
pub fn has_next_page(offset: u64, shown: usize, total: Option<u64>) -> bool {
    match total {
        Some(n) => offset + (shown as u64) < n,
        None => shown >= PAGE_SIZE,
    }
}

fn thousands(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// Why the object's cells cannot be edited, or `None` when they can.
pub fn edit_block_reason(object: &ObjectSchema, access: AccessMode) -> Option<&'static str> {
    if object.kind.contains("view") {
        Some("Views are read-only")
    } else if !object.columns.iter().any(|c| c.is_primary_key) {
        Some("Editing needs a primary key")
    } else if access == AccessMode::ReadOnly {
        Some("The connection is read-only")
    } else {
        None
    }
}

/// Why new rows cannot be inserted into the object, or `None` when they can.
/// Unlike inline cell edits and deletes, inserting a row does not require a primary key.
pub fn insert_block_reason(object: &ObjectSchema, access: AccessMode) -> Option<&'static str> {
    if object.kind.contains("view") {
        Some("Views are read-only")
    } else if access == AccessMode::ReadOnly {
        Some("The connection is read-only")
    } else {
        None
    }
}

/// Whether cells of `column` may be edited inline. Primary-key columns never are: every
/// staged edit is addressed by the row's original key, so re-keying a row would make the
/// row's other edits match nothing.
pub fn column_editable(schema_columns: &[ColumnInfo], column: &str) -> bool {
    schema_columns
        .iter()
        .any(|c| c.name == column && !c.is_primary_key)
}

/// Non-blocking warning after a commit that updated fewer rows than edits were applied
/// (the row was deleted or re-keyed meanwhile; MySQL also does not count no-op updates).
pub fn unmatched_edits_warning(updated: u64, edits: usize) -> Option<String> {
    let edits = edits as u64;
    (updated < edits).then(|| {
        format!(
            "{} of {edits} edits matched no row — the row may have changed",
            edits - updated
        )
    })
}

/// The row's primary key as `(column, value)` pairs, using the schema's key columns located
/// in the page's columns. `None` when a key column is missing from the page.
pub fn row_pk(
    schema_columns: &[ColumnInfo],
    page_columns: &[ColumnInfo],
    row: &[Value],
) -> Option<Vec<(String, Value)>> {
    schema_columns
        .iter()
        .filter(|c| c.is_primary_key)
        .map(|key| {
            let ix = page_columns.iter().position(|c| c.name == key.name)?;
            Some((key.name.clone(), row.get(ix)?.clone()))
        })
        .collect()
}

/// Parses edited text back into the original cell's variant. Text (and cells that were
/// NULL, whose type is unknown) is kept as typed; the database converts it.
pub fn parse_cell_input(original: &Value, text: &str) -> Result<Value, String> {
    match original {
        Value::Int(_) => text
            .trim()
            .parse()
            .map(Value::Int)
            .map_err(|_| format!("“{text}” is not an integer")),
        Value::Float(_) => text
            .trim()
            .parse()
            .map(Value::Float)
            .map_err(|_| format!("“{text}” is not a number")),
        Value::Bool(_) => match text.trim().to_ascii_lowercase().as_str() {
            "true" | "t" | "1" | "yes" => Ok(Value::Bool(true)),
            "false" | "f" | "0" | "no" => Ok(Value::Bool(false)),
            _ => Err(format!("“{text}” is not true or false")),
        },
        Value::Json(_) => serde_json::from_str(text)
            .map(Value::Json)
            .map_err(|e| format!("invalid JSON: {e}")),
        Value::Bytes(_) => Err("binary values cannot be edited as text".into()),
        Value::Null | Value::Text(_) => Ok(Value::Text(text.to_string())),
    }
}

/// Initial text of the cell editor: empty for NULL.
pub fn edit_text(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

/// Single-line, length-capped text shown in a grid cell.
pub fn cell_preview(value: &Value) -> String {
    let text = value.to_string();
    let mut out: String = text
        .chars()
        .take(PREVIEW_CHARS)
        .map(|c| if c == '\n' { '↵' } else { c })
        .collect();
    if text.chars().nth(PREVIEW_CHARS).is_some() {
        out.push('…');
    }
    out
}

/// Grid metrics in px (mono 11.5px text), shared by the column sizing and the header layout.
/// Approximate advance of one cell or column-name character.
pub const GRID_CHAR_PX: f32 = 7.;
/// Approximate advance of one character of the (10px) column type.
pub const GRID_TYPE_CHAR_PX: f32 = 6.;
/// Horizontal cell padding, both sides together.
pub const GRID_CELL_PADDING_PX: f32 = 20.;
/// Gap between the parts of a header cell.
pub const GRID_GAP_PX: f32 = 6.;
pub const GRID_KEY_ICON_PX: f32 = 11.;
pub const GRID_SORT_ICON_PX: f32 = 12.;
pub const GRID_MIN_COL_PX: f32 = 70.;
pub const GRID_MAX_COL_PX: f32 = 320.;
/// Minimum width of the fixed left row-number (`#`) gutter column.
pub const ROW_NUMBER_MIN_PX: f32 = 44.;

/// Width of the fixed left row-number (`#`) column, wide enough for the largest displayed
/// row number (`start_number + loaded_rows - 1`), at least [`ROW_NUMBER_MIN_PX`].
pub fn row_number_column_width(start_number: u64, row_count: usize, draft_count: usize) -> f32 {
    let loaded = row_count.saturating_sub(draft_count);
    let max_num = if loaded == 0 {
        start_number.max(1)
    } else {
        start_number.saturating_add((loaded - 1) as u64)
    };
    let digits = max_num.to_string().len().max(3);
    (digits as f32 * GRID_CHAR_PX + 22.).max(ROW_NUMBER_MIN_PX)
}

/// Label drawn inside the fixed row-number (`#`) column for `display_index`: `"+"` for leading
/// staged draft rows, and `start_number + (display_index - draft_count)` for loaded rows.
pub fn row_number_label(display_index: usize, start_number: u64, draft_count: usize) -> String {
    if display_index < draft_count {
        "+".into()
    } else {
        start_number
            .saturating_add((display_index - draft_count) as u64)
            .to_string()
    }
}

/// Maps a pointer Y coordinate relative to the row-number gutter's top edge and the list's
/// vertical scroll offset (`<= 0.0` when scrolled down) to a `display_index` in `0..row_count`.
pub fn gutter_row_at_y(
    y_in_gutter: f32,
    scroll_y: f32,
    row_height: f32,
    row_count: usize,
) -> Option<usize> {
    if row_height <= 0. || row_count == 0 {
        return None;
    }
    let content_y = y_in_gutter - scroll_y;
    if content_y < 0. {
        return None;
    }
    let idx = (content_y / row_height).floor() as usize;
    (idx < row_count).then_some(idx)
}

/// Width of a column: wide enough for its widest sampled value and for the whole header
/// (key icon, name, type, sort arrow), within [`GRID_MIN_COL_PX`]..=[`GRID_MAX_COL_PX`].
pub fn column_width(name: &str, data_type: &str, widest_value_chars: usize) -> f32 {
    let content = widest_value_chars as f32 * GRID_CHAR_PX;
    let header = name.chars().count() as f32 * GRID_CHAR_PX
        + data_type.chars().count() as f32 * GRID_TYPE_CHAR_PX
        + GRID_KEY_ICON_PX
        + GRID_SORT_ICON_PX
        + 3. * GRID_GAP_PX;
    (content.max(header) + GRID_CELL_PADDING_PX).clamp(GRID_MIN_COL_PX, GRID_MAX_COL_PX)
}

/// Room for the column name in a header cell of `width` once the padding, the key icon
/// (`pk`), the sort arrow (`sorted`) and the gap before the type (`has_type`) are taken. The
/// type label only gets what the name leaves, so it is truncated first.
pub fn header_name_budget(width: f32, pk: bool, sorted: bool, has_type: bool) -> f32 {
    let mut taken = GRID_CELL_PADDING_PX;
    if pk {
        taken += GRID_KEY_ICON_PX + GRID_GAP_PX;
    }
    if sorted {
        taken += GRID_SORT_ICON_PX + GRID_GAP_PX;
    }
    if has_type {
        taken += GRID_GAP_PX;
    }
    (width - taken).max(0.)
}

/// Horizontal scroll distance (from the left edge) that brings column `col` of `widths` fully
/// into a `viewport` wide view currently scrolled by `scrolled`, moving as little as possible.
/// A column wider than the view is aligned to its left edge.
pub fn scroll_x_to_reveal(widths: &[f32], col: usize, scrolled: f32, viewport: f32) -> f32 {
    let Some(&width) = widths.get(col) else {
        return scrolled;
    };
    let left: f32 = widths[..col].iter().sum();
    if left < scrolled || width > viewport {
        left
    } else if left + width > scrolled + viewport {
        left + width - viewport
    } else {
        scrolled
    }
}

/// The columns a grid row builds, and the widths of the ones it skips on either side.
#[derive(Debug, Clone, PartialEq)]
pub struct ColumnSpan {
    pub range: Range<usize>,
    /// Total width of the columns before `range`.
    pub before: f32,
    /// Total width of the columns after `range`.
    pub after: f32,
}

/// Columns of `widths` that show in a `viewport` wide view scrolled by `scrolled` from the
/// left edge, plus one more on each side so a scroll step never reveals an unbuilt column.
pub fn visible_columns(widths: &[f32], scrolled: f32, viewport: f32) -> ColumnSpan {
    let mut start = 0;
    let mut left = 0.;
    while start < widths.len() && left + widths[start] <= scrolled {
        left += widths[start];
        start += 1;
    }
    let mut end = start;
    while end < widths.len() && left < scrolled + viewport {
        left += widths[end];
        end += 1;
    }
    let range = start.saturating_sub(1)..(end + 1).min(widths.len());
    ColumnSpan {
        before: widths[..range.start].iter().sum(),
        after: widths[range.end..].iter().sum(),
        range,
    }
}

/// How the grid draws a cell.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CellKind {
    /// Italic, muted `NULL`.
    Null,
    /// Right-aligned.
    Number,
    Text,
    /// Holds a staged edit: accent tint and inset border, whatever the value.
    Staged,
}

pub fn cell_style_kind(value: &Value, is_staged: bool) -> CellKind {
    match value {
        _ if is_staged => CellKind::Staged,
        Value::Null => CellKind::Null,
        Value::Int(_) | Value::Float(_) => CellKind::Number,
        _ => CellKind::Text,
    }
}

/// Whether row `index` gets the zebra fill (every other row, starting with the second).
pub fn row_is_zebra(index: usize) -> bool {
    index % 2 == 1
}

/// `CREATE TABLE` (plus its secondary indexes) rebuilt from introspected metadata. Defaults
/// are copied verbatim; CHECK constraints, triggers and engine options are not known. Views
/// get a comment, as their definition is not part of the metadata.
pub fn reconstruct_ddl(engine: EngineKind, object: &ObjectSchema) -> String {
    let q = |ident: &str| quote_ident(engine, ident);
    let list = |cols: &[String]| cols.iter().map(|c| q(c)).collect::<Vec<_>>().join(", ");
    let table = quote_qualified(engine, object.schema.as_deref(), &object.name);
    if object.kind.contains("view") {
        let columns: Vec<&str> = object.columns.iter().map(|c| c.name.as_str()).collect();
        return format!(
            "-- {} {table}: its definition is not available from metadata.\n-- Columns: {}",
            object.kind,
            columns.join(", ")
        );
    }

    let mut lines: Vec<String> = object
        .columns
        .iter()
        .map(|c| {
            let mut line = format!("{} {}", q(&c.name), c.data_type);
            if !c.nullable {
                line.push_str(" NOT NULL");
            }
            if let Some(default) = &c.default_value {
                line.push_str(&format!(" DEFAULT {default}"));
            }
            line
        })
        .collect();
    let primary = object.indexes.iter().find(|i| i.is_primary);
    let pk: Vec<String> = match primary {
        Some(index) => index.columns.clone(),
        None => object
            .columns
            .iter()
            .filter(|c| c.is_primary_key)
            .map(|c| c.name.clone())
            .collect(),
    };
    if !pk.is_empty() {
        lines.push(format!("PRIMARY KEY ({})", list(&pk)));
    }
    for fk in &object.foreign_keys {
        let referenced = match engine {
            EngineKind::Postgres => {
                let (s, t) = split_object_ref(engine, &fk.referenced_table);
                quote_qualified(engine, s, t)
            }
            _ => q(&fk.referenced_table),
        };
        let constraint = fk
            .name
            .as_deref()
            .map(|n| format!("CONSTRAINT {} ", q(n)))
            .unwrap_or_default();
        let mut clause = format!(
            "{constraint}FOREIGN KEY ({}) REFERENCES {referenced} ({})",
            list(&fk.columns),
            list(&fk.referenced_columns)
        );
        if let Some(on_delete) = fk
            .on_delete
            .as_deref()
            .filter(|a| !a.is_empty() && !a.eq_ignore_ascii_case("NO ACTION"))
        {
            clause.push_str(&format!(" ON DELETE {on_delete}"));
        }
        if let Some(on_update) = fk
            .on_update
            .as_deref()
            .filter(|a| !a.is_empty() && !a.eq_ignore_ascii_case("NO ACTION"))
        {
            clause.push_str(&format!(" ON UPDATE {on_update}"));
        }
        lines.push(clause);
    }

    let mut ddl = format!("CREATE TABLE {table} (\n  {}\n);", lines.join(",\n  "));
    for index in &object.indexes {
        // SQLite's automatic indexes back UNIQUE/PRIMARY KEY constraints and cannot be
        // created by name.
        let internal = engine == EngineKind::Sqlite && index.name.starts_with("sqlite_autoindex");
        if index.is_primary || internal {
            continue;
        }
        ddl.push_str(&format!(
            "\nCREATE {}INDEX {} ON {table} ({});",
            if index.is_unique { "UNIQUE " } else { "" },
            q(&index.name),
            list(&index.columns)
        ));
    }
    ddl
}

#[cfg(test)]
mod tests {
    use super::*;
    use manta_core::driver::ForeignKeyInfo;

    #[test]
    fn pg_ddl_quotes_qualified_referenced_table() {
        let obj = ObjectSchema {
            name: "orders".into(),
            schema: Some("public".into()),
            kind: "table".into(),
            columns: vec![ColumnInfo {
                name: "customer_id".into(),
                data_type: "integer".into(),
                nullable: false,
                is_primary_key: false,
                default_value: None,
                is_auto_generated: false,
                origin: None,
                is_generated: false,
                on_update_expr: None,
                enum_values: Vec::new(),
            }],
            indexes: vec![],
            foreign_keys: vec![ForeignKeyInfo {
                name: Some("orders_customer_fk".into()),
                columns: vec!["customer_id".into()],
                referenced_table: "sales.Customers".into(),
                referenced_columns: vec!["id".into()],
                referenced_database: None,
                on_delete: None,
                on_update: None,
            }],
        };
        let ddl = reconstruct_ddl(EngineKind::Postgres, &obj);
        assert!(
            ddl.contains("REFERENCES \"sales\".\"Customers\" (\"id\")"),
            "{ddl}"
        );
    }

    #[test]
    fn reconstruct_ddl_emits_non_default_fk_actions() {
        let obj = ObjectSchema {
            name: "orders".into(),
            schema: Some("public".into()),
            kind: "table".into(),
            columns: vec![ColumnInfo {
                name: "customer_id".into(),
                data_type: "integer".into(),
                nullable: false,
                is_primary_key: false,
                default_value: None,
                is_auto_generated: false,
                origin: None,
                is_generated: false,
                on_update_expr: None,
                enum_values: Vec::new(),
            }],
            indexes: vec![],
            foreign_keys: vec![ForeignKeyInfo {
                name: Some("orders_customer_fk".into()),
                columns: vec!["customer_id".into()],
                referenced_table: "public.customers".into(),
                referenced_columns: vec!["id".into()],
                referenced_database: None,
                on_delete: Some("CASCADE".into()),
                on_update: Some("NO ACTION".into()),
            }],
        };
        let ddl = reconstruct_ddl(EngineKind::Postgres, &obj);
        assert!(ddl.contains("ON DELETE CASCADE"), "{ddl}");
        assert!(!ddl.contains("ON UPDATE NO ACTION"), "{ddl}");
    }

    #[test]
    fn visible_columns_covers_the_view_plus_one_column_each_side() {
        let w = [100., 100., 100., 100., 100., 100.];
        // At the left edge: columns 0..3 are in view, plus column 3 to the right.
        let span = visible_columns(&w, 0., 250.);
        assert_eq!(span.range, 0..4);
        assert_eq!((span.before, span.after), (0., 200.));
        // Scrolled to 220: columns 2..5 are in view, plus 1 and 5 on either side.
        let span = visible_columns(&w, 220., 250.);
        assert_eq!(span.range, 1..6);
        assert_eq!((span.before, span.after), (100., 0.));
        // A column ending exactly at the left edge is out of view.
        assert_eq!(visible_columns(&w, 200., 100.).range, 1..4);
        // Skipped widths plus built widths always add up to the full width.
        for scrolled in [0., 37., 150., 333., 600.] {
            let span = visible_columns(&w, scrolled, 180.);
            let built: f32 = w[span.range.clone()].iter().sum();
            assert_eq!(span.before + built + span.after, 600.);
        }
        assert_eq!(visible_columns(&[], 0., 250.).range, 0..0);
    }

    #[test]
    fn scroll_x_to_reveal_moves_only_as_far_as_needed() {
        let w = [100., 100., 100., 100., 100.];
        // Already fully visible: unchanged.
        assert_eq!(scroll_x_to_reveal(&w, 1, 0., 250.), 0.);
        // Off to the right: its right edge lands on the view's right edge.
        assert_eq!(scroll_x_to_reveal(&w, 3, 0., 250.), 150.);
        // Partly cut on the right.
        assert_eq!(scroll_x_to_reveal(&w, 2, 0., 250.), 50.);
        // Off to the left: its left edge lands on the view's left edge.
        assert_eq!(scroll_x_to_reveal(&w, 0, 150., 250.), 0.);
        assert_eq!(scroll_x_to_reveal(&w, 1, 150., 250.), 100.);
        // Wider than the view: left-aligned.
        assert_eq!(scroll_x_to_reveal(&[50., 400.], 1, 0., 250.), 50.);
        // Out of range: unchanged.
        assert_eq!(scroll_x_to_reveal(&w, 9, 70., 250.), 70.);
    }

    #[test]
    fn row_number_width_labels_and_hit_testing() {
        assert_eq!(row_number_column_width(1, 50, 0), ROW_NUMBER_MIN_PX);
        assert!(row_number_column_width(10_000, 500, 0) > ROW_NUMBER_MIN_PX);
        assert_eq!(row_number_label(0, 501, 2), "+");
        assert_eq!(row_number_label(1, 501, 2), "+");
        assert_eq!(row_number_label(2, 501, 2), "501");
        assert_eq!(row_number_label(3, 501, 2), "502");
        // At scroll_y = 0, y = 0..28 -> row 0; y = 30 -> row 1.
        assert_eq!(gutter_row_at_y(5., 0., 28., 10), Some(0));
        assert_eq!(gutter_row_at_y(30., 0., 28., 10), Some(1));
        // Scrolled down 100px (scroll_y = -100): y = 12 -> content_y = 112 -> row 4.
        assert_eq!(gutter_row_at_y(12., -100., 28., 10), Some(4));
        // Below last row -> None.
        assert_eq!(gutter_row_at_y(300., 0., 28., 10), None);
    }
}
