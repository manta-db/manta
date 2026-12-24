//! GPUI-free logic behind the data grid and schema inspector: object references, the WHERE-bar
//! policy check, paging, sorting, cell parsing and the reconstructed DDL.

use std::collections::HashSet;
use std::ops::Range;

use manta_core::connection::{AccessMode, EngineKind};
use manta_core::driver::{
    ColumnInfo, ObjectSchema, PG_CTID_COL, QueryResult, SQLITE_ROWID_COL, SortDirection, SortSpec,
    Value,
};
use manta_core::policy::{ExecutionIntent, check_execution};
use manta_drivers::sql_util::{quote_ident, quote_qualified};

use crate::table_prefs::ColumnLayoutPrefs;
use crate::ui::tokens::GridMetrics;

/// Rows fetched per page.
pub const PAGE_SIZE: usize = 500;

/// Longest cell text rendered in the grid, in characters.
const PREVIEW_CHARS: usize = 200;

/// How drivers address an object: `schema.name` on schema-namespaced engines (PostgreSQL,
/// SQL Server), where a database holds several schemas; the bare name elsewhere (the database
/// is the schema).
pub fn object_ref(engine: EngineKind, schema: Option<&str>, name: &str) -> String {
    if engine.spec().uses_schema_namespace
        && let Some(schema) = schema
    {
        format!("{schema}.{name}")
    } else {
        name.to_string()
    }
}

