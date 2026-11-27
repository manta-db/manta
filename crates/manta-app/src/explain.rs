//! EXPLAIN for the Query editor: wraps one read statement in the engine's EXPLAIN form, runs it
//! through the read path only, and turns the engine's answer into one plan tree:
//!
//! - PostgreSQL: `EXPLAIN (FORMAT JSON)` (with `ANALYZE, BUFFERS` when analyzing);
//! - MySQL: `EXPLAIN FORMAT=TREE` / `EXPLAIN ANALYZE` (indented `->` text);
//! - MariaDB: classic tabular `EXPLAIN` (one flat node per table);
//! - SQLite: `EXPLAIN QUERY PLAN` (`id`/`parent`/`detail` rows).

use manta_core::classifier::{QueryClassifier, StatementKind};
use manta_core::connection::{AccessMode, EngineKind};
use manta_core::driver::{DriverAdapter, QueryResult, Value};
use manta_core::policy::{ExecutionIntent, check_execution};
use serde_json::Value as Json;

/// One operation of a plan.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct PlanNode {
    /// `Seq Scan on users`, `Table scan on t`, `SCAN users`…
    pub title: String,
    /// Estimates and measurements, e.g. `cost 0.00..35.50`, `rows 2550`.
    pub metrics: Vec<String>,
    /// Conditions and notes, e.g. `Filter: (id = 1)`.
    pub details: Vec<String>,
    /// Share (0..=1) of the whole plan spent in this node itself, when the engine reports it.
    pub weight: Option<f64>,
    /// How much attention the node deserves (set by [`parse_plan`]).
    pub severity: Severity,
    pub children: Vec<PlanNode>,
}

/// How much attention a plan node deserves: from its share of the plan where the engine
/// reports cost or time (PostgreSQL), otherwise from tell-tale operations (full scans,
/// temporary tables, filesorts).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Severity {
    /// Nothing to judge by.
    #[default]
    Neutral,
    Low,
    Medium,
    High,
}

/// Shares from which a node is [`Severity::Medium`] / [`Severity::High`].
const MEDIUM_SHARE: f64 = 0.10;
const HIGH_SHARE: f64 = 0.30;

fn rate(engine: EngineKind, node: &mut PlanNode) {
    node.severity = match node.weight {
        Some(w) if w >= HIGH_SHARE => Severity::High,
        Some(w) if w >= MEDIUM_SHARE => Severity::Medium,
        Some(_) => Severity::Low,
        None if engine == EngineKind::Postgres => Severity::Neutral,
        None => {
            let title = node.title.as_str();
            let upper = title.to_uppercase();
            let suspicious = match engine {
                EngineKind::Sqlite => {
                    (upper.starts_with("SCAN ") && !upper.contains(" USING "))
                        || upper.starts_with("USE TEMP B-TREE")
                }
                _ => {
                    upper.starts_with("TABLE SCAN")
                        || upper.contains("TEMPORARY")
                        || upper.ends_with("· ALL")
                        || node.details.iter().any(|d| {
                            let d = d.to_uppercase();
                            d.contains("USING TEMPORARY") || d.contains("USING FILESORT")
                        })
                }
            };
            if suspicious {
                Severity::Medium
            } else {
                Severity::Low
            }
        }
    };
    for child in &mut node.children {
        rate(engine, child);
    }
}

/// A parsed plan: its top-level operations and an optional summary line.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Plan {
    pub roots: Vec<PlanNode>,
    /// `Planning 0.1 ms · Execution 2.3 ms` (PostgreSQL ANALYZE).
    pub summary: Option<String>,
    /// The engine's own output, as text (pretty JSON for PostgreSQL; tab-separated rows with
    /// a header line for tabular output).
    pub raw: String,
    /// The engine's own output when it is a table (several columns), shown as a grid.
    pub table: Option<QueryResult>,
}

/// A plan node placed in the diagram: its box's top-left corner and its parent's index.
pub struct Placed<'a> {
    pub node: &'a PlanNode,
    pub x: f32,
    pub y: f32,
    pub parent: Option<usize>,
}

/// The plan laid out top-down: leaves left to right, each parent centred over its children.
pub struct Diagram<'a> {
    pub boxes: Vec<Placed<'a>>,
    pub width: f32,
    pub height: f32,
}

