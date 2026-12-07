//! Dialect-aware schema diff model, structural Index/FK matching, and selection helpers.

use manta_core::connection::EngineKind;
use manta_core::driver::{ColumnInfo, ForeignKeyInfo, IndexInfo, ObjectSchema};

use crate::compare::{DiffStatus, engines_schema_sync_compatible};
use crate::schema_edit::FkAction;

/// Category of a non-table DDL object compared by normalized SQL definition.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum DdlObjectKind {
    View,
    Function,
    Procedure,
    Trigger,
}

impl DdlObjectKind {
    /// Human-readable display label for badges and detail headers.
    pub fn label(self) -> &'static str {
        match self {
            Self::View => "View",
            Self::Function => "Function",
            Self::Procedure => "Procedure",
            Self::Trigger => "Trigger",
        }
    }

    /// Uppercase SQL keyword for this object kind.
    pub fn sql_keyword(self) -> &'static str {
        match self {
            Self::View => "VIEW",
            Self::Function => "FUNCTION",
            Self::Procedure => "PROCEDURE",
            Self::Trigger => "TRIGGER",
        }
    }
}

/// Input DDL object collected from one endpoint (Source or Target).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DdlObjectInput {
    pub kind: DdlObjectKind,
    /// Bare view name, or `RoutineInfo::display_name()` (includes signature for PG overloads).
    pub name: String,
    pub schema: Option<String>,
    /// Owning table (driver object ref) for triggers.
    pub table: Option<String>,
    /// `None` when the server hides or cannot supply the definition body.
    pub ddl: Option<String>,
}

/// Per-object DDL comparison entry (View, Function, Procedure, or Trigger).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DdlObjectDiff {
    pub kind: DdlObjectKind,
    pub name: String,
    pub schema: Option<String>,
    pub table: Option<String>,
    pub status: DiffStatus,
    pub source_ddl: Option<String>,
    pub target_ddl: Option<String>,
    pub destructive: bool,
    pub unsupported_reason: Option<String>,
    pub checked: bool,
}

/// Line classification for side-by-side DDL diff rendering.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiffLineKind {
    Context,
    Added,
    Removed,
}

/// Single rendered line in a side-by-side DDL diff pane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DdlDiffLine {
    pub kind: DiffLineKind,
    pub text: String,
}

/// Category of a per-table schema difference item.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SchemaItemKind {
    Column,
    Index,
    ForeignKey,
}

/// Structured typed payload stored on a [`SchemaDiffItem`] so DDL compilation does not
/// need to re-parse display strings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SchemaItemPayload {
    Column {
        source: Option<ColumnInfo>,
        target: Option<ColumnInfo>,
    },
    Index {
        source: Option<IndexInfo>,
        target: Option<IndexInfo>,
    },
    ForeignKey {
        source: Option<ForeignKeyInfo>,
        target: Option<ForeignKeyInfo>,
    },
}

/// Single column, index, or foreign key difference within a [`TableSchemaDiff`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SchemaDiffItem {
    pub id: String,
    pub kind: SchemaItemKind,
    pub status: DiffStatus,
    pub name: String,
    pub source_desc: String,
    pub target_desc: String,
    pub payload: SchemaItemPayload,
    pub destructive: bool,
    pub unsupported_reason: Option<String>,
    pub checked: bool,
}

/// Per-table schema comparison entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TableSchemaDiff {
    pub table_name: String,
    pub source: Option<ObjectSchema>,
    pub target: Option<ObjectSchema>,
    pub status: DiffStatus,
    pub unsupported_reason: Option<String>,
    pub checked: bool,
    pub items: Vec<SchemaDiffItem>,
}

/// Summary counts for a [`SchemaDiff`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SchemaDiffCounts {
    pub only_source: usize,
    pub different: usize,
    pub only_target: usize,
    pub identical: usize,
    /// Number of checked tables (`OnlySource`, `OnlyTarget`, and `Different` tables with >= 1 checked item).
    pub selected_tables: usize,
    /// Number of checked child items across `Different` tables.
    pub selected_items: usize,
    /// Number of checked DDL objects (views, routines, triggers).
    pub selected_objects: usize,
}

/// Full schema diff result across all tables and DDL objects in scope.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SchemaDiff {
    pub source_engine: EngineKind,
    pub target_engine: EngineKind,
    pub source_schema: Option<String>,
    pub target_schema: Option<String>,
    pub tables: Vec<TableSchemaDiff>,
    pub objects: Vec<DdlObjectDiff>,
}

impl SchemaDiff {
    /// Returns status and selection counts across all tables and DDL objects.
    pub fn counts(&self) -> SchemaDiffCounts {
        let mut counts = SchemaDiffCounts::default();
        for table in &self.tables {
            match table.status {
                DiffStatus::OnlySource => counts.only_source += 1,
                DiffStatus::Different => counts.different += 1,
                DiffStatus::OnlyTarget => counts.only_target += 1,
                DiffStatus::Identical => counts.identical += 1,
            }
            if table.checked {
                counts.selected_tables += 1;
            }
            counts.selected_items += table.items.iter().filter(|item| item.checked).count();
        }
        for obj in &self.objects {
            match obj.status {
                DiffStatus::OnlySource => counts.only_source += 1,
                DiffStatus::Different => counts.different += 1,
                DiffStatus::OnlyTarget => counts.only_target += 1,
                DiffStatus::Identical => counts.identical += 1,
            }
            if obj.checked {
                counts.selected_objects += 1;
            }
        }
        counts
    }

    /// Checks all non-destructive, supported changes and unchecks all destructive ones.
    pub fn select_safe(&mut self) {
        for table in &mut self.tables {
            match table.status {
                DiffStatus::OnlySource => {
                    table.checked = table.unsupported_reason.is_none();
                }
                DiffStatus::OnlyTarget | DiffStatus::Identical => {
                    table.checked = false;
                }
                DiffStatus::Different => {
                    for item in &mut table.items {
                        item.checked = !item.destructive && item.unsupported_reason.is_none();
                    }
                    table.checked = table.items.iter().any(|item| item.checked);
                }
            }
        }
        for obj in &mut self.objects {
            obj.checked = obj.status != DiffStatus::Identical
                && !obj.destructive
                && obj.unsupported_reason.is_none();
        }
    }

    /// Checks all supported changes, including destructive drops and index/FK recreations.
    pub fn select_all(&mut self) {
        for table in &mut self.tables {
            match table.status {
                DiffStatus::OnlySource | DiffStatus::OnlyTarget => {
                    table.checked = table.unsupported_reason.is_none();
                }
                DiffStatus::Identical => {
                    table.checked = false;
                }
                DiffStatus::Different => {
                    for item in &mut table.items {
                        item.checked = item.unsupported_reason.is_none();
                    }
                    table.checked = table.items.iter().any(|item| item.checked);
                }
            }
        }
        for obj in &mut self.objects {
            obj.checked =
                obj.status != DiffStatus::Identical && obj.unsupported_reason.is_none();
        }
    }

    /// Clears all table, item, and DDL object selections.
    pub fn clear_selection(&mut self) {
        for table in &mut self.tables {
            table.checked = false;
            for item in &mut table.items {
                item.checked = false;
            }
        }
        for obj in &mut self.objects {
            obj.checked = false;
        }
    }

    /// Toggles selection for table `idx`.
    ///
    /// For `Different` tables:
    /// - If currently checked (any child item is checked), unchecks all child items.
    /// - If currently empty (no child items checked), checks all supported non-destructive items,
    ///   or all supported items if the table only contains destructive supported changes.
    pub fn toggle_table(&mut self, idx: usize) {
        let Some(table) = self.tables.get_mut(idx) else {
            return;
        };
        if table.status == DiffStatus::Identical || table.unsupported_reason.is_some() {
            table.checked = false;
            return;
        }
        match table.status {
            DiffStatus::OnlySource | DiffStatus::OnlyTarget => {
                table.checked = !table.checked;
            }
            DiffStatus::Different => {
                let any_checked = table.items.iter().any(|item| item.checked);
                if any_checked {
                    for item in &mut table.items {
                        item.checked = false;
                    }
                    table.checked = false;
                } else {
                    let has_safe_supported = table
                        .items
                        .iter()
                        .any(|item| !item.destructive && item.unsupported_reason.is_none());
                    for item in &mut table.items {
                        item.checked = item.unsupported_reason.is_none()
                            && (!has_safe_supported || !item.destructive);
                    }
                    table.checked = table.items.iter().any(|item| item.checked);
                }
            }
            DiffStatus::Identical => {}
        }
    }

    /// Toggles selection for item `item_idx` in table `table_idx` and updates parent table state.
    pub fn toggle_item(&mut self, table_idx: usize, item_idx: usize) {
        let Some(table) = self.tables.get_mut(table_idx) else {
            return;
        };
        let Some(item) = table.items.get_mut(item_idx) else {
            return;
        };
        if item.unsupported_reason.is_some() {
            item.checked = false;
        } else {
            item.checked = !item.checked;
        }
        table.checked = table.items.iter().any(|i| i.checked);
    }

    /// Toggles selection for DDL object `idx`.
    pub fn toggle_object(&mut self, idx: usize) {
        let Some(obj) = self.objects.get_mut(idx) else {
            return;
        };
        if obj.status == DiffStatus::Identical || obj.unsupported_reason.is_some() {
            obj.checked = false;
        } else {
            obj.checked = !obj.checked;
        }
    }
}

