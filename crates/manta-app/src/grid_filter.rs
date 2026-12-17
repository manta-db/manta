//! GPUI-free visual filter SQL compiler and client-side conditional highlight evaluator.

use std::cmp::Ordering;
use std::fmt::Write as _;

use manta_core::connection::EngineKind;
use manta_core::driver::{ColumnInfo, Value};
use manta_core::engine_spec::{FilterSyntax, SqlParserDialectKind};
use manta_drivers::sql_util::quote_ident;
use regex::{Regex, RegexBuilder};
use serde::{Deserialize, Serialize};

/// Bounded regex compilation size limit (1 MiB), matching the SQLite driver's `REGEXP` limit.
const REGEX_SIZE_LIMIT: usize = 1 << 20;

/// Boolean combinator joining consecutive enabled filter rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum FilterCombinator {
    #[default]
    And,
    Or,
}

/// Comparison operator supported by visual filter rules and conditional highlight rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum FilterOp {
    Eq,
    Neq,
    Lt,
    Lte,
    Gt,
    Gte,
    Contains,
    NotContains,
    StartsWith,
    EndsWith,
    In,
    NotIn,
    Between,
    IsNull,
    IsNotNull,
    IsEmpty,
    IsNotEmpty,
    Regex,
}

impl FilterOp {
    /// All 18 operators in display order.
    pub const ALL: [FilterOp; 18] = [
        Self::Eq,
        Self::Neq,
        Self::Lt,
        Self::Lte,
        Self::Gt,
        Self::Gte,
        Self::Contains,
        Self::NotContains,
        Self::StartsWith,
        Self::EndsWith,
        Self::In,
        Self::NotIn,
        Self::Between,
        Self::IsNull,
        Self::IsNotNull,
        Self::IsEmpty,
        Self::IsNotEmpty,
        Self::Regex,
    ];

    /// Human-readable operator label for dropdowns and filter chips.
    pub fn label(self) -> &'static str {
        match self {
            Self::Eq => "=",
            Self::Neq => "!=",
            Self::Lt => "<",
            Self::Lte => "<=",
            Self::Gt => ">",
            Self::Gte => ">=",
            Self::Contains => "contains",
            Self::NotContains => "not contains",
            Self::StartsWith => "starts with",
            Self::EndsWith => "ends with",
            Self::In => "in",
            Self::NotIn => "not in",
            Self::Between => "between",
            Self::IsNull => "is null",
            Self::IsNotNull => "is not null",
            Self::IsEmpty => "is empty",
            Self::IsNotEmpty => "is not empty",
            Self::Regex => "regex",
        }
    }

    /// Returns `true` for operators that take no value argument.
    pub fn is_unary(self) -> bool {
        matches!(
            self,
            Self::IsNull | Self::IsNotNull | Self::IsEmpty | Self::IsNotEmpty
        )
    }

    /// Returns `true` for operators that take both start and end bounds (`Between`).
    pub fn is_range(self) -> bool {
        matches!(self, Self::Between)
    }
}

/// One visual filter predicate in the filter builder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FilterRule {
    pub id: u64,
    pub enabled: bool,
    pub combinator: FilterCombinator,
    pub column: String,
    pub op: FilterOp,
    pub value: String,
    pub value_end: String,
}

/// Scope of a conditional highlight rule: entire row or only the matching cell.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum HighlightScope {
    Row,
    Cell,
}

/// Semantic tint palette for conditional row/cell highlights.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum HighlightColor {
    Red,
    Amber,
    Green,
    Blue,
    Purple,
    Cyan,
    Pink,
}

/// One client-side conditional highlight rule evaluated over fetched grid rows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HighlightRule {
    pub id: u64,
    pub enabled: bool,
    pub column: String,
    pub op: FilterOp,
    pub value: String,
    pub value_end: String,
    pub scope: HighlightScope,
    pub color: HighlightColor,
}

#[derive(Debug, Clone)]
struct CompiledHighlightRule {
    column: String,
    op: FilterOp,
    value: String,
    value_end: String,
    color: HighlightColor,
    regex: Option<Regex>,
}

impl CompiledHighlightRule {
    fn from_rule(rule: &HighlightRule) -> Self {
        let regex = (rule.op == FilterOp::Regex)
            .then(|| compile_regex(&rule.value))
            .flatten();
        Self {
            column: rule.column.clone(),
            op: rule.op,
            value: rule.value.clone(),
            value_end: rule.value_end.clone(),
            color: rule.color,
            regex,
        }
    }

    fn matches(&self, value: &Value) -> bool {
        if self.op == FilterOp::Regex {
            if matches!(value, Value::Null) {
                return false;
            }
            return self
                .regex
                .as_ref()
                .is_some_and(|re| re.is_match(&value_to_eval_string(value)));
        }
        eval_value(value, self.op, &self.value, &self.value_end)
    }
}

/// Pre-compiled highlight rule set with bounded regex compilation.
#[derive(Debug, Clone, Default)]
pub struct CompiledHighlights {
    cell_rules: Vec<CompiledHighlightRule>,
    row_rules: Vec<CompiledHighlightRule>,
}

impl CompiledHighlights {
    /// Compiles enabled highlight rules, pre-compiling any regexes with a 1 MiB size limit.
    pub fn compile(rules: &[HighlightRule]) -> Self {
        let mut cell_rules = Vec::new();
        let mut row_rules = Vec::new();
        for rule in rules.iter().filter(|r| r.enabled) {
            let compiled = CompiledHighlightRule::from_rule(rule);
            match rule.scope {
                HighlightScope::Cell => cell_rules.push(compiled),
                HighlightScope::Row => row_rules.push(compiled),
            }
        }
        Self {
            cell_rules,
            row_rules,
        }
    }