/// Lays `plan` out with boxes of `box_w` × `box_h`, `h_gap` between neighbours and `v_gap`
/// between levels. Several top-level nodes sit side by side.
pub fn diagram(plan: &Plan, box_w: f32, box_h: f32, h_gap: f32, v_gap: f32) -> Diagram<'_> {
    fn place<'a>(
        node: &'a PlanNode,
        depth: usize,
        parent: Option<usize>,
        next_x: &mut f32,
        dims: (f32, f32, f32, f32),
        out: &mut Vec<Placed<'a>>,
    ) -> f32 {
        let (box_w, box_h, h_gap, v_gap) = dims;
        let index = out.len();
        out.push(Placed {
            node,
            x: 0.,
            y: depth as f32 * (box_h + v_gap),
            parent,
        });
        let x = if node.children.is_empty() {
            let x = *next_x;
            *next_x += box_w + h_gap;
            x
        } else {
            let xs: Vec<f32> = node
                .children
                .iter()
                .map(|c| place(c, depth + 1, Some(index), next_x, dims, out))
                .collect();
            (xs[0] + xs[xs.len() - 1]) / 2.
        };
        out[index].x = x;
        x
    }
    let mut boxes = Vec::new();
    let mut next_x = 0.;
    for root in &plan.roots {
        place(
            root,
            0,
            None,
            &mut next_x,
            (box_w, box_h, h_gap, v_gap),
            &mut boxes,
        );
    }
    let width = boxes.iter().map(|b| b.x + box_w).fold(0., f32::max);
    let height = boxes.iter().map(|b| b.y + box_h).fold(0., f32::max);
    Diagram {
        boxes,
        width,
        height,
    }
}

/// One visible line of a plan: the node and its depth.
pub struct PlanRow<'a> {
    pub depth: usize,
    pub node: &'a PlanNode,
    /// The node with the largest weight (where most of the time or cost goes).
    pub hottest: bool,
}

impl Plan {
    /// Every node in display order (depth first).
    pub fn rows(&self) -> Vec<PlanRow<'_>> {
        fn walk<'a>(node: &'a PlanNode, depth: usize, out: &mut Vec<PlanRow<'a>>) {
            out.push(PlanRow {
                depth,
                node,
                hottest: false,
            });
            for child in &node.children {
                walk(child, depth + 1, out);
            }
        }
        let mut out = Vec::new();
        for root in &self.roots {
            walk(root, 0, &mut out);
        }
        let hottest = out
            .iter()
            .enumerate()
            .filter_map(|(i, r)| r.node.weight.map(|w| (i, w)))
            .filter(|(_, w)| *w > 0.0)
            .max_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(i, _)| i);
        if let Some(i) = hottest {
            out[i].hottest = true;
        }
        out
    }
}

fn strip_word<'a>(s: &'a str, word: &str) -> Option<&'a str> {
    let head = s.get(..word.len())?;
    let rest = &s[word.len()..];
    (head.eq_ignore_ascii_case(word)
        && !rest.starts_with(|c: char| c.is_alphanumeric() || c == '_'))
    .then_some(rest)
}

/// When `sql` starts with an EXPLAIN prefix (`EXPLAIN QUERY PLAN`, `EXPLAIN ANALYZE`,
/// `EXPLAIN (ANALYZE, FORMAT JSON)`, `EXPLAIN FORMAT=TREE`…): the statement after it and
/// whether the prefix asked for ANALYZE.
pub fn strip_explain(sql: &str) -> Option<(&str, bool)> {
    let mut rest = strip_word(sql.trim_start(), "explain")?;
    let mut analyze = false;
    loop {
        rest = rest.trim_start();
        if let Some(inner) = rest.strip_prefix('(') {
            let close = inner.find(')')?;
            analyze |= inner[..close].split(',').any(|option| {
                let mut words = option.split_whitespace();
                words
                    .next()
                    .is_some_and(|w| w.eq_ignore_ascii_case("analyze"))
                    && !words.next().is_some_and(|v| {
                        ["false", "off", "0"]
                            .iter()
                            .any(|f| v.eq_ignore_ascii_case(f))
                    })
            });
            rest = &inner[close + 1..];
        } else if let Some(r) =
            strip_word(rest, "query").and_then(|r| strip_word(r.trim_start(), "plan"))
        {
            rest = r;
        } else if let Some(r) = strip_word(rest, "analyze") {
            analyze = true;
            rest = r;
        } else if let Some(r) = ["verbose", "extended", "partitions"]
            .iter()
            .find_map(|w| strip_word(rest, w))
        {
            rest = r;
        } else if let Some(r) = strip_word(rest, "format") {
            let r = r.trim_start();
            let r = r.strip_prefix('=').unwrap_or(r).trim_start();
            let end = r
                .find(|c: char| !(c.is_alphanumeric() || c == '_'))
                .unwrap_or(r.len());
            rest = &r[end..];
        } else {
            return Some((rest, analyze));
        }
    }
}