/// Normalizes DDL text for comparison by unifying line endings, trimming trailing
/// whitespace per line, stripping outer blank lines, and removing a trailing semicolon.
pub fn normalize_ddl(ddl: &str) -> String {
    let normalized = ddl.replace("\r\n", "\n").replace('\r', "\n");
    let trimmed_lines: Vec<&str> = normalized.lines().map(str::trim_end).collect();
    let joined = trimmed_lines.join("\n");
    joined
        .trim()
        .trim_end_matches(';')
        .trim_end()
        .to_string()
}

/// Compares non-table DDL objects (views, functions, procedures, triggers) between endpoints.
pub fn diff_ddl_objects(
    source: &[DdlObjectInput],
    target: &[DdlObjectInput],
    source_engine: EngineKind,
    target_engine: EngineKind,
) -> Vec<DdlObjectDiff> {
    let case_sensitive = is_case_sensitive(source_engine, target_engine);
    let cross_engine = !engines_schema_sync_compatible(source_engine, target_engine);
    let mut matched_targets = vec![false; target.len()];
    let mut out = Vec::new();

    for src in source {
        let src_key = ident_key(case_sensitive, &src.name);
        let matched_idx = target.iter().enumerate().position(|(i, tgt)| {
            !matched_targets[i]
                && tgt.kind == src.kind
                && ident_key(case_sensitive, &tgt.name) == src_key
        });

        if let Some(t_idx) = matched_idx {
            matched_targets[t_idx] = true;
            let tgt = &target[t_idx];
            let status = match (&src.ddl, &tgt.ddl) {
                (Some(s), Some(t)) if normalize_ddl(s) == normalize_ddl(t) => DiffStatus::Identical,
                (None, None) => DiffStatus::Identical,
                _ => DiffStatus::Different,
            };
            let unsupported_reason = if status == DiffStatus::Identical {
                None
            } else if cross_engine {
                Some("Cross-engine DDL sync is read-only".to_string())
            } else if src.ddl.is_none() {
                Some("Object definition is hidden or unavailable on Source".to_string())
            } else {
                None
            };
            let checked = status == DiffStatus::Different && unsupported_reason.is_none();
            out.push(DdlObjectDiff {
                kind: src.kind,
                name: src.name.clone(),
                schema: tgt.schema.clone().or_else(|| src.schema.clone()),
                table: tgt.table.clone().or_else(|| src.table.clone()),
                status,
                source_ddl: src.ddl.clone(),
                target_ddl: tgt.ddl.clone(),
                destructive: false,
                unsupported_reason,
                checked,
            });
        } else {
            let unsupported_reason = if cross_engine {
                Some("Cross-engine DDL sync is read-only".to_string())
            } else if src.ddl.is_none() {
                Some("Object definition is hidden or unavailable on Source".to_string())
            } else {
                None
            };
            let checked = unsupported_reason.is_none();
            out.push(DdlObjectDiff {
                kind: src.kind,
                name: src.name.clone(),
                schema: src.schema.clone(),
                table: src.table.clone(),
                status: DiffStatus::OnlySource,
                source_ddl: src.ddl.clone(),
                target_ddl: None,
                destructive: false,
                unsupported_reason,
                checked,
            });
        }
    }

    for (idx, tgt) in target.iter().enumerate() {
        if matched_targets[idx] {
            continue;
        }
        let unsupported_reason = cross_engine.then(|| "Cross-engine DDL sync is read-only".into());
        out.push(DdlObjectDiff {
            kind: tgt.kind,
            name: tgt.name.clone(),
            schema: tgt.schema.clone(),
            table: tgt.table.clone(),
            status: DiffStatus::OnlyTarget,
            source_ddl: None,
            target_ddl: tgt.ddl.clone(),
            destructive: true,
            unsupported_reason,
            checked: false,
        });
    }

    out.sort_by(|a, b| {
        a.kind
            .cmp(&b.kind)
            .then_with(|| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()))
            .then_with(|| a.name.cmp(&b.name))
    });
    out
}

/// Computes a line-level diff between `source` and `target` DDL strings for side-by-side display.
pub fn diff_ddl_lines(source: &str, target: &str) -> (Vec<DdlDiffLine>, Vec<DdlDiffLine>) {
    const MAX_LCS_LINES: usize = 600;
    let src: Vec<&str> = source.lines().collect();
    let tgt: Vec<&str> = target.lines().collect();

    if src.len() > MAX_LCS_LINES || tgt.len() > MAX_LCS_LINES {
        let s_out = src
            .iter()
            .enumerate()
            .map(|(i, line)| DdlDiffLine {
                kind: if tgt.get(i).copied() == Some(*line) {
                    DiffLineKind::Context
                } else {
                    DiffLineKind::Added
                },
                text: (*line).to_string(),
            })
            .collect();
        let t_out = tgt
            .iter()
            .enumerate()
            .map(|(i, line)| DdlDiffLine {
                kind: if src.get(i).copied() == Some(*line) {
                    DiffLineKind::Context
                } else {
                    DiffLineKind::Removed
                },
                text: (*line).to_string(),
            })
            .collect();
        return (s_out, t_out);
    }

    let n = src.len();
    let m = tgt.len();
    let mut dp = vec![vec![0u32; m + 1]; n + 1];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            dp[i][j] = if src[i] == tgt[j] {
                dp[i + 1][j + 1] + 1
            } else {
                dp[i + 1][j].max(dp[i][j + 1])
            };
        }
    }

    let mut s_out = Vec::with_capacity(n);
    let mut t_out = Vec::with_capacity(m);
    let (mut i, mut j) = (0, 0);
    while i < n && j < m {
        if src[i] == tgt[j] {
            s_out.push(DdlDiffLine {
                kind: DiffLineKind::Context,
                text: src[i].to_string(),
            });
            t_out.push(DdlDiffLine {
                kind: DiffLineKind::Context,
                text: tgt[j].to_string(),
            });
            i += 1;
            j += 1;
        } else if dp[i + 1][j] >= dp[i][j + 1] {
            s_out.push(DdlDiffLine {
                kind: DiffLineKind::Added,
                text: src[i].to_string(),
            });
            i += 1;
        } else {
            t_out.push(DdlDiffLine {
                kind: DiffLineKind::Removed,
                text: tgt[j].to_string(),
            });
            j += 1;
        }
    }
    while i < n {
        s_out.push(DdlDiffLine {
            kind: DiffLineKind::Added,
            text: src[i].to_string(),
        });
        i += 1;
    }
    while j < m {
        t_out.push(DdlDiffLine {
            kind: DiffLineKind::Removed,
            text: tgt[j].to_string(),
        });
        j += 1;
    }
    (s_out, t_out)
}

/// Normalizes a column SQL data type string per dialect to avoid false diffs across aliases.
pub fn normalize_type(engine: EngineKind, raw: &str) -> String {
    let cleaned = collapse_type_whitespace(raw);
    if cleaned.is_empty() {
        return cleaned;
    }
    match engine {
        EngineKind::Postgres => normalize_postgres_type(&cleaned),
        EngineKind::MySql | EngineKind::MariaDb => normalize_mysql_type(&cleaned),
        _ => cleaned,
    }
}

fn collapse_type_whitespace(raw: &str) -> String {
    let mut collapsed = String::with_capacity(raw.len());
    let mut prev_space = false;
    for ch in raw.trim().chars() {
        if ch.is_whitespace() {
            if !prev_space {
                collapsed.push(' ');
                prev_space = true;
            }
        } else {
            collapsed.push(ch.to_ascii_lowercase());
            prev_space = false;
        }
    }
    let mut out = String::with_capacity(collapsed.len());
    let chars: Vec<char> = collapsed.chars().collect();
    for (i, &ch) in chars.iter().enumerate() {
        let prev = i.checked_sub(1).and_then(|j| chars.get(j)).copied();
        let next = chars.get(i + 1).copied();
        if ch == ' ' {
            let drop_for_paren = matches!(next, Some('(' | ')' | ',' | '['))
                || matches!(prev, Some('(' | ','));
            if drop_for_paren {
                continue;
            }
        }
        out.push(ch);
    }
    out
}

fn split_type_args(s: &str) -> (&str, Option<&str>) {
    if let Some(open) = s.find('(')
        && s.ends_with(')')
    {
        return (&s[..open], Some(&s[open..]));
    }
    (s, None)
}

fn normalize_postgres_type(cleaned: &str) -> String {
    let mut base = cleaned;
    let mut array_suffix = String::new();
    while let Some(stripped) = base.strip_suffix("[]") {
        array_suffix.push_str("[]");
        base = stripped.trim_end();
    }

    let mapped = if let Some(rest) = base.strip_prefix("timestamptz") {
        let args = rest.trim();
        if args.is_empty() {
            "timestamp with time zone".to_string()
        } else {
            format!("timestamp{args} with time zone")
        }
    } else if let Some(prefix) = base.strip_suffix(" without time zone") {
        prefix.trim().to_string()
    } else if let Some(rest) = base.strip_prefix("timetz") {
        let args = rest.trim();
        if args.is_empty() {
            "time with time zone".to_string()
        } else {
            format!("time{args} with time zone")
        }
    } else {
        let (head, args) = split_type_args(base);
        let canonical_head = match head {
            "int2" => "smallint",
            "int4" | "int" => "integer",
            "int8" => "bigint",
            "serial2" => "smallserial",
            "serial4" => "serial",
            "serial8" => "bigserial",
            "bool" => "boolean",
            "float4" => "real",
            "float8" => "double precision",
            "character varying" => "varchar",
            "character" => "char",
            "decimal" => "numeric",
            other => other,
        };
        match args {
            Some(a) => format!("{canonical_head}{a}"),
            None => canonical_head.to_string(),
        }
    };

    format!("{mapped}{array_suffix}")
}