    /// Resolves the winning highlight color for cell `(row, col_idx)`, if any.
    ///
    /// Cell-scoped rules take precedence over row-scoped rules; within each scope,
    /// the first matching enabled rule wins.
    pub fn resolve(
        &self,
        columns: &[ColumnInfo],
        row: &[Value],
        col_idx: usize,
    ) -> Option<HighlightColor> {
        let cell_val = row.get(col_idx)?;
        let col_name = columns.get(col_idx).map(|c| c.name.as_str());

        for rule in &self.cell_rules {
            let col_matches =
                rule.column.is_empty() || col_name.is_some_and(|name| name == rule.column);
            if col_matches && rule.matches(cell_val) {
                return Some(rule.color);
            }
        }

        for rule in &self.row_rules {
            let matched = if rule.column.is_empty() {
                row.iter().any(|v| rule.matches(v))
            } else {
                columns
                    .iter()
                    .position(|c| c.name == rule.column)
                    .and_then(|idx| row.get(idx))
                    .is_some_and(|v| rule.matches(v))
            };
            if matched {
                return Some(rule.color);
            }
        }

        None
    }
}

/// Compiles enabled visual filter rules into a dialect-aware SQL `WHERE` predicate.
///
/// Returns `Ok(None)` when no rules are enabled.
pub fn compile_filter_sql(
    engine: EngineKind,
    columns: &[ColumnInfo],
    rules: &[FilterRule],
) -> Result<Option<String>, String> {
    if engine.spec().filter_syntax != FilterSyntax::SqlWhere {
        return Err(format!("{engine:?} does not support SQL filter compilation"));
    }

    let enabled: Vec<&FilterRule> = rules.iter().filter(|r| r.enabled).collect();
    if enabled.is_empty() {
        return Ok(None);
    }

    let mut sql = String::new();
    let mut has_or = false;

    for (idx, rule) in enabled.iter().enumerate() {
        let pred = compile_rule(engine, columns, rule)?;
        if idx == 0 {
            sql = pred;
            continue;
        }
        match rule.combinator {
            FilterCombinator::And => {
                // Keep left-to-right rule order when an earlier OR appeared.
                if has_or {
                    sql = format!("({sql}) AND {pred}");
                } else {
                    sql.push_str(" AND ");
                    sql.push_str(&pred);
                }
            }
            FilterCombinator::Or => {
                has_or = true;
                sql.push_str(" OR ");
                sql.push_str(&pred);
            }
        }
    }

    Ok(Some(sql))
}

/// Formats a compact human-readable label for a filter rule chip.
pub fn rule_chip_label(rule: &FilterRule) -> String {
    if rule.op.is_unary() {
        format!("{} {}", rule.column, rule.op.label())
    } else if rule.op.is_range() {
        format!(
            "{} {} {} and {}",
            rule.column,
            rule.op.label(),
            rule.value,
            rule.value_end
        )
    } else if matches!(rule.op, FilterOp::In | FilterOp::NotIn) {
        format!("{} {} ({})", rule.column, rule.op.label(), rule.value)
    } else {
        format!("{} {} {}", rule.column, rule.op.label(), rule.value)
    }
}