/// Whether the engine can EXPLAIN with real measurements (it runs the query, read-only).
pub fn supports_analyze(engine: EngineKind) -> bool {
    matches!(engine, EngineKind::Postgres | EngineKind::MySql)
}

/// The EXPLAIN statement for `sql`: exactly one read-only statement (trailing `;` dropped).
pub fn explain_sql(engine: EngineKind, sql: &str, analyze: bool) -> Result<String, String> {
    let sql = sql
        .trim()
        .trim_end_matches(|c: char| c == ';' || c.is_whitespace());
    let class = QueryClassifier::classify(engine, sql);
    if class.statement_count != 1 {
        return Err("Explain needs exactly one statement (select it first)".into());
    }
    if class.kind != StatementKind::Read {
        return Err("Explain works on read queries only".into());
    }
    let analyze = analyze && supports_analyze(engine);
    Ok(match engine {
        EngineKind::Postgres if analyze => format!("EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) {sql}"),
        EngineKind::Postgres => format!("EXPLAIN (FORMAT JSON) {sql}"),
        EngineKind::MySql if analyze => format!("EXPLAIN ANALYZE {sql}"),
        EngineKind::MySql => format!("EXPLAIN FORMAT=TREE {sql}"),
        EngineKind::Sqlite => format!("EXPLAIN QUERY PLAN {sql}"),
        _ => format!("EXPLAIN {sql}"),
    })
}

/// Explains `sql` through the read path only (never the write fallback of a normal run).
pub async fn run_explain(
    driver: &dyn DriverAdapter,
    engine: EngineKind,
    access: AccessMode,
    database: &str,
    sql: &str,
    analyze: bool,
) -> Result<Plan, String> {
    let explain = explain_sql(engine, sql, analyze)?;
    check_execution(engine, access, ExecutionIntent::Read, &explain).map_err(|e| e.to_string())?;
    let result = driver
        .execute_read(database, &explain, None)
        .await
        .map_err(|e| e.to_string())?;
    parse_plan(engine, &result)
}

/// Turns an EXPLAIN result of `engine` into a plan, with each node rated and the raw output.
pub fn parse_plan(engine: EngineKind, result: &QueryResult) -> Result<Plan, String> {
    let mut plan = parse_nodes(engine, result)?;
    for root in &mut plan.roots {
        rate(engine, root);
    }
    plan.raw = raw_text(result);
    plan.table = (result.columns.len() > 1).then(|| result.clone());
    Ok(plan)
}

/// One cell (PostgreSQL JSON pretty-printed, MySQL tree text) as is; several cells as a
/// tab-separated table with a header line (pastes as columns into a spreadsheet).
fn raw_text(result: &QueryResult) -> String {
    if let ([_], [row]) = (result.columns.as_slice(), result.rows.as_slice()) {
        return match &row[0] {
            Value::Json(j) => serde_json::to_string_pretty(j).unwrap_or_else(|_| j.to_string()),
            other => {
                let text = cell_text(other);
                serde_json::from_str::<Json>(&text)
                    .ok()
                    .and_then(|j| serde_json::to_string_pretty(&j).ok())
                    .unwrap_or(text)
            }
        };
    }
    let mut lines = vec![
        result
            .columns
            .iter()
            .map(|c| c.name.as_str())
            .collect::<Vec<_>>()
            .join("\t"),
    ];
    lines.extend(
        result
            .rows
            .iter()
            .map(|row| row.iter().map(cell_text).collect::<Vec<_>>().join("\t")),
    );
    lines.join("\n")
}

fn parse_nodes(engine: EngineKind, result: &QueryResult) -> Result<Plan, String> {
    match engine {
        EngineKind::Postgres => parse_postgres(&first_cell_text(result)?),
        // Classic `EXPLAIN` (no FORMAT=TREE) is tabular.
        EngineKind::MySql if column(result, "select_type").is_some() => Ok(parse_tabular(result)),
        EngineKind::MySql => parse_mysql_tree(&first_cell_text(result)?),
        EngineKind::Sqlite => parse_sqlite(result),
        _ => Ok(parse_tabular(result)),
    }
}

fn cell_text(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::Text(s) => s.clone(),
        Value::Bytes(b) => String::from_utf8_lossy(b).into_owned(),
        Value::Json(j) => j.to_string(),
        other => other.to_string(),
    }
}

fn first_cell_text(result: &QueryResult) -> Result<String, String> {
    result
        .rows
        .first()
        .and_then(|row| row.first())
        .map(cell_text)
        .ok_or_else(|| "The database returned no plan".to_string())
}