fn normalize_mysql_type(cleaned: &str) -> String {
    let mut parts: Vec<&str> = cleaned.split(' ').collect();
    let mut modifiers: Vec<&str> = Vec::new();
    while let Some(&last) = parts.last() {
        if matches!(last, "unsigned" | "zerofill" | "signed") && parts.len() > 1 {
            modifiers.push(parts.pop().expect("checked non-empty"));
        } else {
            break;
        }
    }
    modifiers.reverse();

    let base_joined = parts.join(" ");
    let normalized_base = if base_joined == "tinyint(1)" && modifiers.is_empty() {
        "boolean".to_string()
    } else if base_joined == "double precision" || base_joined == "real" {
        "double".to_string()
    } else {
        let (head, args) = split_type_args(&base_joined);
        match head {
            "bool" | "boolean" => "boolean".to_string(),
            "tinyint" if args != Some("(1)") => "tinyint".to_string(),
            "smallint" | "mediumint" | "bigint" => head.to_string(),
            "int" | "integer" => "int".to_string(),
            "dec" | "numeric" | "fixed" => match args {
                Some(a) => format!("decimal{a}"),
                None => "decimal".to_string(),
            },
            "character varying" => match args {
                Some(a) => format!("varchar{a}"),
                None => "varchar".to_string(),
            },
            "character" => match args {
                Some(a) => format!("char{a}"),
                None => "char".to_string(),
            },
            _ => base_joined,
        }
    };

    if modifiers.is_empty() {
        normalized_base
    } else {
        format!("{normalized_base} {}", modifiers.join(" "))
    }
}

fn normalize_default(raw: Option<&str>) -> Option<String> {
    let mut s = raw?.trim();
    if s.is_empty() {
        return None;
    }
    loop {
        if has_wrapping_parens(s) {
            s = s[1..s.len() - 1].trim();
        } else {
            break;
        }
    }
    if s.is_empty() {
        return None;
    }
    if s.eq_ignore_ascii_case("null") {
        Some("null".to_string())
    } else if s.eq_ignore_ascii_case("true") {
        Some("true".to_string())
    } else if s.eq_ignore_ascii_case("false") {
        Some("false".to_string())
    } else if s.eq_ignore_ascii_case("current_timestamp")
        || s.eq_ignore_ascii_case("current_timestamp()")
    {
        Some("current_timestamp".to_string())
    } else {
        Some(s.to_string())
    }
}

fn has_wrapping_parens(s: &str) -> bool {
    if !s.starts_with('(') || !s.ends_with(')') || s.len() < 2 {
        return false;
    }
    let mut depth = 0usize;
    let mut in_single_quote = false;
    let mut prev_backslash = false;
    let bytes = s.as_bytes();
    for (idx, &b) in bytes.iter().enumerate() {
        if in_single_quote {
            if prev_backslash {
                prev_backslash = false;
            } else if b == b'\\' {
                prev_backslash = true;
            } else if b == b'\'' {
                if bytes.get(idx + 1) == Some(&b'\'') {
                    prev_backslash = true;
                } else {
                    in_single_quote = false;
                }
            }
            continue;
        }
        match b {
            b'\'' => in_single_quote = true,
            b'(' => depth += 1,
            b')' => {
                depth = depth.saturating_sub(1);
                if depth == 0 && idx + 1 < bytes.len() {
                    return false;
                }
            }
            _ => {}
        }
    }
    depth == 0
}

fn normalize_on_update(raw: Option<&str>) -> Option<String> {
    let trimmed = raw.map(str::trim).filter(|s| !s.is_empty())?;
    let stripped = if trimmed.len() >= 10 && trimmed[..10].eq_ignore_ascii_case("on update ") {
        trimmed[10..].trim()
    } else {
        trimmed
    };
    if stripped.is_empty() {
        return None;
    }
    let lower = stripped.to_ascii_lowercase();
    if lower == "current_timestamp()" {
        Some("current_timestamp".to_string())
    } else {
        Some(lower)
    }
}

fn is_case_sensitive(source_engine: EngineKind, target_engine: EngineKind) -> bool {
    source_engine == EngineKind::Postgres && target_engine == EngineKind::Postgres
}

fn ident_key(case_sensitive: bool, ident: &str) -> String {
    let trimmed = ident.trim();
    if case_sensitive {
        trimmed.to_string()
    } else {
        trimmed.to_ascii_lowercase()
    }
}

fn filter_tables_in_scope<'a>(
    objects: &'a [ObjectSchema],
    schema_filter: Option<&str>,
) -> Vec<&'a ObjectSchema> {
    objects
        .iter()
        .filter(|obj| obj.kind.eq_ignore_ascii_case("table"))
        .filter(|obj| match schema_filter {
            Some(expected) => obj.schema.as_deref() == Some(expected),
            None => true,
        })
        .collect()
}

/// Compares table schemas from `source_objects` and `target_objects`, filtered to `kind == "table"`
/// and optional active schema names.
pub fn diff_schemas(
    source_engine: EngineKind,
    target_engine: EngineKind,
    source_objects: &[ObjectSchema],
    target_objects: &[ObjectSchema],
    source_schema: Option<&str>,
    target_schema: Option<&str>,
) -> SchemaDiff {
    let case_sensitive = is_case_sensitive(source_engine, target_engine);
    let src_tables = filter_tables_in_scope(source_objects, source_schema);
    let tgt_tables = filter_tables_in_scope(target_objects, target_schema);

    let mut matched_targets = vec![false; tgt_tables.len()];
    let mut tables = Vec::new();

    for &src in &src_tables {
        let src_key = ident_key(case_sensitive, &src.name);
        let matched_idx = tgt_tables
            .iter()
            .enumerate()
            .position(|(idx, tgt)| !matched_targets[idx] && ident_key(case_sensitive, &tgt.name) == src_key);

        if let Some(t_idx) = matched_idx {
            matched_targets[t_idx] = true;
            let tgt = tgt_tables[t_idx];
            tables.push(diff_matching_table(
                source_engine,
                target_engine,
                source_schema,
                target_schema,
                case_sensitive,
                src,
                tgt,
            ));
        } else {
            let unsupported_reason = if src.columns.iter().any(|c| c.is_generated) {
                Some(
                    "Table contains generated column(s) whose expression is unavailable in schema metadata"
                        .to_string(),
                )
            } else {
                None
            };
            let checked = unsupported_reason.is_none();
            tables.push(TableSchemaDiff {
                table_name: src.name.clone(),
                source: Some(src.clone()),
                target: None,
                status: DiffStatus::OnlySource,
                unsupported_reason,
                checked,
                items: Vec::new(),
            });
        }
    }

    for (idx, &tgt) in tgt_tables.iter().enumerate() {
        if matched_targets[idx] {
            continue;
        }
        tables.push(TableSchemaDiff {
            table_name: tgt.name.clone(),
            source: None,
            target: Some(tgt.clone()),
            status: DiffStatus::OnlyTarget,
            unsupported_reason: None,
            checked: false,
            items: Vec::new(),
        });
    }

    tables.sort_by(|a, b| {
        a.table_name
            .to_ascii_lowercase()
            .cmp(&b.table_name.to_ascii_lowercase())
            .then_with(|| a.table_name.cmp(&b.table_name))
    });

    SchemaDiff {
        source_engine,
        target_engine,
        source_schema: source_schema.map(str::to_string),
        target_schema: target_schema.map(str::to_string),
        tables,
        objects: Vec::new(),
    }
}

fn diff_matching_table(
    source_engine: EngineKind,
    target_engine: EngineKind,
    source_schema: Option<&str>,
    target_schema: Option<&str>,
    case_sensitive: bool,
    src: &ObjectSchema,
    tgt: &ObjectSchema,
) -> TableSchemaDiff {
    let mut items = Vec::new();
    diff_columns(source_engine, target_engine, case_sensitive, src, tgt, &mut items);
    diff_indexes(source_engine, target_engine, case_sensitive, src, tgt, &mut items);
    diff_foreign_keys(
        source_engine,
        target_engine,
        source_schema,
        target_schema,
        case_sensitive,
        src,
        tgt,
        &mut items,
    );

    let status = if items.is_empty() {
        DiffStatus::Identical
    } else {
        DiffStatus::Different
    };
    let checked = items.iter().any(|item| item.checked);

    TableSchemaDiff {
        table_name: src.name.clone(),
        source: Some(src.clone()),
        target: Some(tgt.clone()),
        status,
        unsupported_reason: None,
        checked,
        items,
    }
}