/// Splits an [`object_ref`] back into its schema and name.
pub fn split_object_ref(engine: EngineKind, object: &str) -> (Option<&str>, &str) {
    if engine.spec().uses_schema_namespace
        && let Some((schema, name)) = object.split_once('.')
    {
        (Some(schema), name)
    } else {
        (None, object)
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

/// Sort keys after a click on `column`'s header. The column cycles ascending, descending,
/// then off. A plain click sorts by that column alone; with `add` (Shift-click) it cycles in
/// place as one more key and the other keys stay.
pub fn next_sort(current: &[SortSpec], column: &str, add: bool) -> Vec<SortSpec> {
    let pos = current.iter().position(|s| s.column == column);
    // A plain click on one key of a multi-column sort starts over from that column.
    let restart = !add && current.len() > 1;
    let direction = match pos.map(|i| current[i].direction) {
        Some(SortDirection::Asc) if !restart => Some(SortDirection::Desc),
        Some(SortDirection::Desc) if !restart => None,
        _ => Some(SortDirection::Asc),
    };
    let mut keys = if add { current.to_vec() } else { Vec::new() };
    let spec = direction.map(|direction| SortSpec {
        column: column.to_string(),
        direction,
    });
    match (add.then_some(pos).flatten(), spec) {
        (Some(i), Some(spec)) => keys[i] = spec,
        (Some(i), None) => {
            keys.remove(i);
        }
        (None, Some(spec)) => keys.push(spec),
        (None, None) => {}
    }
    keys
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

/// Total number of pages for `total_rows` at `page_size` rows per page, at least `1`
/// when `total_rows` is known (`Some(0)` -> `Some(1)`). Returns `None` when `total_rows`
/// is unknown or `page_size == 0`.
pub fn total_pages(total_rows: Option<u64>, page_size: usize) -> Option<u64> {
    if page_size == 0 {
        return None;
    }
    total_rows.map(|rows| rows.div_ceil(page_size as u64).max(1))
}

pub fn thousands(n: u64) -> String {
    insert_thousands(&n.to_string())
}

/// How rows in an editable base table are addressed by `UPDATE` / `DELETE`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RowIdentityMode {
    /// Declared `PRIMARY KEY` columns.
    PrimaryKey(Vec<String>),
    /// A `UNIQUE` index whose columns are all `NOT NULL`.
    UniqueIndex { name: String, columns: Vec<String> },
    /// SQLite hidden `_rowid_` column.
    SqliteRowId,
    /// PostgreSQL hidden `ctid` physical tuple identifier.
    PostgresCtid,
    /// MySQL / MariaDB fallback: match all visible columns with `LIMIT 1`.
    AllColumnsLimitOne,
}

/// Resolves the safest row-identity strategy for `object` on `engine`, or `None` when
/// the object cannot be edited (views or tables with no columns).
pub fn row_identity_mode(engine: EngineKind, object: &ObjectSchema) -> Option<RowIdentityMode> {
    if object.kind.contains("view") || object.columns.is_empty() {
        return None;
    }
    let pk_cols: Vec<String> = object
        .columns
        .iter()
        .filter(|c| c.is_primary_key)
        .map(|c| c.name.clone())
        .collect();
    if !pk_cols.is_empty() {
        return Some(RowIdentityMode::PrimaryKey(pk_cols));
    }
    for idx in &object.indexes {
        if !idx.is_unique || idx.columns.is_empty() {
            continue;
        }
        let mut resolved = Vec::with_capacity(idx.columns.len());
        let mut all_not_null = true;
        for col_name in &idx.columns {
            let found = object.columns.iter().find(|c| {
                c.name == *col_name
                    || (engine
                        .spec()
                        .sql
                        .is_none_or(|s| s.case_insensitive_unquoted_idents)
                        && c.name.eq_ignore_ascii_case(col_name))
            });
            match found {
                Some(c) if !c.nullable => resolved.push(c.name.clone()),
                _ => {
                    all_not_null = false;
                    break;
                }
            }
        }
        if all_not_null && !resolved.is_empty() {
            return Some(RowIdentityMode::UniqueIndex {
                name: idx.name.clone(),
                columns: resolved,
            });
        }
    }
    match engine {
        EngineKind::Sqlite => Some(RowIdentityMode::SqliteRowId),
        EngineKind::Postgres => Some(RowIdentityMode::PostgresCtid),
        EngineKind::MySql | EngineKind::MariaDb => Some(RowIdentityMode::AllColumnsLimitOne),
        _ => None,
    }
}

/// Why the object's cells cannot be edited on `engine`, or `None` when they can.
///
/// Supports keyless base tables via [`row_identity_mode`] (`UNIQUE NOT NULL` index,
/// SQLite `_rowid_`, PostgreSQL `ctid`, or MySQL/MariaDB all-column `LIMIT 1`).
pub fn edit_block_reason_for(
    engine: EngineKind,
    object: &ObjectSchema,
    access: AccessMode,
) -> Option<&'static str> {
    if object.kind.contains("view") {
        Some("Views are read-only")
    } else if access == AccessMode::ReadOnly {
        Some("The connection is read-only")
    } else if row_identity_mode(engine, object).is_none() {
        Some("Table has no editable row identity")
    } else {
        None
    }
}

/// Columns locked from inline editing under `mode` (PK or `UNIQUE NOT NULL` index columns).
pub fn key_columns(mode: &RowIdentityMode) -> &[String] {
    match mode {
        RowIdentityMode::PrimaryKey(cols) | RowIdentityMode::UniqueIndex { columns: cols, .. } => {
            cols
        }
        RowIdentityMode::SqliteRowId
        | RowIdentityMode::PostgresCtid
        | RowIdentityMode::AllColumnsLimitOne => &[],
    }
}

/// Whether `column` may be edited inline under `mode`.
pub fn column_editable_for_mode(
    schema_columns: &[ColumnInfo],
    mode: &RowIdentityMode,
    column: &str,
) -> bool {
    let locked = key_columns(mode);
    schema_columns.iter().any(|c| c.name == column) && !locked.iter().any(|k| k == column)
}

/// Builds the row-identity predicate for `row_idx` in `page` under `mode`.
/// Marks the Nth repeat of an identical row in a keyless table's identity, so editing one of
/// two identical rows stages only that row; never sent to the database.
pub const DUPLICATE_ORDINAL_COL: &str = "__manta_dup__";

pub fn row_identity_key(
    mode: &RowIdentityMode,
    page: &QueryResult,
    row_idx: usize,
) -> Option<Vec<(String, Value)>> {
    let row = page.rows.get(row_idx)?;
    match mode {
        RowIdentityMode::PrimaryKey(cols) | RowIdentityMode::UniqueIndex { columns: cols, .. } => {
            cols.iter()
                .map(|key| {
                    let ix = page.columns.iter().position(|c| c.name == *key)?;
                    Some((key.clone(), row.get(ix)?.clone()))
                })
                .collect()
        }
        RowIdentityMode::SqliteRowId => {
            let id = page.row_ids.get(row_idx)?;
            (!matches!(id, Value::Null)).then(|| vec![(SQLITE_ROWID_COL.to_string(), id.clone())])
        }
        RowIdentityMode::PostgresCtid => {
            let id = page.row_ids.get(row_idx)?;
            (!matches!(id, Value::Null)).then(|| vec![(PG_CTID_COL.to_string(), id.clone())])
        }
        RowIdentityMode::AllColumnsLimitOne => {
            if page.columns.is_empty() || row.len() < page.columns.len() {
                return None;
            }
            let mut key: Vec<(String, Value)> = page
                .columns
                .iter()
                .zip(row.iter())
                .map(|(c, v)| (c.name.clone(), v.clone()))
                .collect();
            let width = page.columns.len();
            let repeats = page.rows[..row_idx]
                .iter()
                .filter(|earlier| earlier.get(..width) == row.get(..width))
                .count();
            if repeats > 0 {
                key.push((DUPLICATE_ORDINAL_COL.to_string(), Value::Int(repeats as i64)));
            }
            Some(key)
        }
    }
}

/// Subtle toolbar hint shown when editing a table without a declared primary key.
pub fn row_identity_notice(mode: &RowIdentityMode) -> Option<String> {
    match mode {
        RowIdentityMode::PrimaryKey(_) => None,
        RowIdentityMode::UniqueIndex { name, .. } => {
            Some(format!("No PK · using unique index {name}"))
        }
        RowIdentityMode::SqliteRowId => Some("No PK · using rowid".into()),
        RowIdentityMode::PostgresCtid => Some("No PK · using ctid".into()),
        RowIdentityMode::AllColumnsLimitOne => {
            Some("No PK · matching all columns (LIMIT 1)".into())
        }
    }
}

/// Explanatory tooltip for [`row_identity_notice`].
pub fn row_identity_tooltip(mode: &RowIdentityMode) -> Option<String> {
    match mode {
        RowIdentityMode::PrimaryKey(_) => None,
        RowIdentityMode::UniqueIndex { name, columns } => Some(format!(
            "No primary key: edits and deletes target rows via UNIQUE NOT NULL index {name} ({}).",
            columns.join(", ")
        )),
        RowIdentityMode::SqliteRowId => Some(
            "No primary key: edits and deletes target rows via SQLite's hidden _rowid_ column."
                .into(),
        ),
        RowIdentityMode::PostgresCtid => Some(
            "No primary key: edits and deletes target rows via PostgreSQL's physical ctid (refreshed after each commit)."
                .into(),
        ),
        RowIdentityMode::AllColumnsLimitOne => Some(
            "No primary key: edits and deletes match all visible column values with LIMIT 1."
                .into(),
        ),
    }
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

/// Byte range of the first case-insensitive occurrence of `needle` in `hay`.
fn find_ignore_case(hay: &str, needle: &str) -> Option<(usize, usize)> {
    if needle.is_empty() {
        return None;
    }
    hay.char_indices().find_map(|(start, _)| {
        let mut rest = hay[start..].char_indices();
        for n in needle.chars() {
            let (_, h) = rest.next()?;
            if !h.to_lowercase().eq(n.to_lowercase()) {
                return None;
            }
        }
        let end = rest.next().map_or(hay.len(), |(i, _)| start + i);
        Some((start, end))
    })
}

/// Cells whose editable text contains `needle` (ignoring case), in reading order. Binary
/// and NULL cells never match.
pub fn find_cells(rows: &[Vec<Value>], needle: &str) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    for (r, row) in rows.iter().enumerate() {
        for (c, value) in row.iter().enumerate() {
            if !matches!(value, Value::Bytes(_) | Value::Null)
                && find_ignore_case(&edit_text(value), needle).is_some()
            {
                out.push((r, c));
            }
        }
    }
    out
}

/// Like [`find_cells`], but restricts matches to currently visible columns (pinned in order,
/// then scrollable in order) and applies staged edits from `staged`.
pub fn find_cells_visible(
    result: &QueryResult,
    staged: &crate::row_ops::CellEdits,
    pk_cols: &[usize],
    visible_cols_in_reading_order: &[usize],
    query: &str,
) -> Vec<(usize, usize)> {
    if query.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    for (r, row) in result.rows.iter().enumerate() {
        let pk: Option<Vec<(String, Value)>> = (!staged.is_empty() && !pk_cols.is_empty())
            .then(|| {
                pk_cols
                    .iter()
                    .map(|&c| {
                        let col = result.columns.get(c)?;
                        let val = row.get(c)?;
                        Some((col.name.clone(), val.clone()))
                    })
                    .collect::<Option<Vec<_>>>()
            })
            .flatten();

        for &c in visible_cols_in_reading_order {
            let Some(col) = result.columns.get(c) else {
                continue;
            };
            let Some(value) = pk
                .as_ref()
                .and_then(|pk| staged.get(pk, &col.name))
                .or_else(|| row.get(c))
            else {
                continue;
            };
            if !matches!(value, Value::Bytes(_) | Value::Null)
                && find_ignore_case(&edit_text(value), query).is_some()
            {
                out.push((r, c));
            }
        }
    }
    out
}

/// `text` with every case-insensitive occurrence of `needle` replaced by `with`.
pub fn replace_ignore_case(text: &str, needle: &str, with: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some((start, end)) = find_ignore_case(rest, needle) {
        out.push_str(&rest[..start]);
        out.push_str(with);
        rest = &rest[end..];
    }
    out.push_str(rest);
    out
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
    use std::fmt::Write;

    /// Collects at most `PREVIEW_CHARS + 1` chars (newline -> `↵`), erroring to stop `Display` early.
    struct Bounded {
        out: String,
        chars: usize,
    }
    impl Write for Bounded {
        fn write_str(&mut self, s: &str) -> std::fmt::Result {
            for c in s.chars() {
                if self.chars > PREVIEW_CHARS {
                    return Err(std::fmt::Error);
                }
                self.out.push(if c == '\n' { '↵' } else { c });
                self.chars += 1;
            }
            Ok(())
        }
    }

    let mut buf = Bounded {
        out: String::new(),
        chars: 0,
    };
    // The only error is our own early stop.
    let _ = write!(buf, "{value}");
    if buf.chars > PREVIEW_CHARS {
        let cut = buf
            .out
            .char_indices()
            .nth(PREVIEW_CHARS)
            .map_or(buf.out.len(), |(i, _)| i);
        buf.out.truncate(cut);
        buf.out.push('…');
    }
    buf.out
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
/// Minimum and maximum column widths allowed during interactive drag-resize / auto-fit.
pub const GRID_RESIZE_MIN_COL_PX: f32 = 56.0;
pub const GRID_RESIZE_MAX_COL_PX: f32 = 640.0;
/// Maximum fraction of the grid viewport allocated to pinned-left columns.
pub const PINNED_MAX_VIEWPORT_RATIO: f32 = 0.45;
/// Minimum horizontal space preserved for the scrollable column region.
pub const SCROLL_MIN_REMAINING_PX: f32 = 160.0;
/// Minimum width of the fixed left row-number (`#`) gutter column.
pub const ROW_NUMBER_MIN_PX: f32 = 44.;

fn row_number_digits(start_number: u64, row_count: usize, draft_count: usize) -> usize {
    let loaded = row_count.saturating_sub(draft_count);
    let max_num = if loaded == 0 {
        start_number.max(1)
    } else {
        start_number.saturating_add((loaded - 1) as u64)
    };
    max_num.to_string().len().max(3)
}

/// Width of the fixed left row-number (`#`) column, wide enough for the largest displayed
/// row number (`start_number + loaded_rows - 1`), at least [`ROW_NUMBER_MIN_PX`].
pub fn row_number_column_width(start_number: u64, row_count: usize, draft_count: usize) -> f32 {
    let digits = row_number_digits(start_number, row_count, draft_count);
    (digits as f32 * GRID_CHAR_PX + 22.).max(ROW_NUMBER_MIN_PX)
}

/// Width of the fixed left row-number (`#`) column scaled by [`GridMetrics`], wide enough for
/// the largest displayed row number (`start_number + loaded_rows - 1`), at least
/// [`ROW_NUMBER_MIN_PX`].
pub fn row_number_column_width_with_metrics(
    start_number: u64,
    row_count: usize,
    draft_count: usize,
    m: GridMetrics,
) -> f32 {
    let digits = row_number_digits(start_number, row_count, draft_count);
    (digits as f32 * m.char_px + 22.).max(ROW_NUMBER_MIN_PX)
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

fn column_width_for(
    name: &str,
    data_type: &str,
    widest_value_chars: usize,
    char_px: f32,
    type_char_px: f32,
    cell_padding_px: f32,
) -> f32 {
    let content = widest_value_chars as f32 * char_px;
    let header = name.chars().count() as f32 * char_px
        + data_type.chars().count() as f32 * type_char_px
        + GRID_KEY_ICON_PX
        + GRID_SORT_ICON_PX
        + 3. * GRID_GAP_PX;
    (content.max(header) + cell_padding_px).clamp(GRID_MIN_COL_PX, GRID_MAX_COL_PX)
}

/// Width of a column: wide enough for its widest sampled value and for the whole header
/// (key icon, name, type, sort arrow), within [`GRID_MIN_COL_PX`]..=[`GRID_MAX_COL_PX`].
pub fn column_width(name: &str, data_type: &str, widest_value_chars: usize) -> f32 {
    column_width_for(
        name,
        data_type,
        widest_value_chars,
        GRID_CHAR_PX,
        GRID_TYPE_CHAR_PX,
        GRID_CELL_PADDING_PX,
    )
}

/// Width of a column scaled by [`GridMetrics`]: wide enough for its widest sampled value and
/// for the whole header, within [`GRID_MIN_COL_PX`]..=[`GRID_MAX_COL_PX`].
pub fn column_width_with_metrics(
    name: &str,
    data_type: &str,
    widest_value_chars: usize,
    m: GridMetrics,
) -> f32 {
    column_width_for(
        name,
        data_type,
        widest_value_chars,
        m.char_px,
        m.type_char_px,
        2.0 * m.cell_px,
    )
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

/// Partitioned column layout after applying persisted widths, pins, and visibility rules.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedColumns {
    pub pinned_indices: Vec<usize>,
    pub scroll_indices: Vec<usize>,
    pub effective_widths: Vec<f32>, // indexed by original result column `0..columns.len()`
    pub pinned_total_px: f32,
    pub scroll_total_px: f32,
    pub hidden_count: usize,
}

/// Resolves visible pinned and scrollable column indices and effective pixel widths from
/// `prefs`, ignoring unknown/dropped column names, keeping at least column `0` visible for
/// non-empty schemas, and capping pinned columns at [`PINNED_MAX_VIEWPORT_RATIO`] of
/// `grid_viewport_px` while reserving [`SCROLL_MIN_REMAINING_PX`] beyond `gutter_px`.
pub fn resolve_columns(
    columns: &[ColumnInfo],
    sampled_widths: &[f32],
    prefs: &ColumnLayoutPrefs,
    grid_viewport_px: f32,
    gutter_px: f32,
) -> ResolvedColumns {
    if columns.is_empty() {
        return ResolvedColumns {
            pinned_indices: Vec::new(),
            scroll_indices: Vec::new(),
            effective_widths: Vec::new(),
            pinned_total_px: 0.0,
            scroll_total_px: 0.0,
            hidden_count: 0,
        };
    }

    let effective_widths: Vec<f32> = columns
        .iter()
        .enumerate()
        .map(|(i, col)| {
            if let Some(&w) = prefs.widths.get(&col.name).filter(|w| w.is_finite()) {
                w.clamp(GRID_RESIZE_MIN_COL_PX, GRID_RESIZE_MAX_COL_PX)
            } else {
                sampled_widths
                    .get(i)
                    .copied()
                    .filter(|w| w.is_finite() && *w > 0.0)
                    .unwrap_or_else(|| column_width(&col.name, &col.data_type, 0))
            }
        })
        .collect();

    let mut is_hidden: Vec<bool> = columns
        .iter()
        .map(|col| prefs.hidden.iter().any(|h| h == &col.name))
        .collect();
    if is_hidden.iter().all(|&h| h) {
        is_hidden[0] = false;
    }

    let cap_by_ratio = (grid_viewport_px * PINNED_MAX_VIEWPORT_RATIO).max(0.0);
    let cap_by_scroll_floor = (grid_viewport_px - gutter_px - SCROLL_MIN_REMAINING_PX).max(0.0);
    let max_pinned_px = cap_by_ratio.min(cap_by_scroll_floor);

    let mut pinned_indices = Vec::new();
    let mut scroll_indices = Vec::new();
    let mut pinned_total_px = 0.0_f32;
    let mut placed = vec![false; columns.len()];
    let mut pin_budget_exhausted = false;

    for name in &prefs.pinned {
        for (i, col) in columns.iter().enumerate() {
            if col.name == *name && !is_hidden[i] && !placed[i] {
                placed[i] = true;
                let w = effective_widths[i];
                if !pin_budget_exhausted && pinned_total_px + w <= max_pinned_px {
                    pinned_indices.push(i);
                    pinned_total_px += w;
                } else {
                    pin_budget_exhausted = true;
                    scroll_indices.push(i);
                }
                break;
            }
        }
    }

    for name in &prefs.order {
        for (i, col) in columns.iter().enumerate() {
            if col.name == *name && !is_hidden[i] && !placed[i] {
                placed[i] = true;
                scroll_indices.push(i);
                break;
            }
        }
    }

    for i in 0..columns.len() {
        if !is_hidden[i] && !placed[i] {
            placed[i] = true;
            scroll_indices.push(i);
        }
    }

    let scroll_total_px: f32 = scroll_indices.iter().map(|&i| effective_widths[i]).sum();
    let hidden_count = is_hidden.iter().filter(|&&h| h).count();

    ResolvedColumns {
        pinned_indices,
        scroll_indices,
        effective_widths,
        pinned_total_px,
        scroll_total_px,
        hidden_count,
    }
}

/// Horizontal scroll offset for `scroll_indices` that reveals original column `col`.
/// Returns `None` if `col` is pinned (already visible) or hidden.
pub fn scroll_x_to_reveal_resolved(
    resolved: &ResolvedColumns,
    col: usize,
    scrolled: f32,
    scroll_viewport: f32,
) -> Option<f32> {
    let scroll_pos = resolved.scroll_indices.iter().position(|&c| c == col)?;
    let scroll_widths: Vec<f32> = resolved
        .scroll_indices
        .iter()
        .map(|&i| resolved.effective_widths[i])
        .collect();
    Some(scroll_x_to_reveal(
        &scroll_widths,
        scroll_pos,
        scrolled,
        scroll_viewport,
    ))
}

/// Unhides `col` in `prefs` (if hidden), resolves the updated column layout, and computes the
/// horizontal scroll offset needed to reveal `col` via [`scroll_x_to_reveal_resolved`].
/// Returns `(prefs_changed, resolved, scroll_target)`.
#[allow(clippy::too_many_arguments)]
pub fn unhide_and_reveal_column(
    columns: &[ColumnInfo],
    sampled_widths: &[f32],
    prefs: &mut ColumnLayoutPrefs,
    col: usize,
    grid_viewport_px: f32,
    gutter_px: f32,
    scrolled: f32,
    scroll_viewport_px: f32,
) -> (bool, ResolvedColumns, Option<f32>) {
    let mut changed = false;
    if let Some(column) = columns.get(col) {
        let before = prefs.hidden.len();
        prefs.hidden.retain(|name| name != &column.name);
        changed = prefs.hidden.len() != before;
    }
    let resolved = resolve_columns(
        columns,
        sampled_widths,
        prefs,
        grid_viewport_px,
        gutter_px,
    );
    let target = scroll_x_to_reveal_resolved(&resolved, col, scrolled, scroll_viewport_px);
    (changed, resolved, target)
}

fn clean_pinned_names(prefs: &ColumnLayoutPrefs, columns: &[ColumnInfo]) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for name in &prefs.pinned {
        if columns.iter().any(|c| c.name == *name) && seen.insert(name.clone()) {
            out.push(name.clone());
        }
    }
    out
}

fn canonical_scroll_order(
    prefs: &ColumnLayoutPrefs,
    columns: &[ColumnInfo],
    pinned: &[String],
) -> Vec<String> {
    let pinned_set: HashSet<&str> = pinned.iter().map(String::as_str).collect();
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for name in &prefs.order {
        if !pinned_set.contains(name.as_str())
            && columns.iter().any(|c| c.name == *name)
            && seen.insert(name.clone())
        {
            out.push(name.clone());
        }
    }
    for col in columns {
        if !pinned_set.contains(col.name.as_str()) && seen.insert(col.name.clone()) {
            out.push(col.name.clone());
        }
    }
    out
}

fn shift_item(list: &mut Vec<String>, pos: usize, delta: isize) -> bool {
    let Ok(target) = usize::try_from(pos as isize + delta) else {
        return false;
    };
    if target >= list.len() {
        return false;
    }
    let item = list.remove(pos);
    list.insert(target, item);
    true
}

/// Reorders `dragged_name` relative to `target_name` (`insert_after`: place after target vs
/// before). `target_in_pinned` determines whether `dragged_name` ends up in `prefs.pinned` or
/// in `prefs.order`. Initializes `prefs.order` from `columns` if empty and prunes unknown names.
pub fn reorder_column_layout(
    prefs: &mut ColumnLayoutPrefs,
    columns: &[ColumnInfo],
    dragged_name: &str,
    target_name: &str,
    insert_after: bool,
    target_in_pinned: bool,
) -> bool {
    if dragged_name == target_name
        || !columns.iter().any(|c| c.name == dragged_name)
        || !columns.iter().any(|c| c.name == target_name)
    {
        return false;
    }

    let mut pinned = clean_pinned_names(prefs, columns);
    let mut order = canonical_scroll_order(prefs, columns, &pinned);
    let prev_pinned = pinned.clone();
    let prev_order = order.clone();

    pinned.retain(|n| n != dragged_name);
    order.retain(|n| n != dragged_name);

    if target_in_pinned {
        if let Some(pos) = pinned.iter().position(|n| n == target_name) {
            let idx = if insert_after { pos + 1 } else { pos };
            pinned.insert(idx, dragged_name.to_string());
        } else {
            pinned.push(dragged_name.to_string());
        }
    } else if let Some(pos) = order.iter().position(|n| n == target_name) {
        let idx = if insert_after { pos + 1 } else { pos };
        order.insert(idx, dragged_name.to_string());
    } else {
        // Target is an overflowed pinned column at the start of the scrollable zone.
        order.insert(0, dragged_name.to_string());
    }

    if pinned == prev_pinned && order == prev_order {
        return false;
    }
    prefs.pinned = pinned;
    prefs.order = order;
    true
}

/// Moves `col_name` by `delta` steps (`-1` up/left, `+1` down/right) within its current zone
/// (`prefs.pinned` if pinned, otherwise `prefs.order` among non-pinned schema columns).
/// Returns `false` if `col_name` is unknown, `delta == 0`, or at a zone boundary.
pub fn nudge_column_order(
    prefs: &mut ColumnLayoutPrefs,
    columns: &[ColumnInfo],
    col_name: &str,
    delta: isize,
) -> bool {
    if delta == 0 || !columns.iter().any(|c| c.name == col_name) {
        return false;
    }

    let mut pinned = clean_pinned_names(prefs, columns);
    if let Some(pos) = pinned.iter().position(|n| n == col_name) {
        if !shift_item(&mut pinned, pos, delta) {
            return false;
        }
        prefs.pinned = pinned;
        return true;
    }

    let mut order = canonical_scroll_order(prefs, columns, &pinned);
    let Some(pos) = order.iter().position(|n| n == col_name) else {
        return false;
    };
    if !shift_item(&mut order, pos, delta) {
        return false;
    }
    prefs.order = order;
    true
}

/// Numeric summary for a multi-row focused-column selection.
#[derive(Debug, Clone, PartialEq)]
pub struct NumericStats {
    pub count: usize,
    pub non_null: usize,
    pub null_count: usize,
    pub sum: f64,
    pub avg: f64,
    pub min: f64,
    pub max: f64,
}

/// Categorical summary for non-numeric, mixed, or all-NULL selections.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CategoricalStats {
    pub count: usize,
    pub non_null: usize,
    pub null_count: usize,
    pub distinct: usize,
}

/// Classification of [`SelectionStats`].
#[derive(Debug, Clone, PartialEq)]
pub enum SelectionStatsKind {
    Numeric(NumericStats),
    Categorical(CategoricalStats),
}

/// Quick Stats summary for a focused column across a multi-row selection.
#[derive(Debug, Clone, PartialEq)]
pub struct SelectionStats {
    pub column: String,
    pub kind: SelectionStatsKind,
}

fn parse_numeric_value(value: &Value) -> Option<f64> {
    match value {
        Value::Int(i) => Some(*i as f64),
        Value::Float(f) if f.is_finite() => Some(*f),
        Value::Text(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                None
            } else {
                trimmed.parse::<f64>().ok().filter(|f| f.is_finite())
            }
        }
        _ => None,
    }
}