fn num(node: &Json, key: &str) -> Option<f64> {
    node.get(key).and_then(Json::as_f64)
}

fn fmt_num(v: f64) -> String {
    if v.fract() == 0.0 && v.abs() < 1e15 {
        format!("{v:.0}")
    } else {
        format!("{v:.2}")
    }
}

fn parse_postgres(text: &str) -> Result<Plan, String> {
    let json: Json =
        serde_json::from_str(text).map_err(|e| format!("Unreadable PostgreSQL plan: {e}"))?;
    let top = json.get(0).unwrap_or(&json);
    let root = top
        .get("Plan")
        .ok_or_else(|| "Unreadable PostgreSQL plan: no \"Plan\"".to_string())?;
    let analyzed = root.get("Actual Total Time").is_some();
    // Measured time when analyzed, estimated cost otherwise.
    let inclusive = |n: &Json| -> f64 {
        if analyzed {
            num(n, "Actual Total Time").unwrap_or(0.0) * num(n, "Actual Loops").unwrap_or(1.0)
        } else {
            num(n, "Total Cost").unwrap_or(0.0)
        }
    };
    let total = inclusive(root);
    fn build(n: &Json, total: f64, inclusive: &dyn Fn(&Json) -> f64) -> PlanNode {
        let children: Vec<&Json> = n
            .get("Plans")
            .and_then(Json::as_array)
            .map(|a| a.iter().collect())
            .unwrap_or_default();
        let own = (inclusive(n) - children.iter().map(|c| inclusive(c)).sum::<f64>()).max(0.0);
        let s = |key: &str| n.get(key).and_then(Json::as_str);
        let mut title = s("Node Type").unwrap_or("?").to_string();
        if let Some(join) = s("Join Type").filter(|j| *j != "Inner") {
            title.push_str(&format!(" ({join})"));
        }
        if let Some(index) = s("Index Name") {
            title.push_str(&format!(" using {index}"));
        }
        if let Some(rel) = s("Relation Name") {
            title.push_str(&format!(" on {rel}"));
            if let Some(alias) = s("Alias").filter(|a| *a != rel) {
                title.push_str(&format!(" {alias}"));
            }
        }
        let mut metrics = Vec::new();
        if let (Some(a), Some(b)) = (num(n, "Startup Cost"), num(n, "Total Cost")) {
            metrics.push(format!("cost {a:.2}..{b:.2}"));
        }
        if let Some(rows) = num(n, "Plan Rows") {
            metrics.push(format!("est. rows {}", fmt_num(rows)));
        }
        if let (Some(a), Some(b)) = (num(n, "Actual Startup Time"), num(n, "Actual Total Time")) {
            metrics.push(format!("actual {a:.3}..{b:.3} ms"));
        }
        if let Some(rows) = num(n, "Actual Rows") {
            let loops = num(n, "Actual Loops").unwrap_or(1.0);
            metrics.push(if loops > 1.0 {
                format!("rows {} × {} loops", fmt_num(rows), fmt_num(loops))
            } else {
                format!("rows {}", fmt_num(rows))
            });
        }
        let mut details = Vec::new();
        for key in [
            "Index Cond",
            "Recheck Cond",
            "Filter",
            "Join Filter",
            "Hash Cond",
            "Merge Cond",
        ] {
            if let Some(v) = s(key) {
                details.push(format!("{key}: {v}"));
            }
        }
        for key in ["Sort Key", "Group Key"] {
            if let Some(keys) = n.get(key).and_then(Json::as_array) {
                let keys: Vec<&str> = keys.iter().filter_map(Json::as_str).collect();
                details.push(format!("{key}: {}", keys.join(", ")));
            }
        }
        if let Some(removed) = num(n, "Rows Removed by Filter").filter(|r| *r > 0.0) {
            details.push(format!("Rows removed by filter: {}", fmt_num(removed)));
        }
        PlanNode {
            title,
            metrics,
            details,
            weight: (total > 0.0).then(|| own / total),
            children: children
                .into_iter()
                .map(|c| build(c, total, inclusive))
                .collect(),
            ..Default::default()
        }
    }
    let summary = match (num(top, "Planning Time"), num(top, "Execution Time")) {
        (Some(p), Some(e)) => Some(format!("Planning {p:.3} ms · Execution {e:.3} ms")),
        _ => None,
    };
    Ok(Plan {
        roots: vec![build(root, total, &inclusive)],
        summary,
        ..Default::default()
    })
}