/// Evaluates a single cell [`Value`] against an operator and target string(s).
pub fn eval_value(value: &Value, op: FilterOp, target: &str, target_end: &str) -> bool {
    match op {
        FilterOp::IsNull => return matches!(value, Value::Null),
        FilterOp::IsNotNull => return !matches!(value, Value::Null),
        _ => {}
    }

    if matches!(value, Value::Null) {
        return false;
    }

    match op {
        FilterOp::IsEmpty => value_is_empty(value),
        FilterOp::IsNotEmpty => !value_is_empty(value),
        FilterOp::Eq
        | FilterOp::Neq
        | FilterOp::Lt
        | FilterOp::Lte
        | FilterOp::Gt
        | FilterOp::Gte => eval_comparison(value, op, target),
        FilterOp::Contains | FilterOp::NotContains | FilterOp::StartsWith | FilterOp::EndsWith => {
            let hay = value_to_eval_string(value).to_lowercase();
            let needle = target.to_lowercase();
            match op {
                FilterOp::Contains => hay.contains(&needle),
                FilterOp::NotContains => !hay.contains(&needle),
                FilterOp::StartsWith => hay.starts_with(&needle),
                FilterOp::EndsWith => hay.ends_with(&needle),
                _ => unreachable!(),
            }
        }
        FilterOp::In | FilterOp::NotIn => {
            let items: Vec<&str> = target
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .collect();
            if items.is_empty() {
                return false;
            }
            let matched = items
                .iter()
                .any(|item| eval_comparison(value, FilterOp::Eq, item));
            if op == FilterOp::In {
                matched
            } else {
                !matched
            }
        }
        FilterOp::Between => {
            eval_comparison(value, FilterOp::Gte, target)
                && eval_comparison(value, FilterOp::Lte, target_end)
        }
        FilterOp::Regex => compile_regex(target)
            .is_some_and(|re| re.is_match(&value_to_eval_string(value))),
        FilterOp::IsNull | FilterOp::IsNotNull => unreachable!(),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ColKind {
    Numeric,
    Boolean,
    TinyIntBool,
    Text,
}

fn column_kind(columns: &[ColumnInfo], col_name: &str) -> ColKind {
    let Some(col) = columns.iter().find(|c| c.name == col_name) else {
        return ColKind::Text;
    };
    let full = col.data_type.trim().to_ascii_lowercase();
    if full
        .strip_prefix("tinyint(1)")
        .is_some_and(|rest| rest.is_empty() || rest.starts_with(char::is_whitespace))
    {
        return ColKind::TinyIntBool;
    }
    let base = full
        .split('(')
        .next()
        .unwrap_or("")
        .split_whitespace()
        .next()
        .unwrap_or("");
    match base {
        "int" | "int2" | "int4" | "int8" | "int16" | "int32" | "int64" | "int128" | "uint8"
        | "uint16" | "uint32" | "uint64" | "uint128" | "integer" | "tinyint" | "smallint"
        | "mediumint" | "bigint" | "serial" | "smallserial" | "bigserial" | "serial2"
        | "serial4" | "serial8" | "float" | "float4" | "float8" | "float32" | "float64"
        | "double" | "real" | "numeric" | "decimal" | "newdecimal" | "dec" | "number"
        | "longlong" | "money" | "smallmoney" | "hugeint" | "uhugeint" => ColKind::Numeric,
        "bool" | "boolean" => ColKind::Boolean,
        _ => ColKind::Text,
    }
}

fn compile_rule(
    engine: EngineKind,
    columns: &[ColumnInfo],
    rule: &FilterRule,
) -> Result<String, String> {
    if rule.column.trim().is_empty() {
        return Err("Filter rule is missing a column name".into());
    }

    let col = quote_ident(engine, &rule.column);
    let kind = column_kind(columns, &rule.column);

    match rule.op {
        FilterOp::IsNull => Ok(format!("{col} IS NULL")),
        FilterOp::IsNotNull => Ok(format!("{col} IS NOT NULL")),
        FilterOp::IsEmpty => Ok(format!("{} = ''", cast_as_text(engine, &col))),
        FilterOp::IsNotEmpty => Ok(format!("{} != ''", cast_as_text(engine, &col))),
        FilterOp::Eq | FilterOp::Neq | FilterOp::Lt | FilterOp::Lte | FilterOp::Gt | FilterOp::Gte => {
            let lit = format_sql_literal(engine, kind, &rule.column, &rule.value)?;
            Ok(format!("{col} {} {lit}", rule.op.label()))
        }
        FilterOp::Contains | FilterOp::NotContains | FilterOp::StartsWith | FilterOp::EndsWith => {
            let escaped = escape_like_pattern(&rule.value);
            let pattern = match rule.op {
                FilterOp::Contains | FilterOp::NotContains => format!("%{escaped}%"),
                FilterOp::StartsWith => format!("{escaped}%"),
                FilterOp::EndsWith => format!("%{escaped}"),
                _ => unreachable!(),
            };
            let pat_sql = quote_sql_string(engine, &pattern);
            let esc_clause = like_escape_clause(engine);
            let not = if rule.op == FilterOp::NotContains {
                "NOT "
            } else {
                ""
            };
            let cast_col = cast_as_text(engine, &col);
            if engine.spec().sql.is_some_and(|s| s.supports_ilike) {
                Ok(format!("{cast_col} {not}ILIKE {pat_sql} {esc_clause}"))
            } else {
                Ok(format!(
                    "LOWER({cast_col}) {not}LIKE LOWER({pat_sql}) {esc_clause}"
                ))
            }
        }
        FilterOp::In | FilterOp::NotIn => {
            let items: Vec<&str> = rule
                .value
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .collect();
            if items.is_empty() {
                return Err(format!(
                    "'{}' requires at least one value for column '{}'",
                    rule.op.label(),
                    rule.column
                ));
            }
            let lits: Vec<String> = items
                .into_iter()
                .map(|item| format_sql_literal(engine, kind, &rule.column, item))
                .collect::<Result<_, _>>()?;
            let kw = if rule.op == FilterOp::In {
                "IN"
            } else {
                "NOT IN"
            };
            Ok(format!("{col} {kw} ({})", lits.join(", ")))
        }
        FilterOp::Between => {
            let start = rule.value.trim();
            let end = rule.value_end.trim();
            if start.is_empty() || end.is_empty() {
                return Err(format!(
                    "'between' requires both start and end values for column '{}'",
                    rule.column
                ));
            }
            let start_lit = format_sql_literal(engine, kind, &rule.column, start)?;
            let end_lit = format_sql_literal(engine, kind, &rule.column, end)?;
            Ok(format!("{col} BETWEEN {start_lit} AND {end_lit}"))
        }
        FilterOp::Regex => {
            if rule.value.is_empty() {
                return Err(format!(
                    "'regex' requires a non-empty pattern for column '{}'",
                    rule.column
                ));
            }
            let pat = quote_sql_string(engine, &rule.value);
            match parser_dialect(engine) {
                Some(
                    SqlParserDialectKind::Postgres
                    | SqlParserDialectKind::Redshift
                    | SqlParserDialectKind::DuckDb,
                ) => {
                    Ok(format!("{} ~* {pat}", cast_as_text(engine, &col)))
                }
                Some(SqlParserDialectKind::MySql) => {
                    Ok(format!("{} REGEXP {pat}", cast_as_text(engine, &col)))
                }
                Some(
                    SqlParserDialectKind::Trino
                    | SqlParserDialectKind::Snowflake
                    | SqlParserDialectKind::Databricks
                    | SqlParserDialectKind::Generic,
                ) => Ok(format!("REGEXP_LIKE({}, {pat})", cast_as_text(engine, &col))),
                Some(SqlParserDialectKind::BigQuery) => {
                    Ok(format!("REGEXP_CONTAINS({}, {pat})", cast_as_text(engine, &col)))
                }
                Some(
                    SqlParserDialectKind::Sqlite
                    | SqlParserDialectKind::MsSql
                    | SqlParserDialectKind::ClickHouse,
                )
                | None => Ok(format!("{col} REGEXP {pat}")),
            }
        }
    }
}

fn parser_dialect(engine: EngineKind) -> Option<SqlParserDialectKind> {
    engine.spec().sql.map(|s| s.parser_dialect)
}

fn is_mysql_dialect(engine: EngineKind) -> bool {
    parser_dialect(engine) == Some(SqlParserDialectKind::MySql)
}

fn cast_as_text(engine: EngineKind, quoted_col: &str) -> String {
    match parser_dialect(engine) {
        Some(SqlParserDialectKind::MySql) => format!("CAST({quoted_col} AS CHAR)"),
        Some(
            SqlParserDialectKind::Trino
            | SqlParserDialectKind::Snowflake
            | SqlParserDialectKind::Databricks
            | SqlParserDialectKind::Generic,
        ) => {
            format!("CAST({quoted_col} AS VARCHAR)")
        }
        Some(SqlParserDialectKind::BigQuery) => {
            format!("CAST({quoted_col} AS STRING)")
        }
        Some(
            SqlParserDialectKind::Postgres
            | SqlParserDialectKind::Redshift
            | SqlParserDialectKind::Sqlite
            | SqlParserDialectKind::MsSql
            | SqlParserDialectKind::ClickHouse
            | SqlParserDialectKind::DuckDb,
        )
        | None => format!("CAST({quoted_col} AS TEXT)"),
    }
}

fn like_escape_clause(engine: EngineKind) -> &'static str {
    if is_mysql_dialect(engine) {
        // MySQL parses '\' inside single-quoted literals as an escape character.
        r"ESCAPE '\\'"
    } else {
        r"ESCAPE '\'"
    }
}

fn escape_like_pattern(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\\' | '%' | '_' => {
                out.push('\\');
                out.push(ch);
            }
            _ => out.push(ch),
        }
    }
    out
}