fn format_column_desc(col: &ColumnInfo) -> String {
    let mut parts = vec![
        col.data_type.trim().to_string(),
        if col.nullable { "NULL" } else { "NOT NULL" }.to_string(),
    ];
    if col.is_primary_key {
        parts.push("PK".to_string());
    }
    if col.is_auto_generated {
        parts.push("AUTO".to_string());
    }
    if col.is_generated {
        parts.push("GENERATED".to_string());
    }
    if let Some(def) = col.default_value.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        parts.push(format!("DEFAULT {def}"));
    }
    if let Some(on_upd) = col
        .on_update_expr
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        parts.push(format!("ON UPDATE {on_upd}"));
    }
    parts.join(" ")
}

fn diff_columns(
    source_engine: EngineKind,
    target_engine: EngineKind,
    case_sensitive: bool,
    src_table: &ObjectSchema,
    tgt_table: &ObjectSchema,
    items: &mut Vec<SchemaDiffItem>,
) {
    let mut matched_tgt = vec![false; tgt_table.columns.len()];

    for src in &src_table.columns {
        let key = ident_key(case_sensitive, &src.name);
        let tgt_idx = tgt_table
            .columns
            .iter()
            .enumerate()
            .position(|(idx, t)| !matched_tgt[idx] && ident_key(case_sensitive, &t.name) == key);

        if let Some(idx) = tgt_idx {
            matched_tgt[idx] = true;
            let tgt = &tgt_table.columns[idx];
            if let Some(item) = diff_column_pair(source_engine, target_engine, &key, src, tgt) {
                items.push(item);
            }
        } else {
            let unsupported_reason = if src.is_generated {
                Some("Generated column expression is unavailable in schema metadata".to_string())
            } else if src.is_primary_key || src.is_auto_generated {
                Some(
                    "Adding a primary-key or auto-generated column to an existing table is not supported"
                        .to_string(),
                )
            } else if target_engine == EngineKind::Sqlite
                && !src.nullable
                && src
                    .default_value
                    .as_deref()
                    .is_none_or(|d| d.trim().is_empty())
            {
                Some("SQLite ADD COLUMN with NOT NULL requires a DEFAULT value".to_string())
            } else {
                None
            };
            let checked = unsupported_reason.is_none();
            items.push(SchemaDiffItem {
                id: format!("col:{key}"),
                kind: SchemaItemKind::Column,
                status: DiffStatus::OnlySource,
                name: src.name.clone(),
                source_desc: format_column_desc(src),
                target_desc: String::new(),
                payload: SchemaItemPayload::Column {
                    source: Some(src.clone()),
                    target: None,
                },
                destructive: false,
                unsupported_reason,
                checked,
            });
        }
    }

    for (idx, tgt) in tgt_table.columns.iter().enumerate() {
        if matched_tgt[idx] {
            continue;
        }
        let key = ident_key(case_sensitive, &tgt.name);
        items.push(SchemaDiffItem {
            id: format!("col:{key}"),
            kind: SchemaItemKind::Column,
            status: DiffStatus::OnlyTarget,
            name: tgt.name.clone(),
            source_desc: String::new(),
            target_desc: format_column_desc(tgt),
            payload: SchemaItemPayload::Column {
                source: None,
                target: Some(tgt.clone()),
            },
            destructive: true,
            unsupported_reason: None,
            checked: false,
        });
    }
}

fn diff_column_pair(
    source_engine: EngineKind,
    target_engine: EngineKind,
    key: &str,
    src: &ColumnInfo,
    tgt: &ColumnInfo,
) -> Option<SchemaDiffItem> {
    let type_changed =
        normalize_type(source_engine, &src.data_type) != normalize_type(target_engine, &tgt.data_type);
    let nullable_changed = src.nullable != tgt.nullable;
    let default_changed =
        normalize_default(src.default_value.as_deref()) != normalize_default(tgt.default_value.as_deref());
    let pk_changed = src.is_primary_key != tgt.is_primary_key;
    let auto_changed = src.is_auto_generated != tgt.is_auto_generated;
    let generated_changed = src.is_generated != tgt.is_generated;
    let on_update_changed =
        normalize_on_update(src.on_update_expr.as_deref()) != normalize_on_update(tgt.on_update_expr.as_deref());

    if !(type_changed
        || nullable_changed
        || default_changed
        || pk_changed
        || auto_changed
        || generated_changed
        || on_update_changed)
    {
        return None;
    }

    let unsupported_reason = if src.is_generated || tgt.is_generated {
        Some("Generated columns cannot be altered (generation expression unavailable)".to_string())
    } else if target_engine == EngineKind::Sqlite {
        Some("SQLite does not support ALTER COLUMN on existing tables".to_string())
    } else if pk_changed {
        Some("Primary key membership changes on existing tables require manual SQL migration".to_string())
    } else if auto_changed {
        Some("Auto-increment / identity changes on existing tables require manual SQL migration".to_string())
    } else if on_update_changed && !type_changed && !nullable_changed && !default_changed {
        Some("Standalone MySQL ON UPDATE expression changes require manual SQL migration".to_string())
    } else {
        None
    };

    let checked = unsupported_reason.is_none();
    Some(SchemaDiffItem {
        id: format!("col:{key}"),
        kind: SchemaItemKind::Column,
        status: DiffStatus::Different,
        name: src.name.clone(),
        source_desc: format_column_desc(src),
        target_desc: format_column_desc(tgt),
        payload: SchemaItemPayload::Column {
            source: Some(src.clone()),
            target: Some(tgt.clone()),
        },
        destructive: false,
        unsupported_reason,
        checked,
    })
}

fn is_immutable_index(engine: EngineKind, idx: &IndexInfo) -> bool {
    idx.is_immutable
        || (engine == EngineKind::Sqlite
            && idx
                .name
                .as_bytes()
                .get(..17)
                .is_some_and(|b| b.eq_ignore_ascii_case(b"sqlite_autoindex_")))
}

fn index_signature(case_sensitive: bool, idx: &IndexInfo) -> (Vec<String>, bool) {
    let cols = idx
        .columns
        .iter()
        .map(|c| ident_key(case_sensitive, c))
        .collect();
    (cols, idx.is_unique)
}

fn format_index_desc(idx: &IndexInfo) -> String {
    let kind = if idx.is_unique { "UNIQUE" } else { "INDEX" };
    let imm = if idx.is_immutable { " [IMMUTABLE]" } else { "" };
    format!("{kind} ({}){imm}", idx.columns.join(", "))
}

fn diff_indexes(
    source_engine: EngineKind,
    target_engine: EngineKind,
    case_sensitive: bool,
    src_table: &ObjectSchema,
    tgt_table: &ObjectSchema,
    items: &mut Vec<SchemaDiffItem>,
) {
    let src_idxs: Vec<&IndexInfo> = src_table.indexes.iter().filter(|i| !i.is_primary).collect();
    let tgt_idxs: Vec<&IndexInfo> = tgt_table.indexes.iter().filter(|i| !i.is_primary).collect();

    let mut matched_src = vec![false; src_idxs.len()];
    let mut matched_tgt = vec![false; tgt_idxs.len()];

    // Pass 1: Structural signature match (ignoring name and is_immutable).
    for (s_i, &src) in src_idxs.iter().enumerate() {
        let s_sig = index_signature(case_sensitive, src);
        let s_name = ident_key(case_sensitive, &src.name);
        let exact_name_match = tgt_idxs.iter().enumerate().position(|(t_i, &tgt)| {
            !matched_tgt[t_i]
                && index_signature(case_sensitive, tgt) == s_sig
                && ident_key(case_sensitive, &tgt.name) == s_name
        });
        let sig_match = exact_name_match.or_else(|| {
            tgt_idxs.iter().enumerate().position(|(t_i, &tgt)| {
                !matched_tgt[t_i] && index_signature(case_sensitive, tgt) == s_sig
            })
        });
        if let Some(t_i) = sig_match {
            matched_src[s_i] = true;
            matched_tgt[t_i] = true;
        }
    }

    // Pass 2: Remaining unmatched indexes sharing a name -> Different.
    let mut seq = 0usize;
    let mut push_index_item = |status: DiffStatus,
                               src: Option<&IndexInfo>,
                               tgt: Option<&IndexInfo>| {
        let name = src
            .or(tgt)
            .map(|i| i.name.clone())
            .unwrap_or_default();
        let destructive = matches!(status, DiffStatus::OnlyTarget | DiffStatus::Different);
        let immutable = src.is_some_and(|i| is_immutable_index(source_engine, i))
            || tgt.is_some_and(|i| is_immutable_index(target_engine, i));
        let unsupported_reason = if immutable {
            Some("Immutable or engine-managed index cannot be modified automatically".to_string())
        } else {
            None
        };
        let checked = !destructive && unsupported_reason.is_none();
        let id = format!("idx:{seq}:{}", ident_key(case_sensitive, &name));
        seq += 1;
        items.push(SchemaDiffItem {
            id,
            kind: SchemaItemKind::Index,
            status,
            name,
            source_desc: src.map(format_index_desc).unwrap_or_default(),
            target_desc: tgt.map(format_index_desc).unwrap_or_default(),
            payload: SchemaItemPayload::Index {
                source: src.cloned(),
                target: tgt.cloned(),
            },
            destructive,
            unsupported_reason,
            checked,
        });
    };

    for (s_i, &src) in src_idxs.iter().enumerate() {
        if matched_src[s_i] {
            continue;
        }
        let s_name = ident_key(case_sensitive, &src.name);
        if let Some(t_i) = tgt_idxs.iter().enumerate().position(|(t_i, &tgt)| {
            !matched_tgt[t_i] && ident_key(case_sensitive, &tgt.name) == s_name
        }) {
            matched_src[s_i] = true;
            matched_tgt[t_i] = true;
            push_index_item(DiffStatus::Different, Some(src), Some(tgt_idxs[t_i]));
        } else {
            push_index_item(DiffStatus::OnlySource, Some(src), None);
        }
    }

    for (t_i, &tgt) in tgt_idxs.iter().enumerate() {
        if matched_tgt[t_i] {
            continue;
        }
        push_index_item(DiffStatus::OnlyTarget, None, Some(tgt));
    }
}