/// MySQL `FORMAT=TREE` / `EXPLAIN ANALYZE`: one `-> operation  (metrics)` line per node,
/// indented four spaces per level.
fn parse_mysql_tree(text: &str) -> Result<Plan, String> {
    // Stack of (depth, node) still open.
    let mut stack: Vec<(usize, PlanNode)> = Vec::new();
    let mut roots = Vec::new();
    fn close(stack: &mut Vec<(usize, PlanNode)>, roots: &mut Vec<PlanNode>, depth: usize) {
        while stack.last().is_some_and(|(d, _)| *d >= depth) {
            let (_, node) = stack.pop().expect("non-empty");
            match stack.last_mut() {
                Some((_, parent)) => parent.children.push(node),
                None => roots.push(node),
            }
        }
    }
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        let indent = line.len() - line.trim_start().len();
        let Some(rest) = line.trim_start().strip_prefix("->") else {
            // A continuation line belongs to the node above it.
            if let Some((_, node)) = stack.last_mut() {
                node.details.push(line.trim().to_string());
            }
            continue;
        };
        let depth = indent / 4;
        close(&mut stack, &mut roots, depth);
        let rest = rest.trim();
        let (title, metrics) = match rest.find("  (") {
            Some(i) => (&rest[..i], parenthesized(&rest[i..])),
            None => (rest, Vec::new()),
        };
        stack.push((
            depth,
            PlanNode {
                title: title.trim().to_string(),
                metrics,
                ..Default::default()
            },
        ));
    }
    close(&mut stack, &mut roots, 0);
    if roots.is_empty() {
        return Err("The database returned no plan".into());
    }
    Ok(Plan {
        roots,
        ..Default::default()
    })
}

/// `(cost=0.35 rows=1) (actual time=…)` → `["cost=0.35 rows=1", "actual time=…"]`.
fn parenthesized(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut depth = 0usize;
    let mut current = String::new();
    for c in text.chars() {
        match c {
            '(' => {
                if depth > 0 {
                    current.push(c);
                }
                depth += 1;
            }
            ')' if depth > 0 => {
                depth -= 1;
                if depth == 0 {
                    out.push(std::mem::take(&mut current).trim().to_string());
                } else {
                    current.push(c);
                }
            }
            _ if depth > 0 => current.push(c),
            _ => {}
        }
    }
    out
}

fn column(result: &QueryResult, name: &str) -> Option<usize> {
    result
        .columns
        .iter()
        .position(|c| c.name.eq_ignore_ascii_case(name))
}

/// SQLite `EXPLAIN QUERY PLAN`: rows of `id`, `parent`, `detail`; parent 0 is the top.
fn parse_sqlite(result: &QueryResult) -> Result<Plan, String> {
    let (Some(id), Some(parent), Some(detail)) = (
        column(result, "id"),
        column(result, "parent"),
        column(result, "detail"),
    ) else {
        return Err("Unreadable SQLite plan".into());
    };
    let int = |v: &Value| match v {
        Value::Int(i) => *i,
        other => cell_text(other).parse().unwrap_or(0),
    };
    let rows: Vec<(i64, i64, String)> = result
        .rows
        .iter()
        .map(|r| (int(&r[id]), int(&r[parent]), cell_text(&r[detail])))
        .collect();
    fn children_of(rows: &[(i64, i64, String)], parent: i64, depth: usize) -> Vec<PlanNode> {
        if depth > 64 {
            return Vec::new();
        }
        rows.iter()
            .filter(|(_, p, _)| *p == parent)
            .map(|(id, _, detail)| PlanNode {
                title: detail.clone(),
                children: children_of(rows, *id, depth + 1),
                ..Default::default()
            })
            .collect()
    }
    let roots = children_of(&rows, 0, 0);
    if roots.is_empty() {
        return Err("The database returned no plan".into());
    }
    Ok(Plan {
        roots,
        ..Default::default()
    })
}

