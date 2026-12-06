//! Turns each engine's EXPLAIN output into plan nodes.

use manta_core::connection::EngineKind;
use manta_core::driver::{QueryResult, Value};
use serde_json::Value as Json;

use super::{Plan, PlanNode};

/// One cell (PostgreSQL JSON pretty-printed, MySQL tree text) as is; several cells as a
/// tab-separated table with a header line (pastes as columns into a spreadsheet).
pub(super) fn raw_text(result: &QueryResult) -> String {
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

pub(super) fn parse_nodes(engine: EngineKind, result: &QueryResult) -> Result<Plan, String> {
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
        format!("{v}")
    }
}

/// PostgreSQL node fields shown elsewhere on the card or in the conditions.
const MODELLED: &[&str] = &[
    "Node Type",
    "Join Type",
    "Relation Name",
    "Alias",
    "Index Name",
    "Subplan Name",
    "CTE Name",
    "Function Name",
    "Startup Cost",
    "Total Cost",
    "Plan Rows",
    "Actual Startup Time",
    "Actual Total Time",
    "Actual Rows",
    "Actual Loops",
    "Index Cond",
    "Recheck Cond",
    "Filter",
    "Join Filter",
    "Hash Cond",
    "Merge Cond",
    "Sort Key",
    "Group Key",
    "Rows Removed by Filter",
    "Plans",
];

/// Every field of a PostgreSQL node not in [`MODELLED`], as `Key: value`, sorted by key.
/// Fields that say nothing (0, `false`, empty) are left out; Raw keeps them.
fn leftover_fields(n: &Json) -> Vec<String> {
    fn value(v: &Json) -> String {
        match v {
            Json::String(s) => s.clone(),
            Json::Number(_) => fmt_num(v.as_f64().unwrap_or_default()),
            Json::Array(items) => items.iter().map(value).collect::<Vec<_>>().join(", "),
            other => other.to_string(),
        }
    }
    let mut out: Vec<(&String, String)> = n
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(k, _)| !MODELLED.contains(&k.as_str()))
        .filter(|(_, v)| !says_nothing(v))
        .map(|(k, v)| (k, value(v)))
        .collect();
    out.sort_by(|a, b| a.0.cmp(b.0));
    out.into_iter().map(|(k, v)| format!("{k}: {v}")).collect()
}