/// Aggregates `values` for `column`. Returns `None` when fewer than 2 values are provided.
/// Computes [`NumericStats`] when all non-null values are finite numbers (including numeric
/// decimal text) and at least one non-null value exists; otherwise falls back to
/// [`CategoricalStats`].
pub fn compute_selection_stats<'a>(
    column: impl Into<String>,
    values: impl IntoIterator<Item = &'a Value>,
) -> Option<SelectionStats> {
    let mut count = 0_usize;
    let mut non_null = 0_usize;
    let mut null_count = 0_usize;
    let mut distinct = HashSet::new();
    let mut all_numeric = true;
    let mut sum = 0.0_f64;
    let mut min = f64::INFINITY;
    let mut max = f64::NEG_INFINITY;

    for value in values {
        count += 1;
        if matches!(value, Value::Null) {
            null_count += 1;
            continue;
        }
        non_null += 1;
        distinct.insert(cell_preview(value));
        if all_numeric {
            if let Some(num) = parse_numeric_value(value) {
                sum += num;
                if num < min {
                    min = num;
                }
                if num > max {
                    max = num;
                }
            } else {
                all_numeric = false;
            }
        }
    }

    if count < 2 {
        return None;
    }

    let kind = if all_numeric && non_null > 0 && sum.is_finite() {
        let normalize = |x: f64| if x == 0.0 { 0.0 } else { x };
        let sum = normalize(sum);
        let avg = normalize(sum / non_null as f64);
        let min = normalize(min);
        let max = normalize(max);
        SelectionStatsKind::Numeric(NumericStats {
            count,
            non_null,
            null_count,
            sum,
            avg,
            min,
            max,
        })
    } else {
        SelectionStatsKind::Categorical(CategoricalStats {
            count,
            non_null,
            null_count,
            distinct: distinct.len(),
        })
    };

    Some(SelectionStats {
        column: column.into(),
        kind,
    })
}