/// Classic tabular EXPLAIN (MariaDB): one flat node per row.
fn parse_tabular(result: &QueryResult) -> Plan {
    let get = |row: &[Value], name: &str| {
        column(result, name)
            .map(|i| cell_text(&row[i]))
            .filter(|s| !s.is_empty() && s != "NULL")
    };
    let roots = result
        .rows
        .iter()
        .map(|row| {
            let mut title = get(row, "select_type").unwrap_or_default();
            if let Some(table) = get(row, "table") {
                title = format!("{title} {table}").trim().to_string();
            }
            if let Some(access) = get(row, "type") {
                title.push_str(&format!(" · {access}"));
            }
            let metrics = [("key", "key"), ("rows", "rows"), ("filtered", "filtered")]
                .into_iter()
                .filter_map(|(col, label)| get(row, col).map(|v| format!("{label} {v}")))
                .collect();
            let details = get(row, "Extra").into_iter().collect();
            PlanNode {
                title,
                metrics,
                details,
                ..Default::default()
            }
        })
        .collect();
    Plan {
        roots,
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use manta_core::driver::ColumnInfo;

    fn result(columns: &[&str], rows: Vec<Vec<Value>>) -> QueryResult {
        QueryResult {
            columns: columns
                .iter()
                .map(|c| ColumnInfo {
                    name: c.to_string(),
                    data_type: String::new(),
                    nullable: true,
                    is_primary_key: false,
                    default_value: None,
                })
                .collect(),
            rows,
            ..Default::default()
        }
    }

    #[test]
    fn wraps_one_read_statement_per_engine() {
        let sql = "select * from t where a = 1;; ";
        assert_eq!(
            explain_sql(EngineKind::Postgres, sql, false).unwrap(),
            "EXPLAIN (FORMAT JSON) select * from t where a = 1"
        );
        assert_eq!(
            explain_sql(EngineKind::Postgres, sql, true).unwrap(),
            "EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) select * from t where a = 1"
        );
        assert_eq!(
            explain_sql(EngineKind::MySql, sql, false).unwrap(),
            "EXPLAIN FORMAT=TREE select * from t where a = 1"
        );
        assert_eq!(
            explain_sql(EngineKind::MySql, sql, true).unwrap(),
            "EXPLAIN ANALYZE select * from t where a = 1"
        );
        // No ANALYZE where the engine has none.
        assert_eq!(
            explain_sql(EngineKind::MariaDb, sql, true).unwrap(),
            "EXPLAIN select * from t where a = 1"
        );
        assert_eq!(
            explain_sql(EngineKind::Sqlite, sql, true).unwrap(),
            "EXPLAIN QUERY PLAN select * from t where a = 1"
        );
    }

    #[test]
    fn strips_explain_prefixes() {
        let s = |sql| strip_explain(sql);
        assert_eq!(s("explain query plan select 1"), Some(("select 1", false)));
        assert_eq!(s("  EXPLAIN SELECT 1"), Some(("SELECT 1", false)));
        assert_eq!(s("EXPLAIN ANALYZE select 1"), Some(("select 1", true)));
        assert_eq!(
            s("EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) select 1"),
            Some(("select 1", true))
        );
        assert_eq!(
            s("EXPLAIN (ANALYZE false, COSTS) select 1"),
            Some(("select 1", false))
        );
        assert_eq!(s("explain format=tree select 1"), Some(("select 1", false)));
        assert_eq!(
            s("EXPLAIN FORMAT = JSON select 1"),
            Some(("select 1", false))
        );
        assert_eq!(s("EXPLAIN VERBOSE select 1"), Some(("select 1", false)));
        assert_eq!(s("explained_view"), None);
        assert_eq!(s("select 'explain'"), None);
    }

    #[test]
    fn mysql_classic_explain_is_tabular() {
        let r = result(
            &["id", "select_type", "table", "type"],
            vec![vec![
                Value::Int(1),
                Value::Text("SIMPLE".into()),
                Value::Text("t".into()),
                Value::Text("ALL".into()),
            ]],
        );
        let plan = parse_plan(EngineKind::MySql, &r).unwrap();
        assert_eq!(plan.roots[0].title, "SIMPLE t · ALL");
    }

    fn leaf(title: &str) -> PlanNode {
        PlanNode {
            title: title.into(),
            ..Default::default()
        }
    }

    #[test]
    fn diagram_centres_parents_over_children() {
        let plan = Plan {
            roots: vec![PlanNode {
                children: vec![
                    leaf("a"),
                    PlanNode {
                        children: vec![leaf("b")],
                        ..leaf("hash")
                    },
                ],
                ..leaf("join")
            }],
            ..Default::default()
        };
        let d = diagram(&plan, 100., 50., 20., 30.);
        let at: Vec<_> = d
            .boxes
            .iter()
            .map(|b| (b.node.title.as_str(), b.x, b.y, b.parent))
            .collect();
        assert_eq!(
            at,
            [
                ("join", 60., 0., None),
                ("a", 0., 80., Some(0)),
                ("hash", 120., 80., Some(0)),
                ("b", 120., 160., Some(2)),
            ]
        );
        assert_eq!((d.width, d.height), (220., 210.));
        // Top-level siblings (SQLite) sit side by side.
        let flat = Plan {
            roots: vec![leaf("x"), leaf("y")],
            ..Default::default()
        };
        let d = diagram(&flat, 100., 50., 20., 30.);
        assert_eq!((d.boxes[1].x, d.width, d.height), (120., 220., 50.));
    }

    #[test]
    fn severity_from_share_or_operations() {
        let r = result(
            &["QUERY PLAN"],
            vec![vec![Value::Json(serde_json::from_str(PG_ANALYZE).unwrap())]],
        );
        let plan = parse_plan(EngineKind::Postgres, &r).unwrap();
        let join = &plan.roots[0];
        // Shares: join 0.125, seq scan 0.75, index scan 0.125.
        assert_eq!(join.severity, Severity::Medium);
        assert_eq!(join.children[0].severity, Severity::High);
        assert!(plan.raw.contains("\"Node Type\": \"Hash Join\""));
        assert_eq!(plan.table, None);

        let sqlite = result(
            &["id", "parent", "notused", "detail"],
            [
                "SCAN e",
                "SEARCH u USING INTEGER PRIMARY KEY (rowid=?)",
                "SCAN t USING INDEX i",
                "USE TEMP B-TREE FOR ORDER BY",
            ]
            .iter()
            .enumerate()
            .map(|(i, d)| {
                vec![
                    Value::Int(i as i64 + 1),
                    Value::Int(0),
                    Value::Int(0),
                    Value::Text(d.to_string()),
                ]
            })
            .collect(),
        );
        let plan = parse_plan(EngineKind::Sqlite, &sqlite).unwrap();
        let rated: Vec<_> = plan.roots.iter().map(|n| n.severity).collect();
        assert_eq!(
            rated,
            [
                Severity::Medium,
                Severity::Low,
                Severity::Low,
                Severity::Medium
            ]
        );
        assert!(
            plan.raw
                .starts_with("id\tparent\tnotused\tdetail\n1\t0\t0\tSCAN e")
        );
        assert_eq!(plan.table.as_ref().map(|t| t.rows.len()), Some(4));
    }

    #[test]
    fn rejects_writes_and_batches() {
        assert!(explain_sql(EngineKind::Postgres, "delete from t", false).is_err());
        assert!(explain_sql(EngineKind::Postgres, "select 1; select 2", false).is_err());
        assert!(explain_sql(EngineKind::Sqlite, "", false).is_err());
    }

    const PG_ANALYZE: &str = r#"[{"Plan": {"Node Type": "Hash Join", "Join Type": "Left",
        "Startup Cost": 1.0, "Total Cost": 10.0, "Plan Rows": 100,
        "Actual Startup Time": 0.1, "Actual Total Time": 4.0, "Actual Rows": 90, "Actual Loops": 1,
        "Hash Cond": "(o.user_id = u.id)",
        "Plans": [
          {"Node Type": "Seq Scan", "Relation Name": "orders", "Alias": "o",
           "Startup Cost": 0.0, "Total Cost": 5.0, "Plan Rows": 100,
           "Actual Startup Time": 0.01, "Actual Total Time": 3.0, "Actual Rows": 100,
           "Actual Loops": 1, "Filter": "(total > 10)", "Rows Removed by Filter": 5},
          {"Node Type": "Index Scan", "Index Name": "users_pkey", "Relation Name": "users",
           "Alias": "users", "Startup Cost": 0.0, "Total Cost": 2.0, "Plan Rows": 1,
           "Actual Startup Time": 0.01, "Actual Total Time": 0.1, "Actual Rows": 1,
           "Actual Loops": 5}
        ]}, "Planning Time": 0.2, "Execution Time": 4.1}]"#;

    #[test]
    fn postgres_json_with_analyze() {
        let r = result(
            &["QUERY PLAN"],
            vec![vec![Value::Json(serde_json::from_str(PG_ANALYZE).unwrap())]],
        );
        let plan = parse_plan(EngineKind::Postgres, &r).unwrap();
        assert_eq!(
            plan.summary.as_deref(),
            Some("Planning 0.200 ms · Execution 4.100 ms")
        );
        let rows = plan.rows();
        let titles: Vec<_> = rows
            .iter()
            .map(|r| (r.depth, r.node.title.as_str()))
            .collect();
        assert_eq!(
            titles,
            [
                (0, "Hash Join (Left)"),
                (1, "Seq Scan on orders o"),
                (1, "Index Scan using users_pkey on users"),
            ]
        );
        let join = &plan.roots[0];
        assert_eq!(join.details, ["Hash Cond: (o.user_id = u.id)"]);
        assert!(join.metrics.contains(&"rows 90".to_string()));
        let scan = &join.children[0];
        assert_eq!(
            scan.details,
            ["Filter: (total > 10)", "Rows removed by filter: 5"]
        );
        let index = &join.children[1];
        assert!(index.metrics.contains(&"rows 1 × 5 loops".to_string()));
        // Self time: join 4 - 3 - 0.5 = 0.5; scan 3; index 0.1 × 5 = 0.5.
        assert!((scan.weight.unwrap() - 0.75).abs() < 1e-9);
        assert!((join.weight.unwrap() - 0.125).abs() < 1e-9);
        assert!(rows[1].hottest && !rows[0].hottest && !rows[2].hottest);
    }

    #[test]
    fn postgres_text_cell_without_analyze_weighs_cost() {
        let json = r#"[{"Plan": {"Node Type": "Limit", "Startup Cost": 0, "Total Cost": 4,
            "Plan Rows": 1, "Plans": [{"Node Type": "Seq Scan", "Relation Name": "t",
            "Startup Cost": 0, "Total Cost": 3, "Plan Rows": 10}]}}]"#;
        let r = result(&["QUERY PLAN"], vec![vec![Value::Text(json.into())]]);
        let plan = parse_plan(EngineKind::Postgres, &r).unwrap();
        assert_eq!(plan.summary, None);
        assert_eq!(plan.roots[0].metrics, ["cost 0.00..4.00", "est. rows 1"]);
        assert_eq!(plan.roots[0].children[0].weight, Some(0.75));
        assert!(parse_plan(EngineKind::Postgres, &result(&["x"], vec![])).is_err());
    }

    #[test]
    fn mysql_tree_text() {
        let text = "-> Nested loop inner join  (cost=1.2 rows=2) (actual time=0.1..0.2 rows=2 loops=1)\n    -> Filter: (t.a = 1)  (cost=0.5 rows=1)\n        -> Table scan on t  (cost=0.5 rows=3)\n    -> Index lookup on u using PRIMARY (id=t.u)  (cost=0.3 rows=1)\n";
        let r = result(&["EXPLAIN"], vec![vec![Value::Text(text.into())]]);
        let plan = parse_plan(EngineKind::MySql, &r).unwrap();
        let rows: Vec<_> = plan
            .rows()
            .iter()
            .map(|r| (r.depth, r.node.title.clone()))
            .collect();
        assert_eq!(
            rows,
            [
                (0, "Nested loop inner join".to_string()),
                (1, "Filter: (t.a = 1)".to_string()),
                (2, "Table scan on t".to_string()),
                (1, "Index lookup on u using PRIMARY (id=t.u)".to_string()),
            ]
        );
        assert_eq!(
            plan.roots[0].metrics,
            ["cost=1.2 rows=2", "actual time=0.1..0.2 rows=2 loops=1"]
        );
    }

    #[test]
    fn sqlite_query_plan_rows() {
        let r = result(
            &["id", "parent", "notused", "detail"],
            vec![
                vec![
                    Value::Int(2),
                    Value::Int(0),
                    Value::Int(0),
                    Value::Text("SCAN o".into()),
                ],
                vec![
                    Value::Int(5),
                    Value::Int(0),
                    Value::Int(0),
                    Value::Text("SEARCH u USING INTEGER PRIMARY KEY (rowid=?)".into()),
                ],
                vec![
                    Value::Int(7),
                    Value::Int(5),
                    Value::Int(0),
                    Value::Text("child".into()),
                ],
            ],
        );
        let plan = parse_plan(EngineKind::Sqlite, &r).unwrap();
        let rows: Vec<_> = plan
            .rows()
            .iter()
            .map(|r| (r.depth, r.node.title.clone()))
            .collect();
        assert_eq!(
            rows,
            [
                (0, "SCAN o".to_string()),
                (
                    0,
                    "SEARCH u USING INTEGER PRIMARY KEY (rowid=?)".to_string()
                ),
                (1, "child".to_string()),
            ]
        );
    }

    #[test]
    fn mariadb_tabular_rows() {
        let r = result(
            &["id", "select_type", "table", "type", "key", "rows", "Extra"],
            vec![vec![
                Value::Int(1),
                Value::Text("SIMPLE".into()),
                Value::Text("t".into()),
                Value::Text("ALL".into()),
                Value::Null,
                Value::Int(42),
                Value::Text("Using where".into()),
            ]],
        );
        let plan = parse_plan(EngineKind::MariaDb, &r).unwrap();
        let node = &plan.roots[0];
        assert_eq!(node.title, "SIMPLE t · ALL");
        assert_eq!(node.metrics, ["rows 42"]);
        assert_eq!(node.details, ["Using where"]);
    }
}