fn normalize_ref_table(
    case_sensitive: bool,
    table_schema: Option<&str>,
    active_schema: Option<&str>,
    referenced_table: &str,
) -> String {
    let trimmed = referenced_table.trim();
    let effective_schema = active_schema.or(table_schema);
    let stripped = if let Some(schema) = effective_schema
        && let Some((prefix, rest)) = trimmed.split_once('.')
    {
        let same_schema = if case_sensitive {
            prefix.trim() == schema.trim()
        } else {
            prefix.trim().eq_ignore_ascii_case(schema.trim())
        };
        if same_schema { rest } else { trimmed }
    } else {
        trimmed
    };
    ident_key(case_sensitive, stripped)
}

fn fk_signature(
    case_sensitive: bool,
    table_schema: Option<&str>,
    active_schema: Option<&str>,
    fk: &ForeignKeyInfo,
) -> (Vec<String>, String, Vec<String>) {
    let cols = fk
        .columns
        .iter()
        .map(|c| ident_key(case_sensitive, c))
        .collect();
    let ref_tbl = normalize_ref_table(
        case_sensitive,
        table_schema,
        active_schema,
        &fk.referenced_table,
    );
    let ref_cols = fk
        .referenced_columns
        .iter()
        .map(|c| ident_key(case_sensitive, c))
        .collect();
    (cols, ref_tbl, ref_cols)
}

fn fk_actions_equal(a: &ForeignKeyInfo, b: &ForeignKeyInfo) -> bool {
    FkAction::from_sql(a.on_delete.as_deref()) == FkAction::from_sql(b.on_delete.as_deref())
        && FkAction::from_sql(a.on_update.as_deref()) == FkAction::from_sql(b.on_update.as_deref())
}

fn fk_display_name(primary: Option<&ForeignKeyInfo>, fallback: Option<&ForeignKeyInfo>) -> String {
    let fk = primary.or(fallback);
    if let Some(name) = fk
        .and_then(|f| f.name.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return name.to_string();
    }
    let Some(f) = fk else {
        return String::new();
    };
    format!(
        "fk({}) -> {}({})",
        f.columns.join(", "),
        f.referenced_table.trim(),
        f.referenced_columns.join(", ")
    )
}

fn format_fk_desc(fk: &ForeignKeyInfo) -> String {
    let on_del = FkAction::from_sql(fk.on_delete.as_deref());
    let on_upd = FkAction::from_sql(fk.on_update.as_deref());
    format!(
        "({}) -> {}({}) ON DELETE {} ON UPDATE {}",
        fk.columns.join(", "),
        fk.referenced_table.trim(),
        fk.referenced_columns.join(", "),
        on_del.as_sql(),
        on_upd.as_sql()
    )
}

#[allow(clippy::too_many_arguments)]
fn diff_foreign_keys(
    _source_engine: EngineKind,
    target_engine: EngineKind,
    source_schema: Option<&str>,
    target_schema: Option<&str>,
    case_sensitive: bool,
    src_table: &ObjectSchema,
    tgt_table: &ObjectSchema,
    items: &mut Vec<SchemaDiffItem>,
) {
    let src_fks = &src_table.foreign_keys;
    let tgt_fks = &tgt_table.foreign_keys;

    let mut matched_src = vec![false; src_fks.len()];
    let mut matched_tgt = vec![false; tgt_fks.len()];
    let mut paired_diffs: Vec<(usize, usize)> = Vec::new();

    // Pass 1: Structural signature matching.
    for (s_i, src) in src_fks.iter().enumerate() {
        let s_sig = fk_signature(
            case_sensitive,
            src_table.schema.as_deref(),
            source_schema,
            src,
        );
        let s_name = src
            .name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|n| ident_key(case_sensitive, n));

        let exact_name_match = s_name.as_ref().and_then(|sn| {
            tgt_fks.iter().enumerate().position(|(t_i, tgt)| {
                !matched_tgt[t_i]
                    && fk_signature(
                        case_sensitive,
                        tgt_table.schema.as_deref(),
                        target_schema,
                        tgt,
                    ) == s_sig
                    && tgt
                        .name
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .is_some_and(|tn| ident_key(case_sensitive, tn) == *sn)
            })
        });
        let sig_match = exact_name_match.or_else(|| {
            tgt_fks.iter().enumerate().position(|(t_i, tgt)| {
                !matched_tgt[t_i]
                    && fk_signature(
                        case_sensitive,
                        tgt_table.schema.as_deref(),
                        target_schema,
                        tgt,
                    ) == s_sig
            })
        });

        if let Some(t_i) = sig_match {
            matched_src[s_i] = true;
            matched_tgt[t_i] = true;
            if !fk_actions_equal(src, &tgt_fks[t_i]) {
                paired_diffs.push((s_i, t_i));
            }
        }
    }

    // Pass 2: Pair remaining unmatched FKs that share an explicit name.
    let mut seq = 0usize;
    let mut push_fk_item = |status: DiffStatus,
                            src: Option<&ForeignKeyInfo>,
                            tgt: Option<&ForeignKeyInfo>| {
        let name = fk_display_name(src, tgt);
        let destructive = matches!(status, DiffStatus::OnlyTarget | DiffStatus::Different);
        let unsupported_reason = if target_engine == EngineKind::Sqlite {
            Some(
                "SQLite does not support adding or dropping foreign keys on existing tables"
                    .to_string(),
            )
        } else {
            None
        };
        let checked = !destructive && unsupported_reason.is_none();
        let id = format!("fk:{seq}:{}", ident_key(case_sensitive, &name));
        seq += 1;
        items.push(SchemaDiffItem {
            id,
            kind: SchemaItemKind::ForeignKey,
            status,
            name,
            source_desc: src.map(format_fk_desc).unwrap_or_default(),
            target_desc: tgt.map(format_fk_desc).unwrap_or_default(),
            payload: SchemaItemPayload::ForeignKey {
                source: src.cloned(),
                target: tgt.cloned(),
            },
            destructive,
            unsupported_reason,
            checked,
        });
    };

    for (s_i, t_i) in paired_diffs {
        push_fk_item(DiffStatus::Different, Some(&src_fks[s_i]), Some(&tgt_fks[t_i]));
    }

    for (s_i, src) in src_fks.iter().enumerate() {
        if matched_src[s_i] {
            continue;
        }
        let s_name = src
            .name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|n| ident_key(case_sensitive, n));
        let name_match = s_name.and_then(|sn| {
            tgt_fks.iter().enumerate().position(|(t_i, tgt)| {
                !matched_tgt[t_i]
                    && tgt
                        .name
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .is_some_and(|tn| ident_key(case_sensitive, tn) == sn)
            })
        });
        if let Some(t_i) = name_match {
            matched_src[s_i] = true;
            matched_tgt[t_i] = true;
            push_fk_item(DiffStatus::Different, Some(src), Some(&tgt_fks[t_i]));
        } else {
            push_fk_item(DiffStatus::OnlySource, Some(src), None);
        }
    }

    for (t_i, tgt) in tgt_fks.iter().enumerate() {
        if matched_tgt[t_i] {
            continue;
        }
        push_fk_item(DiffStatus::OnlyTarget, None, Some(tgt));
    }
}

#[cfg(test)]
mod tests {
    use manta_core::connection::{AccessMode, EnvTag};

    use super::*;
    use crate::compare::{
        CompareMode, EndpointSpec, SyncCapability, engines_schema_sync_compatible, sync_capability,
    };