fn insert_thousands(digits: &str) -> String {
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

fn format_stat_number(value: f64) -> String {
    if !value.is_finite() {
        return "—".into();
    }
    let value = if value == 0.0 { 0.0 } else { value };
    let abs = value.abs();
    if abs > 0.0 && (abs < 1e-4 || abs >= 1e15) {
        return format!("{value:.4e}");
    }
    let neg = value < 0.0;
    let formatted = format!("{abs:.4}");
    let (int_part, frac_part) = formatted.split_once('.').unwrap_or((&formatted, ""));
    let frac = frac_part.trim_end_matches('0');
    let int_with_commas = insert_thousands(int_part);
    let sign = if neg && (int_part != "0" || !frac.is_empty()) {
        "-"
    } else {
        ""
    };
    if frac.is_empty() {
        format!("{sign}{int_with_commas}")
    } else {
        format!("{sign}{int_with_commas}.{frac}")
    }
}

/// Formats `stats` for the StatusFooter Quick Stats pill.
pub fn format_stats_pill(stats: &SelectionStats, compact: bool) -> String {
    match &stats.kind {
        SelectionStatsKind::Numeric(n) => {
            if compact {
                format!(
                    "Σ {} · Sum {} · Avg {}",
                    stats.column,
                    format_stat_number(n.sum),
                    format_stat_number(n.avg),
                )
            } else {
                format!(
                    "Σ {} · Sum {} · Avg {} · Min {} · Max {}",
                    stats.column,
                    format_stat_number(n.sum),
                    format_stat_number(n.avg),
                    format_stat_number(n.min),
                    format_stat_number(n.max),
                )
            }
        }
        SelectionStatsKind::Categorical(c) => {
            if compact {
                format!("{} · {} distinct", stats.column, thousands(c.distinct as u64))
            } else if c.null_count > 0 {
                format!(
                    "{} · {} non-null · {} distinct · {} NULL",
                    stats.column,
                    thousands(c.non_null as u64),
                    thousands(c.distinct as u64),
                    thousands(c.null_count as u64),
                )
            } else {
                format!(
                    "{} · {} non-null · {} distinct",
                    stats.column,
                    thousands(c.non_null as u64),
                    thousands(c.distinct as u64),
                )
            }
        }
    }
}

/// Formats `stats` as a full multi-line hover tooltip.
pub fn format_stats_tooltip(stats: &SelectionStats) -> String {
    match &stats.kind {
        SelectionStatsKind::Numeric(n) => format!(
            "{} ({} selected, {} non-null, {} NULL)\nSum: {}\nAvg: {}\nMin: {}\nMax: {}",
            stats.column,
            thousands(n.count as u64),
            thousands(n.non_null as u64),
            thousands(n.null_count as u64),
            format_stat_number(n.sum),
            format_stat_number(n.avg),
            format_stat_number(n.min),
            format_stat_number(n.max),
        ),
        SelectionStatsKind::Categorical(c) => format!(
            "{} ({} selected, {} non-null, {} NULL)\nDistinct: {}",
            stats.column,
            thousands(c.count as u64),
            thousands(c.non_null as u64),
            thousands(c.null_count as u64),
            thousands(c.distinct as u64),
        ),
    }
}

/// Formats `stats` for clipboard copy when clicking the Quick Stats pill.
pub fn format_stats_clipboard(stats: &SelectionStats) -> String {
    format_stats_tooltip(stats)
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
        let referenced = if engine.spec().uses_schema_namespace {
            let (s, t) = split_object_ref(engine, &fk.referenced_table);
            quote_qualified(engine, s, t)
        } else {
            q(&fk.referenced_table)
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
    fn mssql_object_ref_split_and_ddl_use_schema_namespace() {
        assert_eq!(object_ref(EngineKind::MsSql, Some("dbo"), "orders"), "dbo.orders");
        assert_eq!(object_ref(EngineKind::MsSql, Some("sales"), "orders"), "sales.orders");
        assert_eq!(object_ref(EngineKind::MsSql, None, "orders"), "orders");
        assert_eq!(
            split_object_ref(EngineKind::MsSql, "sales.orders"),
            (Some("sales"), "orders")
        );
        assert_eq!(
            split_object_ref(EngineKind::MsSql, "orders"),
            (None, "orders")
        );

        let obj = ObjectSchema {
            name: "orders".into(),
            schema: Some("dbo".into()),
            kind: "table".into(),
            columns: vec![ColumnInfo {
                name: "customer_id".into(),
                data_type: "int".into(),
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
                name: Some("FK_orders_customer".into()),
                columns: vec!["customer_id".into()],
                referenced_table: "sales.Customers".into(),
                referenced_columns: vec!["id".into()],
                referenced_database: None,
                on_delete: None,
                on_update: None,
            }],
        };
        let ddl = reconstruct_ddl(EngineKind::MsSql, &obj);
        assert!(ddl.contains("CREATE TABLE [dbo].[orders]"), "{ddl}");
        assert!(
            ddl.contains("REFERENCES [sales].[Customers] ([id])"),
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

    #[test]
    fn row_identity_mode_follows_three_tier_priority() {
        use manta_core::driver::IndexInfo;
        let col = |name: &str, pk: bool, nullable: bool| ColumnInfo {
            name: name.into(),
            data_type: "text".into(),
            nullable,
            is_primary_key: pk,
            default_value: None,
            is_auto_generated: false,
            origin: None,
            is_generated: false,
            on_update_expr: None,
            enum_values: Vec::new(),
        };
        let table = |cols: Vec<ColumnInfo>, indexes: Vec<IndexInfo>| ObjectSchema {
            name: "notes".into(),
            schema: None,
            kind: "table".into(),
            columns: cols,
            indexes,
            foreign_keys: vec![],
        };

        // Tier 1: declared PK wins over unique index.
        let with_pk = table(
            vec![col("id", true, false), col("slug", false, false)],
            vec![IndexInfo {
                name: "idx_slug".into(),
                columns: vec!["slug".into()],
                is_unique: true,
                is_primary: false,
                constraint_name: None,
                is_immutable: false,
                ..Default::default()
            }],
        );
        assert_eq!(
            row_identity_mode(EngineKind::Postgres, &with_pk),
            Some(RowIdentityMode::PrimaryKey(vec!["id".into()]))
        );

        // Tier 2: UNIQUE NOT NULL index wins over engine fallback; nullable unique index is skipped.
        let with_unique = table(
            vec![col("email", false, true), col("slug", false, false)],
            vec![
                IndexInfo {
                    name: "idx_email".into(),
                    columns: vec!["email".into()],
                    is_unique: true,
                    is_primary: false,
                    constraint_name: None,
                    is_immutable: false,
                    ..Default::default()
                },
                IndexInfo {
                    name: "idx_slug".into(),
                    columns: vec!["slug".into()],
                    is_unique: true,
                    is_primary: false,
                    constraint_name: None,
                    is_immutable: false,
                    ..Default::default()
                },
            ],
        );
        let mode = row_identity_mode(EngineKind::Sqlite, &with_unique).unwrap();
        assert_eq!(
            mode,
            RowIdentityMode::UniqueIndex {
                name: "idx_slug".into(),
                columns: vec!["slug".into()],
            }
        );
        assert!(!column_editable_for_mode(&with_unique.columns, &mode, "slug"));
        assert!(column_editable_for_mode(&with_unique.columns, &mode, "email"));

        // Tier 3: engine-specific fallback when no PK and no UNIQUE NOT NULL index.
        let keyless = table(vec![col("title", false, true), col("body", false, true)], vec![]);
        assert_eq!(
            row_identity_mode(EngineKind::Sqlite, &keyless),
            Some(RowIdentityMode::SqliteRowId)
        );
        assert_eq!(
            row_identity_mode(EngineKind::Postgres, &keyless),
            Some(RowIdentityMode::PostgresCtid)
        );
        assert_eq!(
            row_identity_mode(EngineKind::MySql, &keyless),
            Some(RowIdentityMode::AllColumnsLimitOne)
        );
        assert_eq!(
            row_identity_mode(EngineKind::MariaDb, &keyless),
            Some(RowIdentityMode::AllColumnsLimitOne)
        );
        assert!(column_editable_for_mode(
            &keyless.columns,
            &RowIdentityMode::SqliteRowId,
            "title"
        ));
        assert_eq!(
            edit_block_reason_for(EngineKind::Sqlite, &keyless, AccessMode::AutoApprove),
            None
        );
        assert!(
            edit_block_reason_for(EngineKind::Sqlite, &keyless, AccessMode::ReadOnly).is_some()
        );

        // Views are always None / blocked.
        let view = ObjectSchema {
            kind: "view".into(),
            ..keyless.clone()
        };
        assert_eq!(row_identity_mode(EngineKind::Sqlite, &view), None);
        assert!(edit_block_reason_for(EngineKind::Sqlite, &view, AccessMode::AutoApprove).is_some());
    }

    #[test]
    fn row_identity_key_extracts_rowid_ctid_and_all_columns() {
        let col = |name: &str| ColumnInfo {
            name: name.into(),
            data_type: "text".into(),
            nullable: true,
            is_primary_key: false,
            default_value: None,
            is_auto_generated: false,
            origin: None,
            is_generated: false,
            on_update_expr: None,
            enum_values: Vec::new(),
        };
        let page = QueryResult {
            columns: vec![col("title"), col("body")],
            rows: vec![vec![Value::Text("a".into()), Value::Null]],
            row_ids: vec![Value::Int(7)],
            ..Default::default()
        };
        assert_eq!(
            row_identity_key(&RowIdentityMode::SqliteRowId, &page, 0),
            Some(vec![(SQLITE_ROWID_COL.into(), Value::Int(7))])
        );
        assert_eq!(
            row_identity_key(&RowIdentityMode::AllColumnsLimitOne, &page, 0),
            Some(vec![
                ("title".into(), Value::Text("a".into())),
                ("body".into(), Value::Null),
            ])
        );
        let pg_page = QueryResult {
            row_ids: vec![Value::Text("(0,2)".into())],
            ..page.clone()
        };
        assert_eq!(
            row_identity_key(&RowIdentityMode::PostgresCtid, &pg_page, 0),
            Some(vec![(PG_CTID_COL.into(), Value::Text("(0,2)".into()))])
        );
        // Empty row_ids (e.g. SQLite WITHOUT ROWID table) returns None.
        let no_rowid_page = QueryResult {
            row_ids: vec![],
            ..page
        };
        assert_eq!(
            row_identity_key(&RowIdentityMode::SqliteRowId, &no_rowid_page, 0),
            None
        );
    }

    #[test]
    fn identical_rows_without_a_key_get_distinct_identities() {
        let col = |name: &str| ColumnInfo {
            name: name.into(),
            data_type: "text".into(),
            nullable: true,
            is_primary_key: false,
            default_value: None,
            is_auto_generated: false,
            origin: None,
            is_generated: false,
            on_update_expr: None,
            enum_values: Vec::new(),
        };
        let dup = vec![Value::Text("dup".into()), Value::Text("same".into())];
        let page = QueryResult {
            columns: vec![col("kind"), col("payload")],
            rows: vec![dup.clone(), vec![Value::Text("x".into()), Value::Null], dup.clone()],
            ..Default::default()
        };
        let mode = RowIdentityMode::AllColumnsLimitOne;
        let first = row_identity_key(&mode, &page, 0).unwrap();
        let second = row_identity_key(&mode, &page, 2).unwrap();
        assert_ne!(first, second);
        assert_eq!(
            first,
            vec![
                ("kind".into(), Value::Text("dup".into())),
                ("payload".into(), Value::Text("same".into())),
            ]
        );
        assert_eq!(second[..2], first[..]);
        assert_eq!(second[2], (DUPLICATE_ORDINAL_COL.into(), Value::Int(1)));
    }

    #[test]
    fn column_and_gutter_width_scale_with_grid_metrics() {
        let m13 = crate::ui::tokens::GridDensity::Standard.metrics(13.0, 1.0);
        let m18 = crate::ui::tokens::GridDensity::Standard.metrics(18.0, 1.0);

        let col13 = column_width_with_metrics("customer_name", "text", 20, m13);
        let col18 = column_width_with_metrics("customer_name", "text", 20, m18);
        assert!(col18 > col13, "expected col18 ({col18}) > col13 ({col13})");

        let min_col = column_width_with_metrics("a", "", 0, m13);
        assert_eq!(min_col, GRID_MIN_COL_PX);
        let max_col = column_width_with_metrics("note", "TEXT", 10_000, m18);
        assert_eq!(max_col, GRID_MAX_COL_PX);
        assert!((GRID_MIN_COL_PX..=GRID_MAX_COL_PX).contains(&col13));
        assert!((GRID_MIN_COL_PX..=GRID_MAX_COL_PX).contains(&col18));

        let gutter13 = row_number_column_width_with_metrics(1, 50, 0, m13);
        let gutter18 = row_number_column_width_with_metrics(1, 50, 0, m18);
        assert!(gutter13 >= ROW_NUMBER_MIN_PX);
        assert!(
            gutter18 > gutter13,
            "expected gutter18 ({gutter18}) > gutter13 ({gutter13})"
        );
        let m_compact = crate::ui::tokens::GridDensity::Compact.metrics(12.0, 1.0);
        assert_eq!(
            row_number_column_width_with_metrics(1, 50, 0, m_compact),
            ROW_NUMBER_MIN_PX
        );
    }
}