fn quote_sql_string(engine: EngineKind, s: &str) -> String {
    let mut escaped = s.replace('\'', "''");
    if is_mysql_dialect(engine) {
        escaped = escaped.replace('\\', "\\\\");
    }
    format!("'{escaped}'")
}

fn format_sql_literal(
    engine: EngineKind,
    kind: ColKind,
    col_name: &str,
    raw: &str,
) -> Result<String, String> {
    match kind {
        ColKind::Numeric => {
            let trimmed = raw.trim();
            if is_valid_sql_number(trimmed) {
                Ok(trimmed.to_string())
            } else {
                Err(format!(
                    "Invalid numeric value '{trimmed}' for column '{col_name}'"
                ))
            }
        }
        ColKind::Boolean => {
            let trimmed = raw.trim();
            let b = parse_bool(trimmed).ok_or_else(|| {
                format!("Invalid boolean value '{trimmed}' for column '{col_name}'")
            })?;
            Ok(format_bool_literal(engine, b))
        }
        ColKind::TinyIntBool => {
            let trimmed = raw.trim();
            if let Some(b) = parse_bool(trimmed) {
                Ok(format_bool_literal(engine, b))
            } else if is_valid_sql_int(trimmed) {
                Ok(trimmed.to_string())
            } else {
                Err(format!(
                    "Invalid boolean value '{trimmed}' for column '{col_name}'"
                ))
            }
        }
        ColKind::Text => Ok(quote_sql_string(engine, raw)),
    }
}

fn format_bool_literal(engine: EngineKind, b: bool) -> String {
    let numeric_bool = match parser_dialect(engine) {
        Some(
            SqlParserDialectKind::MySql
            | SqlParserDialectKind::Sqlite
            | SqlParserDialectKind::MsSql,
        ) => true,
        Some(
            SqlParserDialectKind::Postgres
            | SqlParserDialectKind::Redshift
            | SqlParserDialectKind::DuckDb
            | SqlParserDialectKind::ClickHouse
            | SqlParserDialectKind::Trino
            | SqlParserDialectKind::Snowflake
            | SqlParserDialectKind::BigQuery
            | SqlParserDialectKind::Databricks
            | SqlParserDialectKind::Generic,
        )
        | None => false,
    };
    match (numeric_bool, b) {
        (true, true) => "1".into(),
        (true, false) => "0".into(),
        (false, true) => "TRUE".into(),
        (false, false) => "FALSE".into(),
    }
}

fn is_valid_sql_int(s: &str) -> bool {
    let body = s.strip_prefix('-').unwrap_or(s);
    !body.is_empty() && body.bytes().all(|b| b.is_ascii_digit())
}

fn is_valid_sql_number(s: &str) -> bool {
    let body = s.strip_prefix('-').unwrap_or(s);
    let (int_part, frac_part) = match body.split_once('.') {
        Some((i, f)) => (i, Some(f)),
        None => (body, None),
    };
    let all_digits = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
    all_digits(int_part) && frac_part.is_none_or(all_digits)
}

fn parse_bool(s: &str) -> Option<bool> {
    match s.to_ascii_lowercase().as_str() {
        "true" | "t" | "1" | "yes" => Some(true),
        "false" | "f" | "0" | "no" => Some(false),
        _ => None,
    }
}

fn compile_regex(pattern: &str) -> Option<Regex> {
    RegexBuilder::new(pattern)
        .case_insensitive(true)
        .size_limit(REGEX_SIZE_LIMIT)
        .build()
        .ok()
}

fn value_is_empty(value: &Value) -> bool {
    match value {
        Value::Text(s) => s.is_empty(),
        Value::Bytes(b) => b.is_empty(),
        Value::Json(j) => j.to_string().is_empty(),
        Value::Null | Value::Bool(_) | Value::Int(_) | Value::Float(_) => false,
    }
}

fn value_to_eval_string(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::Bool(b) => b.to_string(),
        Value::Int(i) => i.to_string(),
        Value::Float(f) => f.to_string(),
        Value::Text(s) => s.clone(),
        Value::Bytes(b) => hex_bytes(b),
        Value::Json(j) => j.to_string(),
    }
}

fn hex_bytes(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(2 + bytes.len() * 2);
    s.push_str("0x");
    for b in bytes {
        let _ = write!(s, "{b:02x}");
    }
    s
}

fn compare_value(value: &Value, target: &str) -> Option<Ordering> {
    match value {
        Value::Null => None,
        Value::Int(i) => {
            let trimmed = target.trim();
            if let Ok(ti) = trimmed.parse::<i64>() {
                Some(i.cmp(&ti))
            } else if let Ok(tf) = trimmed.parse::<f64>()
                && tf.is_finite()
            {
                (*i as f64).partial_cmp(&tf)
            } else {
                None
            }
        }
        Value::Float(f) => {
            if !f.is_finite() {
                return None;
            }
            let tf = target.trim().parse::<f64>().ok()?;
            if !tf.is_finite() {
                return None;
            }
            f.partial_cmp(&tf)
        }
        Value::Bool(b) => parse_bool(target.trim()).map(|tb| b.cmp(&tb)),
        Value::Text(s) => compare_text_or_number(s, target),
        Value::Bytes(b) => compare_text_or_number(&hex_bytes(b), target),
        Value::Json(j) => compare_text_or_number(&j.to_string(), target),
    }
}