    fn col(name: &str, data_type: &str) -> ColumnInfo {
        ColumnInfo {
            name: name.to_string(),
            data_type: data_type.to_string(),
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

    fn table(name: &str, cols: Vec<ColumnInfo>) -> ObjectSchema {
        ObjectSchema {
            name: name.to_string(),
            schema: None,
            kind: "table".to_string(),
            columns: cols,
            indexes: Vec::new(),
            foreign_keys: Vec::new(),
        }
    }

    fn endpoint(engine: EngineKind, access_mode: AccessMode) -> EndpointSpec {
        EndpointSpec {
            connection_id: "c1".to_string(),
            connection_name: "conn".to_string(),
            engine,
            env_tag: EnvTag::Local,
            access_mode,
            database: "db".to_string(),
            schema: None,
        }
    }

    #[test]
    fn engine_compatibility_matrix() {
        assert!(engines_schema_sync_compatible(
            EngineKind::Postgres,
            EngineKind::Postgres
        ));
        assert!(engines_schema_sync_compatible(
            EngineKind::Sqlite,
            EngineKind::Sqlite
        ));
        assert!(engines_schema_sync_compatible(
            EngineKind::MySql,
            EngineKind::MariaDb
        ));
        assert!(engines_schema_sync_compatible(
            EngineKind::MariaDb,
            EngineKind::MySql
        ));
        assert!(engines_schema_sync_compatible(
            EngineKind::MySql,
            EngineKind::MySql
        ));
        assert!(engines_schema_sync_compatible(
            EngineKind::MariaDb,
            EngineKind::MariaDb
        ));

        assert!(!engines_schema_sync_compatible(
            EngineKind::Postgres,
            EngineKind::MySql
        ));
        assert!(!engines_schema_sync_compatible(
            EngineKind::Postgres,
            EngineKind::Sqlite
        ));
        assert!(!engines_schema_sync_compatible(
            EngineKind::MySql,
            EngineKind::Sqlite
        ));

        let pg_rw = endpoint(EngineKind::Postgres, AccessMode::ApprovalRequired);
        let my_rw = endpoint(EngineKind::MySql, AccessMode::AutoApprove);
        let pg_ro = endpoint(EngineKind::Postgres, AccessMode::ReadOnly);

        assert_eq!(
            sync_capability(CompareMode::Schema, &pg_rw, &pg_rw),
            SyncCapability::Full
        );
        assert_eq!(
            sync_capability(CompareMode::Schema, &pg_rw, &my_rw),
            SyncCapability::CrossEngineReadOnly
        );
        assert_eq!(
            sync_capability(CompareMode::Rows, &pg_rw, &my_rw),
            SyncCapability::Full
        );
        assert_eq!(
            sync_capability(CompareMode::Schema, &pg_rw, &pg_ro),
            SyncCapability::TargetReadOnly
        );
    }

    #[test]
    fn normalizes_dialect_type_aliases_without_false_diffs() {
        let pg_src = vec![table(
            "items",
            vec![
                col("a", "int4"),
                col("b", "bool"),
                col("c", "varchar(64)"),
                col("d", "timestamptz"),
                col("e", "DECIMAL(10, 2)"),
            ],
        )];
        let pg_tgt = vec![table(
            "items",
            vec![
                col("a", "integer"),
                col("b", "boolean"),
                col("c", "character varying(64)"),
                col("d", "timestamp with time zone"),
                col("e", "NUMERIC(10,2)"),
            ],
        )];
        let pg_diff = diff_schemas(
            EngineKind::Postgres,
            EngineKind::Postgres,
            &pg_src,
            &pg_tgt,
            None,
            None,
        );
        assert_eq!(pg_diff.tables.len(), 1);
        assert_eq!(pg_diff.tables[0].status, DiffStatus::Identical);
        assert!(pg_diff.tables[0].items.is_empty());

        let my_src = vec![table("items", vec![col("a", "int(11)")])];
        let my_tgt = vec![table("items", vec![col("a", "int")])];
        let my_diff = diff_schemas(
            EngineKind::MySql,
            EngineKind::MariaDb,
            &my_src,
            &my_tgt,
            None,
            None,
        );
        assert_eq!(my_diff.tables.len(), 1);
        assert_eq!(my_diff.tables[0].status, DiffStatus::Identical);
        assert!(my_diff.tables[0].items.is_empty());
    }

    #[test]
    fn added_primary_key_or_auto_generated_column_is_unsupported_and_unchecked() {
        let mut pk_col = col("new_id", "integer");
        pk_col.is_primary_key = true;
        pk_col.nullable = false;
        let mut auto_col = col("seq", "integer");
        auto_col.is_auto_generated = true;
        let src = vec![table(
            "items",
            vec![col("a", "integer"), pk_col, auto_col, col("note", "text")],
        )];
        let tgt = vec![table("items", vec![col("a", "integer")])];
        for engine in [EngineKind::Postgres, EngineKind::MySql, EngineKind::Sqlite] {
            let diff = diff_schemas(engine, engine, &src, &tgt, None, None);
            let items = &diff.tables[0].items;
            let find = |name: &str| items.iter().find(|i| i.name == name).unwrap();
            for name in ["new_id", "seq"] {
                let item = find(name);
                assert_eq!(item.status, DiffStatus::OnlySource);
                assert!(item.unsupported_reason.is_some(), "{engine:?} {name}");
                assert!(!item.checked, "{engine:?} {name}");
            }
            let note = find("note");
            assert!(note.unsupported_reason.is_none());
            assert!(note.checked);
        }
    }

    #[test]
    fn structural_index_and_fk_matching_ignores_auto_generated_names_and_marks_different_destructive()
    {
        // MySQL FKs with different auto-generated names but identical structure -> Identical.
        let mut src_orders = table("orders", vec![col("id", "int"), col("user_id", "int")]);
        src_orders.indexes.push(IndexInfo {
            name: "idx_orders_user_id".to_string(),
            columns: vec!["user_id".to_string()],
            is_unique: false,
            is_primary: false,
            constraint_name: None,
            is_immutable: false,
        });
        src_orders.foreign_keys.push(ForeignKeyInfo {
            name: Some("orders_ibfk_1".to_string()),
            columns: vec!["user_id".to_string()],
            referenced_table: "users".to_string(),
            referenced_columns: vec!["id".to_string()],
            referenced_database: None,
            on_delete: Some("NO ACTION".to_string()),
            on_update: None,
        });

        let mut tgt_orders = table("orders", vec![col("id", "int"), col("user_id", "int")]);
        tgt_orders.indexes.push(IndexInfo {
            name: "user_id_idx".to_string(),
            columns: vec!["user_id".to_string()],
            is_unique: false,
            is_primary: false,
            constraint_name: None,
            is_immutable: false,
        });
        tgt_orders.foreign_keys.push(ForeignKeyInfo {
            name: Some("fk_orders_user".to_string()),
            columns: vec!["user_id".to_string()],
            referenced_table: "users".to_string(),
            referenced_columns: vec!["id".to_string()],
            referenced_database: None,
            on_delete: None,
            on_update: Some("NO ACTION".to_string()),
        });

        let identical_diff = diff_schemas(
            EngineKind::MySql,
            EngineKind::MySql,
            &[src_orders.clone()],
            &[tgt_orders.clone()],
            None,
            None,
        );
        assert_eq!(identical_diff.tables[0].status, DiffStatus::Identical);

        // Different ON DELETE action on matching FK -> Different, destructive == true, checked == false.
        let mut src_cascade = src_orders.clone();
        src_cascade.foreign_keys[0].on_delete = Some("CASCADE".to_string());
        let fk_diff = diff_schemas(
            EngineKind::MySql,
            EngineKind::MySql,
            &[src_cascade],
            &[tgt_orders],
            None,
            None,
        );
        assert_eq!(fk_diff.tables[0].status, DiffStatus::Different);
        assert_eq!(fk_diff.tables[0].items.len(), 1);
        let fk_item = &fk_diff.tables[0].items[0];
        assert_eq!(fk_item.kind, SchemaItemKind::ForeignKey);
        assert_eq!(fk_item.status, DiffStatus::Different);
        assert!(fk_item.destructive);
        assert!(!fk_item.checked);

        // SQLite FKs with name == None match structurally.
        let mut sq_src = table("orders", vec![col("user_id", "INTEGER")]);
        sq_src.foreign_keys.push(ForeignKeyInfo {
            name: None,
            columns: vec!["user_id".to_string()],
            referenced_table: "users".to_string(),
            referenced_columns: vec!["id".to_string()],
            referenced_database: None,
            on_delete: Some("NO ACTION".to_string()),
            on_update: Some("NO ACTION".to_string()),
        });
        let sq_tgt = sq_src.clone();
        let sq_diff = diff_schemas(
            EngineKind::Sqlite,
            EngineKind::Sqlite,
            &[sq_src],
            &[sq_tgt],
            None,
            None,
        );
        assert_eq!(sq_diff.tables[0].status, DiffStatus::Identical);
    }

    #[test]
    fn destructive_defaults_unchecked_and_safe_selection_helpers() {
        let src_new_table = table("new_tbl", vec![col("id", "integer")]);
        let tgt_extra_table = table("legacy_tbl", vec![col("id", "integer")]);

        let mut src_mod = table("users", vec![col("id", "integer"), col("email", "text")]);
        src_mod.indexes.push(IndexInfo {
            name: "idx_users_email".to_string(),
            columns: vec!["email".to_string()],
            is_unique: true,
            is_primary: false,
            constraint_name: None,
            is_immutable: false,
        });
        src_mod.indexes.push(IndexInfo {
            name: "idx_same".to_string(),
            columns: vec!["id".to_string()],
            is_unique: false,
            is_primary: false,
            constraint_name: None,
            is_immutable: false,
        });
        src_mod.foreign_keys.push(ForeignKeyInfo {
            name: Some("fk_new".to_string()),
            columns: vec!["id".to_string()],
            referenced_table: "accounts".to_string(),
            referenced_columns: vec!["id".to_string()],
            referenced_database: None,
            on_delete: None,
            on_update: None,
        });

        let mut tgt_mod = table("users", vec![col("id", "integer"), col("old_col", "text")]);
        tgt_mod.indexes.push(IndexInfo {
            name: "idx_old".to_string(),
            columns: vec!["old_col".to_string()],
            is_unique: false,
            is_primary: false,
            constraint_name: None,
            is_immutable: false,
        });
        tgt_mod.indexes.push(IndexInfo {
            name: "idx_same".to_string(),
            columns: vec!["id".to_string()],
            is_unique: true,
            is_primary: false,
            constraint_name: None,
            is_immutable: false,
        });
        tgt_mod.foreign_keys.push(ForeignKeyInfo {
            name: Some("fk_old".to_string()),
            columns: vec!["old_col".to_string()],
            referenced_table: "legacy".to_string(),
            referenced_columns: vec!["id".to_string()],
            referenced_database: None,
            on_delete: None,
            on_update: None,
        });

        let mut diff = diff_schemas(
            EngineKind::Postgres,
            EngineKind::Postgres,
            &[src_new_table, src_mod],
            &[tgt_extra_table, tgt_mod],
            None,
            None,
        );

        let new_tbl = diff
            .tables
            .iter()
            .find(|t| t.table_name == "new_tbl")
            .unwrap();
        assert_eq!(new_tbl.status, DiffStatus::OnlySource);
        assert!(new_tbl.checked);

        let legacy_tbl = diff
            .tables
            .iter()
            .find(|t| t.table_name == "legacy_tbl")
            .unwrap();
        assert_eq!(legacy_tbl.status, DiffStatus::OnlyTarget);
        assert!(!legacy_tbl.checked);

        let users = diff
            .tables
            .iter()
            .find(|t| t.table_name == "users")
            .unwrap();
        assert_eq!(users.status, DiffStatus::Different);
        assert!(users.checked);

        let find_item = |kind: SchemaItemKind, name: &str| {
            users
                .items
                .iter()
                .find(|i| i.kind == kind && i.name == name)
                .unwrap()
        };
        assert!(find_item(SchemaItemKind::Column, "email").checked);
        assert!(!find_item(SchemaItemKind::Column, "old_col").checked);
        assert!(find_item(SchemaItemKind::Column, "old_col").destructive);
        assert!(find_item(SchemaItemKind::Index, "idx_users_email").checked);
        assert!(!find_item(SchemaItemKind::Index, "idx_old").checked);
        assert!(find_item(SchemaItemKind::Index, "idx_old").destructive);
        assert!(!find_item(SchemaItemKind::Index, "idx_same").checked);
        assert!(find_item(SchemaItemKind::Index, "idx_same").destructive);
        assert!(find_item(SchemaItemKind::ForeignKey, "fk_new").checked);
        assert!(!find_item(SchemaItemKind::ForeignKey, "fk_old").checked);
        assert!(find_item(SchemaItemKind::ForeignKey, "fk_old").destructive);

        let counts = diff.counts();
        assert_eq!(counts.only_source, 1);
        assert_eq!(counts.different, 1);
        assert_eq!(counts.only_target, 1);
        assert_eq!(counts.identical, 0);
        assert_eq!(counts.selected_tables, 2);
        assert_eq!(counts.selected_items, 3);

        diff.select_all();
        assert_eq!(diff.counts().selected_tables, 3);
        assert_eq!(diff.counts().selected_items, 7);

        diff.clear_selection();
        assert_eq!(diff.counts().selected_tables, 0);
        assert_eq!(diff.counts().selected_items, 0);

        diff.select_safe();
        assert_eq!(diff.counts().selected_tables, 2);
        assert_eq!(diff.counts().selected_items, 3);
    }

    #[test]
    fn flags_unsupported_schema_diffs_and_generated_tables() {
        // 1. OnlySource table containing is_generated == true column
        let mut gen_col = col("full_name", "text");
        gen_col.is_generated = true;
        let gen_table = table("people", vec![col("id", "integer"), gen_col]);

        // 2. View excluded
        let mut view_obj = table("active_users", vec![col("id", "integer")]);
        view_obj.kind = "view".to_string();

        // 3. Existing PG/MySQL column diffs: PK, auto-generated, is_generated, standalone on_update_expr
        let mut pk_src = col("a", "integer");
        pk_src.is_primary_key = true;
        let pk_tgt = col("a", "integer");

        let mut auto_src = col("b", "integer");
        auto_src.is_auto_generated = true;
        let auto_tgt = col("b", "integer");

        let mut gen_src = col("c", "integer");
        gen_src.is_generated = true;
        let gen_tgt = col("c", "integer");

        let mut onupd_src = col("updated_at", "timestamp");
        onupd_src.on_update_expr = Some("CURRENT_TIMESTAMP".to_string());
        let onupd_tgt = col("updated_at", "timestamp");

        let mut imm_idx_src = table("existing", vec![pk_src, auto_src, gen_src, onupd_src]);
        imm_idx_src.indexes.push(IndexInfo {
            name: "excl_idx".to_string(),
            columns: vec!["a".to_string()],
            is_unique: false,
            is_primary: false,
            constraint_name: None,
            is_immutable: true,
        });
        let imm_idx_tgt = table("existing", vec![pk_tgt, auto_tgt, gen_tgt, onupd_tgt]);

        let my_diff = diff_schemas(
            EngineKind::MySql,
            EngineKind::MySql,
            &[gen_table, view_obj, imm_idx_src],
            &[imm_idx_tgt],
            None,
            None,
        );
        // View excluded -> only 2 tables ("existing", "people")
        assert_eq!(my_diff.tables.len(), 2);
        assert!(my_diff.tables.iter().all(|t| t.table_name != "active_users"));

        let people = my_diff
            .tables
            .iter()
            .find(|t| t.table_name == "people")
            .unwrap();
        assert_eq!(people.status, DiffStatus::OnlySource);
        assert!(people.unsupported_reason.is_some());
        assert!(!people.checked);

        let existing = my_diff
            .tables
            .iter()
            .find(|t| t.table_name == "existing")
            .unwrap();
        assert_eq!(existing.status, DiffStatus::Different);
        assert!(!existing.checked);
        assert_eq!(existing.items.len(), 5);
        for item in &existing.items {
            assert!(
                item.unsupported_reason.is_some(),
                "expected unsupported for {:?}",
                item.name
            );
            assert!(!item.checked);
        }

        // 4. SQLite target gates: AlterColumn, AddColumn NOT NULL without DEFAULT, FKs
        let mut sq_nn_no_def = col("req_col", "TEXT");
        sq_nn_no_def.nullable = false;
        let mut sq_nn_with_def = col("ok_col", "TEXT");
        sq_nn_with_def.nullable = false;
        sq_nn_with_def.default_value = Some("''".to_string());

        let mut sq_src = table(
            "t1",
            vec![col("alter_me", "TEXT"), sq_nn_no_def, sq_nn_with_def],
        );
        sq_src.foreign_keys.push(ForeignKeyInfo {
            name: None,
            columns: vec!["alter_me".to_string()],
            referenced_table: "other".to_string(),
            referenced_columns: vec!["id".to_string()],
            referenced_database: None,
            on_delete: None,
            on_update: None,
        });
        let mut sq_tgt = table("t1", vec![col("alter_me", "INTEGER")]);
        sq_tgt.foreign_keys.push(ForeignKeyInfo {
            name: None,
            columns: vec!["old_fk".to_string()],
            referenced_table: "old_tbl".to_string(),
            referenced_columns: vec!["id".to_string()],
            referenced_database: None,
            on_delete: None,
            on_update: None,
        });

        let sq_diff = diff_schemas(
            EngineKind::Sqlite,
            EngineKind::Sqlite,
            &[sq_src],
            &[sq_tgt],
            None,
            None,
        );
        let t1 = &sq_diff.tables[0];
        let item_named = |n: &str| t1.items.iter().find(|i| i.name == n).unwrap();
        assert!(item_named("alter_me").unsupported_reason.is_some());
        assert!(!item_named("alter_me").checked);
        assert!(item_named("req_col").unsupported_reason.is_some());
        assert!(!item_named("req_col").checked);
        assert!(item_named("ok_col").unsupported_reason.is_none());
        assert!(item_named("ok_col").checked);

        let fk_items: Vec<_> = t1
            .items
            .iter()
            .filter(|i| i.kind == SchemaItemKind::ForeignKey)
            .collect();
        assert_eq!(fk_items.len(), 2);
        for fk in fk_items {
            assert!(fk.unsupported_reason.is_some());
            assert!(!fk.checked);
        }
    }

    #[test]
    fn toggle_table_and_toggle_item_semantics() {
        let src = table(
            "users",
            vec![col("id", "integer"), col("email", "text")],
        );
        let tgt = table(
            "users",
            vec![col("id", "integer"), col("legacy", "text")],
        );
        let mut diff = diff_schemas(
            EngineKind::Postgres,
            EngineKind::Postgres,
            &[src],
            &[tgt],
            None,
            None,
        );
        assert_eq!(diff.tables[0].status, DiffStatus::Different);
        assert!(diff.tables[0].checked);
        assert_eq!(diff.counts().selected_items, 1);

        // Toggling a checked Different table clears its items.
        diff.toggle_table(0);
        assert!(!diff.tables[0].checked);
        assert_eq!(diff.counts().selected_items, 0);

        // Toggling from empty checks only non-destructive supported items (email, not legacy).
        diff.toggle_table(0);
        assert!(diff.tables[0].checked);
        assert_eq!(diff.counts().selected_items, 1);
        assert!(diff.tables[0].items.iter().find(|i| i.name == "email").unwrap().checked);
        assert!(!diff.tables[0].items.iter().find(|i| i.name == "legacy").unwrap().checked);

        // Toggling destructive item individually turns it on and keeps parent table checked.
        let legacy_idx = diff.tables[0]
            .items
            .iter()
            .position(|i| i.name == "legacy")
            .unwrap();
        diff.toggle_item(0, legacy_idx);
        assert!(diff.tables[0].items[legacy_idx].checked);
        assert_eq!(diff.counts().selected_items, 2);

        // Toggling when only destructive supported items exist still checks them from empty.
        let mut only_drop = diff_schemas(
            EngineKind::Postgres,
            EngineKind::Postgres,
            &[table("logs", vec![col("id", "integer")])],
            &[table("logs", vec![col("id", "integer"), col("old", "text")])],
            None,
            None,
        );
        assert!(!only_drop.tables[0].checked);
        only_drop.toggle_table(0);
        assert!(only_drop.tables[0].checked);
        only_drop.toggle_table(0);
        assert!(!only_drop.tables[0].checked);
    }

    #[test]
    fn scope_filtering_defaults_and_pg_cross_schema_fks() {
        let mut c1 = col("count", "integer");
        c1.default_value = Some("((0))".to_string());
        let mut c2 = col("count", "integer");
        c2.default_value = Some("0".to_string());

        let mut src_t = table("orders", vec![c1]);
        src_t.schema = Some("staging".to_string());
        src_t.foreign_keys.push(ForeignKeyInfo {
            name: Some("fk_u".to_string()),
            columns: vec!["count".to_string()],
            referenced_table: "staging.users".to_string(),
            referenced_columns: vec!["id".to_string()],
            referenced_database: None,
            on_delete: None,
            on_update: None,
        });

        let mut other_schema_t = table("ignored", vec![col("id", "integer")]);
        other_schema_t.schema = Some("other".to_string());

        let mut tgt_t = table("orders", vec![c2]);
        tgt_t.schema = Some("prod".to_string());
        tgt_t.foreign_keys.push(ForeignKeyInfo {
            name: Some("fk_prod_u".to_string()),
            columns: vec!["count".to_string()],
            referenced_table: "prod.users".to_string(),
            referenced_columns: vec!["id".to_string()],
            referenced_database: None,
            on_delete: Some("NO ACTION".to_string()),
            on_update: None,
        });

        let diff = diff_schemas(
            EngineKind::Postgres,
            EngineKind::Postgres,
            &[src_t, other_schema_t],
            &[tgt_t],
            Some("staging"),
            Some("prod"),
        );
        assert_eq!(diff.tables.len(), 1);
        assert_eq!(diff.tables[0].table_name, "orders");
        assert_eq!(diff.tables[0].status, DiffStatus::Identical);
    }

    #[test]
    fn normalize_ddl_ignores_crlf_trailing_spaces_and_semicolon() {
        let a = "  CREATE VIEW v AS  \r\nSELECT 1;  \r\n";
        let b = "CREATE VIEW v AS\nSELECT 1";
        assert_eq!(normalize_ddl(a), normalize_ddl(b));
    }

    #[test]
    fn diff_ddl_objects_classifies_only_source_different_only_target_identical() {
        let src = vec![
            DdlObjectInput {
                kind: DdlObjectKind::View,
                name: "v_same".into(),
                schema: Some("public".into()),
                table: None,
                ddl: Some("CREATE VIEW v_same AS SELECT 1;".into()),
            },
            DdlObjectInput {
                kind: DdlObjectKind::View,
                name: "v_diff".into(),
                schema: Some("public".into()),
                table: None,
                ddl: Some("CREATE VIEW v_diff AS SELECT 1, 2".into()),
            },
            DdlObjectInput {
                kind: DdlObjectKind::Trigger,
                name: "trg_new".into(),
                schema: Some("public".into()),
                table: Some("users".into()),
                ddl: Some("CREATE TRIGGER trg_new AFTER INSERT ON users BEGIN SELECT 1; END".into()),
            },
        ];
        let tgt = vec![
            DdlObjectInput {
                kind: DdlObjectKind::View,
                name: "v_same".into(),
                schema: Some("public".into()),
                table: None,
                ddl: Some("CREATE VIEW v_same AS SELECT 1".into()),
            },
            DdlObjectInput {
                kind: DdlObjectKind::View,
                name: "v_diff".into(),
                schema: Some("public".into()),
                table: None,
                ddl: Some("CREATE VIEW v_diff AS SELECT 1".into()),
            },
            DdlObjectInput {
                kind: DdlObjectKind::View,
                name: "v_old".into(),
                schema: Some("public".into()),
                table: None,
                ddl: Some("CREATE VIEW v_old AS SELECT 0".into()),
            },
        ];
        let objs = diff_ddl_objects(&src, &tgt, EngineKind::Sqlite, EngineKind::Sqlite);
        assert_eq!(objs.len(), 4);
        let by_name = |n: &str| objs.iter().find(|o| o.name == n).unwrap();
        assert_eq!(by_name("v_same").status, DiffStatus::Identical);
        assert!(!by_name("v_same").checked);
        assert_eq!(by_name("v_diff").status, DiffStatus::Different);
        assert!(by_name("v_diff").checked);
        assert!(!by_name("v_diff").destructive);
        assert_eq!(by_name("v_old").status, DiffStatus::OnlyTarget);
        assert!(!by_name("v_old").checked);
        assert!(by_name("v_old").destructive);
        assert_eq!(by_name("trg_new").status, DiffStatus::OnlySource);
        assert!(by_name("trg_new").checked);
    }

    #[test]
    fn diff_ddl_objects_handles_overloaded_pg_functions_by_signature() {
        let src = vec![
            DdlObjectInput {
                kind: DdlObjectKind::Function,
                name: "calc(integer)".into(),
                schema: Some("public".into()),
                table: None,
                ddl: Some("CREATE OR REPLACE FUNCTION calc(x integer) RETURNS integer AS $$ SELECT x $$ LANGUAGE sql".into()),
            },
            DdlObjectInput {
                kind: DdlObjectKind::Function,
                name: "calc(text)".into(),
                schema: Some("public".into()),
                table: None,
                ddl: Some("CREATE OR REPLACE FUNCTION calc(x text) RETURNS text AS $$ SELECT x $$ LANGUAGE sql".into()),
            },
        ];
        let tgt = vec![src[0].clone()];
        let objs = diff_ddl_objects(&src, &tgt, EngineKind::Postgres, EngineKind::Postgres);
        assert_eq!(objs.len(), 2);
        assert_eq!(
            objs.iter().find(|o| o.name == "calc(integer)").unwrap().status,
            DiffStatus::Identical
        );
        assert_eq!(
            objs.iter().find(|o| o.name == "calc(text)").unwrap().status,
            DiffStatus::OnlySource
        );
    }

    #[test]
    fn diff_ddl_objects_marks_hidden_routine_body_unsupported() {
        let src = vec![DdlObjectInput {
            kind: DdlObjectKind::Procedure,
            name: "p_secret".into(),
            schema: None,
            table: None,
            ddl: None,
        }];
        let objs = diff_ddl_objects(&src, &[], EngineKind::MySql, EngineKind::MySql);
        assert_eq!(objs.len(), 1);
        assert!(objs[0].unsupported_reason.is_some());
        assert!(!objs[0].checked);
    }

    #[test]
    fn schema_diff_select_safe_and_all_include_ddl_objects() {
        let mut diff = diff_schemas(
            EngineKind::Postgres,
            EngineKind::Postgres,
            &[],
            &[],
            Some("public"),
            Some("public"),
        );
        diff.objects = diff_ddl_objects(
            &[DdlObjectInput {
                kind: DdlObjectKind::View,
                name: "v_new".into(),
                schema: Some("public".into()),
                table: None,
                ddl: Some("CREATE VIEW v_new AS SELECT 1".into()),
            }],
            &[DdlObjectInput {
                kind: DdlObjectKind::View,
                name: "v_old".into(),
                schema: Some("public".into()),
                table: None,
                ddl: Some("CREATE VIEW v_old AS SELECT 1".into()),
            }],
            EngineKind::Postgres,
            EngineKind::Postgres,
        );
        diff.select_safe();
        assert_eq!(diff.counts().selected_objects, 1);
        diff.select_all();
        assert_eq!(diff.counts().selected_objects, 2);
        diff.clear_selection();
        assert_eq!(diff.counts().selected_objects, 0);
        diff.toggle_object(0);
        assert_eq!(diff.counts().selected_objects, 1);
    }

    #[test]
    fn diff_ddl_lines_highlights_added_and_removed_lines() {
        let (src_lines, tgt_lines) = diff_ddl_lines(
            "CREATE VIEW v AS\nSELECT id, email\nFROM users",
            "CREATE VIEW v AS\nSELECT id\nFROM users",
        );
        assert_eq!(src_lines[0].kind, DiffLineKind::Context);
        assert_eq!(src_lines[1].kind, DiffLineKind::Added);
        assert_eq!(src_lines[2].kind, DiffLineKind::Context);
        assert_eq!(tgt_lines[1].kind, DiffLineKind::Removed);
    }
}