fn says_nothing(v: &Json) -> bool {
    match v {
        Json::Null | Json::Bool(false) => true,
        Json::Number(n) => n.as_f64() == Some(0.),
        Json::String(s) => s.is_empty(),
        Json::Array(items) => items.is_empty(),
        _ => false,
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
    /// Elapsed time of one node over all its loops, run by `processes` processes at once
    /// (PostgreSQL reports a per-process average under Gather, with one loop per process).
    fn elapsed_ms(n: &Json, processes: f64) -> Option<f64> {
        let per_loop = num(n, "Actual Total Time")?;
        Some(per_loop * num(n, "Actual Loops").unwrap_or(1.0) / processes)
    }
    /// Measured elapsed time when analyzed, estimated cost otherwise.
    fn inclusive(n: &Json, analyzed: bool, processes: f64) -> f64 {
        if analyzed {
            elapsed_ms(n, processes).unwrap_or(0.0)
        } else {
            num(n, "Total Cost").unwrap_or(0.0)
        }
    }
    /// `processes`: how many processes run `n` (1 outside a Gather). `cap`: the parent's
    /// effective time or cost — a parent that stops early (Limit, Merge Join, Nested Loop
    /// with an empty side) never lets a child cost more than itself. A node's own part is
    /// stored in `weight` here and normalised once the whole tree is built.
    fn build(n: &Json, analyzed: bool, processes: f64, cap: f64) -> PlanNode {
        let children: Vec<&Json> = n
            .get("Plans")
            .and_then(Json::as_array)
            .map(|a| a.iter().collect())
            .unwrap_or_default();
        let gather = matches!(
            n.get("Node Type").and_then(Json::as_str),
            Some("Gather" | "Gather Merge")
        );
        let child_processes = if gather {
            num(n, "Workers Launched")
                .or(num(n, "Workers Planned"))
                .unwrap_or(0.0)
                + 1.0
        } else {
            processes
        };
        let effective = inclusive(n, analyzed, processes).min(cap);
        let own = (effective
            - children
                .iter()
                .map(|c| inclusive(c, analyzed, child_processes).min(effective))
                .sum::<f64>())
        .max(0.0);
        let s = |key: &str| n.get(key).and_then(Json::as_str);
        let mut subject = match (s("Join Type"), s("Relation Name"), s("Index Name")) {
            (Some(join), ..) => Some(join.to_lowercase()),
            (None, Some(rel), index) => {
                let mut subject = rel.to_string();
                if let Some(alias) = s("Alias").filter(|a| *a != rel) {
                    subject.push_str(&format!(" {alias}"));
                }
                if let Some(index) = index {
                    subject.push_str(&format!(" · {index}"));
                }
                Some(subject)
            }
            (None, None, Some(index)) => Some(index.to_string()),
            (None, None, None) => s("CTE Name").or(s("Function Name")).map(str::to_string),
        };
        if let Some(subplan) = s("Subplan Name") {
            subject = Some(match subject {
                Some(rest) => format!("{subplan} · {rest}"),
                None => subplan.to_string(),
            });
        }
        let loops = num(n, "Actual Loops");
        let total_ms = elapsed_ms(n, processes);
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
            op: s("Node Type").unwrap_or("?").to_string(),
            subject,
            cost: num(n, "Startup Cost").zip(num(n, "Total Cost")),
            est_rows: num(n, "Plan Rows"),
            actual_rows: num(n, "Actual Rows"),
            loops,
            total_ms,
            self_ms: analyzed.then_some(own),
            metrics: leftover_fields(n),
            details,
            weight: Some(own),
            children: children
                .into_iter()
                .map(|c| build(c, analyzed, child_processes, effective))
                .collect(),
            ..Default::default()
        }
    }
    let planning_ms = num(top, "Planning Time");
    let execution_ms = num(top, "Execution Time");
    let summary = match (planning_ms, execution_ms) {
        (Some(p), Some(e)) => Some(format!("Planning {p:.3} ms · Execution {e:.3} ms")),
        _ => None,
    };
    let mut root = build(root, analyzed, 1.0, f64::INFINITY);
    // Shares of the sum of every node's own part, so they add up to 100 % even when a parent
    // stops early (a Limit's cost is a fraction of its child's).
    fn own_sum(n: &PlanNode) -> f64 {
        n.weight.unwrap_or(0.0) + n.children.iter().map(own_sum).sum::<f64>()
    }
    fn normalise(n: &mut PlanNode, sum: f64) {
        n.weight = n.weight.filter(|_| sum > 0.0).map(|own| own / sum);
        for child in &mut n.children {
            normalise(child, sum);
        }
    }
    let sum = own_sum(&root);
    normalise(&mut root, sum);
    Ok(Plan {
        roots: vec![root],
        summary,
        planning_ms,
        execution_ms,
        analyzed,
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
        let (title, groups) = match rest.find("  (") {
            Some(i) => (rest[..i].trim(), parenthesized(&rest[i..])),
            None => (rest, Vec::new()),
        };
        let (op, subject) = match title.split_once(" on ") {
            Some((op, subject)) => (op.to_string(), Some(subject.to_string())),
            None => (title.to_string(), None),
        };
        let mut node = PlanNode {
            op,
            subject,
            ..Default::default()
        };
        for group in groups {
            mysql_group(&mut node, &group);
        }
        stack.push((depth, node));
    }
    close(&mut stack, &mut roots, 0);
    if roots.is_empty() {
        return Err("The database returned no plan".into());
    }
    fn has_actual(n: &PlanNode) -> bool {
        n.total_ms.is_some()
            || n.actual_rows.is_some()
            || n.children.iter().any(has_actual)
    }
    let analyzed = roots.iter().any(has_actual);
    Ok(Plan {
        roots,
        analyzed,
        ..Default::default()
    })
}

/// Folds one parenthesised MySQL group into `node`: `cost=… rows=N` gives the estimate (the
/// cost text stays a metric), `actual time=a..b rows=r loops=l` the measurements; anything
/// else is kept as a metric.
fn mysql_group(node: &mut PlanNode, group: &str) {
    let field = |name: &str| {
        group
            .split_whitespace()
            .find_map(|t| t.strip_prefix(name))
            .map(str::to_string)
    };
    if let Some(timing) = group.strip_prefix("actual time=") {
        let loops = field("loops=").and_then(|l| l.parse::<f64>().ok());
        let end = timing
            .split_whitespace()
            .next()
            .and_then(|t| t.split("..").nth(1))
            .and_then(|t| t.parse::<f64>().ok());
        node.actual_rows = field("rows=").and_then(|r| r.parse().ok());
        node.loops = loops;
        node.total_ms = end.map(|e| e * loops.unwrap_or(1.0));
    } else if group.starts_with("cost=") {
        node.est_rows = field("rows=").and_then(|r| r.parse().ok());
        let rest: Vec<&str> = group
            .split_whitespace()
            .filter(|t| !t.starts_with("rows="))
            .collect();
        node.metrics.push(rest.join(" "));
    } else {
        node.metrics.push(group.to_string());
    }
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
            .map(|(id, _, detail)| {
                let (op, subject) = match detail.split_once(' ') {
                    Some((op @ ("SCAN" | "SEARCH"), subject)) => {
                        (op.to_string(), Some(subject.to_string()))
                    }
                    _ => (detail.clone(), None),
                };
                PlanNode {
                    op,
                    subject,
                    children: children_of(rows, *id, depth + 1),
                    ..Default::default()
                }
            })
            .collect()
    }
    let roots = children_of(&rows, 0, 0);
    if roots.is_empty() {
        return Err("The database returned no plan".into());
    }
    fn has_actual(n: &PlanNode) -> bool {
        n.total_ms.is_some()
            || n.actual_rows.is_some()
            || n.children.iter().any(has_actual)
    }
    let analyzed = roots.iter().any(has_actual);
    Ok(Plan {
        roots,
        analyzed,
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
            let op = [get(row, "select_type"), get(row, "type")]
                .into_iter()
                .flatten()
                .collect::<Vec<_>>()
                .join(" · ");
            let metrics = ["key", "filtered"]
                .into_iter()
                .filter_map(|col| get(row, col).map(|v| format!("{col}: {v}")))
                .collect();
            PlanNode {
                op: if op.is_empty() { "step".into() } else { op },
                subject: get(row, "table"),
                est_rows: get(row, "rows").and_then(|r| r.parse().ok()),
                metrics,
                details: get(row, "Extra").into_iter().collect(),
                ..Default::default()
            }
        })
        .collect();
    Plan {
        roots,
        ..Default::default()
    }
}