fn compare_text_or_number(value_str: &str, target: &str) -> Option<Ordering> {
    let val_trim = value_str.trim();
    let target_trim = target.trim();
    if !val_trim.is_empty()
        && !target_trim.is_empty()
        && let (Ok(vf), Ok(tf)) = (val_trim.parse::<f64>(), target_trim.parse::<f64>())
        && vf.is_finite()
        && tf.is_finite()
    {
        return vf.partial_cmp(&tf);
    }
    Some(value_str.to_lowercase().cmp(&target.to_lowercase()))
}

fn eval_comparison(value: &Value, op: FilterOp, target: &str) -> bool {
    let ord = compare_value(value, target);
    match op {
        FilterOp::Eq => ord == Some(Ordering::Equal),
        FilterOp::Neq => ord.is_some_and(|o| o != Ordering::Equal),
        FilterOp::Lt => ord == Some(Ordering::Less),
        FilterOp::Lte => matches!(ord, Some(Ordering::Less | Ordering::Equal)),
        FilterOp::Gt => ord == Some(Ordering::Greater),
        FilterOp::Gte => matches!(ord, Some(Ordering::Greater | Ordering::Equal)),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::grid::check_filter;
    use manta_core::connection::AccessMode;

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

    fn rule(id: u64, col: &str, op: FilterOp, value: &str) -> FilterRule {
        FilterRule {
            id,
            enabled: true,
            combinator: FilterCombinator::And,
            column: col.into(),
            op,
            value: value.into(),
            value_end: String::new(),
        }
    }

    #[test]
    fn compile_all_18_ops_postgres_mysql_sqlite() {
        let cols = vec![
            col("id", "integer"),
            col("name", "text"),
            col("note", "varchar(255)"),
            col("price", "numeric(10,2)"),
        ];

        assert_eq!(FilterOp::ALL.len(), 18);

        let rules = vec![
            rule(1, "id", FilterOp::Eq, "1"),
            rule(2, "id", FilterOp::Neq, "2"),
            rule(3, "id", FilterOp::Lt, "10"),
            rule(4, "id", FilterOp::Lte, "20"),
            rule(5, "id", FilterOp::Gt, "3"),
            rule(6, "id", FilterOp::Gte, "4"),
            rule(7, "name", FilterOp::Contains, "a%b_c\\d"),
            rule(8, "name", FilterOp::NotContains, "spam"),
            rule(9, "name", FilterOp::StartsWith, "al"),
            rule(10, "name", FilterOp::EndsWith, "ce"),
            rule(11, "id", FilterOp::In, "1, 2, 3"),
            rule(12, "id", FilterOp::NotIn, "4, 5"),
            FilterRule {
                id: 13,
                enabled: true,
                combinator: FilterCombinator::And,
                column: "price".into(),
                op: FilterOp::Between,
                value: "10.5".into(),
                value_end: "99.9".into(),
            },
            rule(14, "note", FilterOp::IsNull, ""),
            rule(15, "note", FilterOp::IsNotNull, ""),
            rule(16, "note", FilterOp::IsEmpty, ""),
            rule(17, "note", FilterOp::IsNotEmpty, ""),
            rule(18, "name", FilterOp::Regex, "^ali.*"),
            FilterRule {
                id: 19,
                enabled: false,
                combinator: FilterCombinator::Or,
                column: "name".into(),
                op: FilterOp::Eq,
                value: "ignored".into(),
                value_end: String::new(),
            },
        ];

        // Postgres
        let pg_sql = compile_filter_sql(EngineKind::Postgres, &cols, &rules)
            .unwrap()
            .expect("some SQL");
        assert!(pg_sql.contains(r#""id" = 1"#), "{pg_sql}");
        assert!(pg_sql.contains(r#""id" != 2"#), "{pg_sql}");
        assert!(pg_sql.contains(r#""id" < 10"#), "{pg_sql}");
        assert!(pg_sql.contains(r#""id" <= 20"#), "{pg_sql}");
        assert!(pg_sql.contains(r#""id" > 3"#), "{pg_sql}");
        assert!(pg_sql.contains(r#""id" >= 4"#), "{pg_sql}");
        assert!(
            pg_sql.contains(r#"CAST("name" AS TEXT) ILIKE '%a\%b\_c\\d%' ESCAPE '\'"#),
            "{pg_sql}"
        );
        assert!(
            pg_sql.contains(r#"CAST("name" AS TEXT) NOT ILIKE '%spam%' ESCAPE '\'"#),
            "{pg_sql}"
        );
        assert!(
            pg_sql.contains(r#"CAST("name" AS TEXT) ILIKE 'al%' ESCAPE '\'"#),
            "{pg_sql}"
        );
        assert!(
            pg_sql.contains(r#"CAST("name" AS TEXT) ILIKE '%ce' ESCAPE '\'"#),
            "{pg_sql}"
        );
        assert!(pg_sql.contains(r#""id" IN (1, 2, 3)"#), "{pg_sql}");
        assert!(pg_sql.contains(r#""id" NOT IN (4, 5)"#), "{pg_sql}");
        assert!(
            pg_sql.contains(r#""price" BETWEEN 10.5 AND 99.9"#),
            "{pg_sql}"
        );
        assert!(pg_sql.contains(r#""note" IS NULL"#), "{pg_sql}");
        assert!(pg_sql.contains(r#""note" IS NOT NULL"#), "{pg_sql}");
        assert!(pg_sql.contains(r#"CAST("note" AS TEXT) = ''"#), "{pg_sql}");
        assert!(pg_sql.contains(r#"CAST("note" AS TEXT) != ''"#), "{pg_sql}");
        assert!(
            pg_sql.contains(r#"CAST("name" AS TEXT) ~* '^ali.*'"#),
            "{pg_sql}"
        );
        assert!(!pg_sql.contains("ignored"), "{pg_sql}");
        assert!(
            check_filter(EngineKind::Postgres, AccessMode::ReadOnly, "orders", &pg_sql).is_ok(),
            "PG check_filter failed: {pg_sql}"
        );

        // MySQL
        let my_sql = compile_filter_sql(EngineKind::MySql, &cols, &rules)
            .unwrap()
            .expect("some SQL");
        assert!(my_sql.contains("`id` = 1"), "{my_sql}");
        assert!(
            my_sql.contains(
                "LOWER(CAST(`name` AS CHAR)) LIKE LOWER('%a\\\\%b\\\\_c\\\\\\\\d%') ESCAPE '\\\\'"
            ),
            "{my_sql}"
        );
        assert!(
            my_sql.contains("LOWER(CAST(`name` AS CHAR)) NOT LIKE LOWER('%spam%') ESCAPE '\\\\'"),
            "{my_sql}"
        );
        assert!(my_sql.contains("`note` IS NULL"), "{my_sql}");
        assert!(my_sql.contains("CAST(`note` AS CHAR) = ''"), "{my_sql}");
        assert!(my_sql.contains("REGEXP '^ali.*'"), "{my_sql}");
        assert!(!my_sql.contains("ignored"), "{my_sql}");
        assert!(
            check_filter(EngineKind::MySql, AccessMode::ReadOnly, "orders", &my_sql).is_ok(),
            "MySQL check_filter failed: {my_sql}"
        );

        // SQLite
        let sq_sql = compile_filter_sql(EngineKind::Sqlite, &cols, &rules)
            .unwrap()
            .expect("some SQL");
        assert!(sq_sql.contains(r#""id" = 1"#), "{sq_sql}");
        assert!(
            sq_sql.contains(r#"LOWER(CAST("name" AS TEXT)) LIKE LOWER('%a\%b\_c\\d%') ESCAPE '\'"#),
            "{sq_sql}"
        );
        assert!(
            sq_sql.contains(r#"LOWER(CAST("name" AS TEXT)) NOT LIKE LOWER('%spam%') ESCAPE '\'"#),
            "{sq_sql}"
        );
        assert!(sq_sql.contains(r#""name" REGEXP '^ali.*'"#), "{sq_sql}");
        assert!(!sq_sql.contains("ignored"), "{sq_sql}");
        assert!(
            check_filter(EngineKind::Sqlite, AccessMode::ReadOnly, "orders", &sq_sql).is_ok(),
            "SQLite check_filter failed: {sq_sql}"
        );

        // All disabled -> None
        let disabled = vec![FilterRule {
            enabled: false,
            ..rule(1, "id", FilterOp::Eq, "1")
        }];
        assert_eq!(
            compile_filter_sql(EngineKind::Postgres, &cols, &disabled).unwrap(),
            None
        );
    }

    #[test]
    fn compile_escapes_like_wildcards_and_quotes_safely() {
        let cols = vec![col("label", "text")];
        let rules = vec![rule(
            1,
            "label",
            FilterOp::Contains,
            r"50%_off\x' OR 1=1 --",
        )];

        for engine in [
            EngineKind::Postgres,
            EngineKind::MySql,
            EngineKind::MariaDb,
            EngineKind::Sqlite,
        ] {
            let sql = compile_filter_sql(engine, &cols, &rules)
                .unwrap()
                .expect("compiled SQL");
            assert!(
                check_filter(engine, AccessMode::ReadOnly, "orders", &sql).is_ok(),
                "{engine:?} failed check_filter: {sql}"
            );
            assert!(sql.contains("''"), "{engine:?} should double quotes: {sql}");
        }

        let pg = compile_filter_sql(EngineKind::Postgres, &cols, &rules)
            .unwrap()
            .unwrap();
        assert_eq!(
            pg,
            r#"CAST("label" AS TEXT) ILIKE '%50\%\_off\\x'' OR 1=1 --%' ESCAPE '\'"#
        );
    }

    #[test]
    fn compile_rejects_invalid_inputs_and_handles_combinators() {
        let cols = vec![
            col("id", "int4"),
            col("active", "boolean"),
            col("price", "decimal(10,2)"),
        ];

        assert!(
            compile_filter_sql(
                EngineKind::Postgres,
                &cols,
                &[rule(1, "id", FilterOp::In, " , ")]
            )
            .is_err()
        );
        assert!(
            compile_filter_sql(
                EngineKind::Postgres,
                &cols,
                &[rule(1, "id", FilterOp::NotIn, "")]
            )
            .is_err()
        );
        assert!(
            compile_filter_sql(
                EngineKind::Postgres,
                &cols,
                &[FilterRule {
                    value_end: String::new(),
                    ..rule(1, "price", FilterOp::Between, "10")
                }]
            )
            .is_err()
        );
        assert!(
            compile_filter_sql(
                EngineKind::Postgres,
                &cols,
                &[rule(1, "id", FilterOp::Eq, "1 OR 1=1")]
            )
            .is_err()
        );
        assert!(
            compile_filter_sql(
                EngineKind::Postgres,
                &cols,
                &[rule(1, "", FilterOp::IsNull, "")]
            )
            .is_err()
        );

        let mixed = vec![
            rule(1, "id", FilterOp::Eq, "1"),
            FilterRule {
                combinator: FilterCombinator::Or,
                ..rule(2, "id", FilterOp::Eq, "2")
            },
            rule(3, "active", FilterOp::Eq, "true"),
        ];
        let sql = compile_filter_sql(EngineKind::Postgres, &cols, &mixed)
            .unwrap()
            .unwrap();
        assert_eq!(sql, r#"("id" = 1 OR "id" = 2) AND "active" = TRUE"#);
        assert!(check_filter(EngineKind::Postgres, AccessMode::ReadOnly, "orders", &sql).is_ok());

        let sq_bool = compile_filter_sql(
            EngineKind::Sqlite,
            &cols,
            &[rule(1, "active", FilterOp::Eq, "false")],
        )
        .unwrap()
        .unwrap();
        assert_eq!(sq_bool, r#""active" = 0"#);
    }

    #[test]
    fn rule_chip_label_formats_all_shapes() {
        assert_eq!(
            rule_chip_label(&rule(1, "deleted_at", FilterOp::IsNull, "")),
            "deleted_at is null"
        );
        assert_eq!(
            rule_chip_label(&FilterRule {
                value_end: "100".into(),
                ..rule(2, "price", FilterOp::Between, "10")
            }),
            "price between 10 and 100"
        );
        assert_eq!(
            rule_chip_label(&rule(3, "status", FilterOp::In, "open, pending")),
            "status in (open, pending)"
        );
        assert_eq!(
            rule_chip_label(&rule(4, "name", FilterOp::Contains, "alice")),
            "name contains alice"
        );
    }

    #[test]
    fn eval_value_covers_numeric_text_null_and_safe_regex() {
        assert!(eval_value(&Value::Int(150_000), FilterOp::Gte, "100000", ""));
        assert!(!eval_value(&Value::Int(50_000), FilterOp::Gte, "100000", ""));
        assert!(eval_value(
            &Value::Float(12.5),
            FilterOp::Between,
            "10",
            "15"
        ));
        assert!(eval_value(&Value::Bool(true), FilterOp::Eq, "1", ""));
        assert!(eval_value(&Value::Text(String::new()), FilterOp::IsEmpty, "", ""));
        assert!(!eval_value(
            &Value::Text(String::new()),
            FilterOp::IsNotEmpty,
            "",
            ""
        ));

        assert!(eval_value(
            &Value::Text("Hello World".into()),
            FilterOp::Contains,
            "WORLD",
            ""
        ));
        assert!(eval_value(
            &Value::Text("Hello".into()),
            FilterOp::StartsWith,
            "hel",
            ""
        ));
        assert!(eval_value(
            &Value::Text("Hello".into()),
            FilterOp::EndsWith,
            "LLO",
            ""
        ));
        assert!(eval_value(
            &Value::Text("b".into()),
            FilterOp::In,
            "a, b, c",
            ""
        ));
        assert!(!eval_value(
            &Value::Text("b".into()),
            FilterOp::NotIn,
            "a, b, c",
            ""
        ));

        // NULL returns false for non-null ops and true for IsNull
        assert!(eval_value(&Value::Null, FilterOp::IsNull, "", ""));
        assert!(!eval_value(&Value::Null, FilterOp::IsNotNull, "", ""));
        for op in FilterOp::ALL {
            if op != FilterOp::IsNull {
                assert!(
                    !eval_value(&Value::Null, op, "x", "y"),
                    "{op:?} must return false for NULL"
                );
            }
        }

        // Invalid regex returns false without panic
        assert!(!eval_value(
            &Value::Text("abc".into()),
            FilterOp::Regex,
            "[unclosed",
            ""
        ));
        assert!(eval_value(
            &Value::Text("Order-42".into()),
            FilterOp::Regex,
            r"^order-\d+$",
            ""
        ));
    }

    #[test]
    fn compiled_highlights_cell_overrides_row_and_first_rule_wins() {
        let cols = vec![
            col("status", "text"),
            col("amount", "integer"),
            col("risk", "text"),
        ];
        let rules = vec![
            HighlightRule {
                id: 1,
                enabled: true,
                column: "status".into(),
                op: FilterOp::Eq,
                value: "pending".into(),
                value_end: String::new(),
                scope: HighlightScope::Row,
                color: HighlightColor::Red,
            },
            HighlightRule {
                id: 2,
                enabled: true,
                column: "amount".into(),
                op: FilterOp::Gt,
                value: "100".into(),
                value_end: String::new(),
                scope: HighlightScope::Row,
                color: HighlightColor::Blue,
            },
            HighlightRule {
                id: 3,
                enabled: true,
                column: "risk".into(),
                op: FilterOp::Eq,
                value: "high".into(),
                value_end: String::new(),
                scope: HighlightScope::Cell,
                color: HighlightColor::Amber,
            },
        ];

        let compiled = CompiledHighlights::compile(&rules);
        let row = vec![
            Value::Text("pending".into()),
            Value::Int(500),
            Value::Text("high".into()),
        ];

        assert_eq!(compiled.resolve(&cols, &row, 0), Some(HighlightColor::Red));
        assert_eq!(compiled.resolve(&cols, &row, 1), Some(HighlightColor::Red));
        assert_eq!(
            compiled.resolve(&cols, &row, 2),
            Some(HighlightColor::Amber)
        );
        assert_eq!(compiled.resolve(&cols, &row, 99), None);
    }

    #[test]
    fn compile_tinyint1_accepts_boolean_suggestions_and_integers() {
        let cols = vec![
            col("is_active", "tinyint(1)"),
            col("is_verified", "TINYINT(1) UNSIGNED"),
            col("small_code", "tinyint(4)"),
        ];

        for engine in [EngineKind::MySql, EngineKind::MariaDb, EngineKind::Sqlite] {
            for (col_name, val, expected_lit) in [
                ("is_active", "true", "1"),
                ("is_active", "false", "0"),
                ("is_active", "1", "1"),
                ("is_active", "0", "0"),
                ("is_active", "2", "2"),
                ("is_active", "-1", "-1"),
                ("is_verified", "true", "1"),
                ("is_verified", "false", "0"),
            ] {
                let sql = compile_filter_sql(
                    engine,
                    &cols,
                    &[rule(1, col_name, FilterOp::Eq, val)],
                )
                .unwrap_or_else(|e| panic!("{engine:?} {col_name}={val} failed: {e}"))
                .expect("compiled SQL");
                assert!(
                    sql.ends_with(&format!("= {expected_lit}")),
                    "{engine:?} {col_name}={val} -> {sql}"
                );
                assert!(
                    check_filter(engine, AccessMode::ReadOnly, "users", &sql).is_ok(),
                    "{engine:?} check_filter failed: {sql}"
                );
            }
        }

        // Non-boolean tinyint(N) still rejects non-numeric text, and invalid values fail on tinyint(1).
        assert!(
            compile_filter_sql(
                EngineKind::MySql,
                &cols,
                &[rule(1, "small_code", FilterOp::Eq, "true")]
            )
            .is_err()
        );
        assert!(
            compile_filter_sql(
                EngineKind::MySql,
                &cols,
                &[rule(1, "is_active", FilterOp::Eq, "1 OR 1=1")]
            )
            .is_err()
        );
    }

    #[test]
    fn eval_value_and_highlights_use_numeric_and_case_insensitive_text_comparison() {
        // Case-insensitive text matching for Eq/Neq/In/NotIn
        assert!(eval_value(
            &Value::Text("Failed".into()),
            FilterOp::Eq,
            "failed",
            ""
        ));
        assert!(!eval_value(
            &Value::Text("Failed".into()),
            FilterOp::Neq,
            "failed",
            ""
        ));
        assert!(eval_value(
            &Value::Text("Failed".into()),
            FilterOp::In,
            "pending, failed",
            ""
        ));
        assert!(!eval_value(
            &Value::Text("Failed".into()),
            FilterOp::NotIn,
            "pending, failed",
            ""
        ));

        // DECIMAL/NUMERIC strings compare numerically when both parse as finite f64
        assert!(eval_value(
            &Value::Text("1500.00".into()),
            FilterOp::Gte,
            "200",
            ""
        ));
        assert!(!eval_value(
            &Value::Text("50.00".into()),
            FilterOp::Gte,
            "200",
            ""
        ));
        assert!(eval_value(
            &Value::Text("1500.00".into()),
            FilterOp::Eq,
            "1500",
            ""
        ));
        assert!(eval_value(
            &Value::Text(" 75.5 ".into()),
            FilterOp::Between,
            "50",
            "100"
        ));

        // Non-finite numeric strings fall back to case-insensitive text comparison
        assert!(eval_value(
            &Value::Text("NaN".into()),
            FilterOp::Eq,
            "nan",
            ""
        ));

        // CompiledHighlights honors the same rules
        let cols = vec![col("status", "text"), col("total", "decimal(10,2)")];
        let rules = vec![
            HighlightRule {
                id: 1,
                enabled: true,
                column: "status".into(),
                op: FilterOp::Eq,
                value: "failed".into(),
                value_end: String::new(),
                scope: HighlightScope::Cell,
                color: HighlightColor::Red,
            },
            HighlightRule {
                id: 2,
                enabled: true,
                column: "total".into(),
                op: FilterOp::Gte,
                value: "200".into(),
                value_end: String::new(),
                scope: HighlightScope::Cell,
                color: HighlightColor::Amber,
            },
        ];
        let compiled = CompiledHighlights::compile(&rules);
        let high_row = vec![
            Value::Text("Failed".into()),
            Value::Text("1500.00".into()),
        ];
        let low_row = vec![Value::Text("Ok".into()), Value::Text("50.00".into())];
        assert_eq!(
            compiled.resolve(&cols, &high_row, 0),
            Some(HighlightColor::Red)
        );
        assert_eq!(
            compiled.resolve(&cols, &high_row, 1),
            Some(HighlightColor::Amber)
        );
        assert_eq!(compiled.resolve(&cols, &low_row, 0), None);
        assert_eq!(compiled.resolve(&cols, &low_row, 1), None);
    }

    #[test]
    fn compile_handles_duckdb_mssql_clickhouse_and_rejects_non_sql() {
        let cols = vec![
            col("name", "text"),
            col("active", "boolean"),
        ];
        let rules = vec![
            rule(1, "name", FilterOp::Contains, "ada"),
            rule(2, "active", FilterOp::Eq, "true"),
        ];

        let dk = compile_filter_sql(EngineKind::DuckDb, &cols, &rules)
            .unwrap()
            .unwrap();
        assert!(dk.contains("ILIKE '%ada%'"), "{dk}");
        assert!(dk.contains("\"active\" = TRUE"), "{dk}");

        let ms = compile_filter_sql(EngineKind::MsSql, &cols, &rules)
            .unwrap()
            .unwrap();
        assert!(ms.contains("LOWER(CAST([name] AS TEXT)) LIKE LOWER('%ada%')"), "{ms}");
        assert!(ms.contains("[active] = 1"), "{ms}");

        let ch = compile_filter_sql(EngineKind::ClickHouse, &cols, &rules)
            .unwrap()
            .unwrap();
        assert!(ch.contains("LOWER(CAST(`name` AS TEXT)) LIKE LOWER('%ada%')"), "{ch}");
        assert!(ch.contains("`active` = TRUE"), "{ch}");

        assert!(compile_filter_sql(EngineKind::MongoDb, &cols, &rules).is_err());
        assert!(compile_filter_sql(EngineKind::Redis, &cols, &rules).is_err());

        let wave2_rules = vec![
            rule(1, "name", FilterOp::Regex, "^a.*"),
            rule(2, "active", FilterOp::Eq, "true"),
        ];
        for engine in [
            EngineKind::Trino,
            EngineKind::Presto,
            EngineKind::Druid,
            EngineKind::Pinot,
        ] {
            let sql = compile_filter_sql(engine, &cols, &wave2_rules)
                .unwrap()
                .unwrap();
            assert!(
                sql.contains("REGEXP_LIKE(CAST(\"name\" AS VARCHAR), '^a.*')"),
                "{engine:?}: {sql}"
            );
            assert!(sql.contains("\"active\" = TRUE"), "{engine:?}: {sql}");
        }
    }
}
