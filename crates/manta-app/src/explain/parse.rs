//! Turns each engine's EXPLAIN output into plan nodes.

use crate::i18n::tr;
use crate::trf;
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

pub(super) fn parse_mysql(result: &QueryResult) -> Result<Plan, String> {
    // Classic `EXPLAIN` (no FORMAT=TREE) is tabular.
    if column(result, "select_type").is_some() {
        Ok(parse_tabular(result))
    } else {
        parse_mysql_tree(&first_cell_text(result)?)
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

pub(super) fn first_cell_text(result: &QueryResult) -> Result<String, String> {
    result
        .rows
        .first()
        .and_then(|row| row.first())
        .map(cell_text)
        .ok_or_else(|| tr("The database returned no plan").to_string())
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

pub(super) fn parse_postgres(text: &str) -> Result<Plan, String> {
    let json: Json =
        serde_json::from_str(text).map_err(|e| trf!("Unreadable PostgreSQL plan: {err}", err = e))?;
    let top = json.get(0).unwrap_or(&json);
    let root = top
        .get("Plan")
        .ok_or_else(|| tr("Unreadable PostgreSQL plan: no \"Plan\"").to_string())?;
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
            details.push(trf!("Rows removed by filter: {count}", count = fmt_num(removed)));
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
        (Some(p), Some(e)) => Some(trf!("Planning {planning} ms · Execution {execution} ms", planning = format!("{:.3}", p), execution = format!("{:.3}", e))),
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
        return Err(tr("The database returned no plan").into());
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
pub(super) fn parse_sqlite(result: &QueryResult) -> Result<Plan, String> {
    let (Some(id), Some(parent), Some(detail)) = (
        column(result, "id"),
        column(result, "parent"),
        column(result, "detail"),
    ) else {
        return Err(tr("Unreadable SQLite plan").into());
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
        return Err(tr("The database returned no plan").into());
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
pub(super) fn parse_tabular(result: &QueryResult) -> Plan {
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

fn json_u64(val: Option<&Json>) -> Option<u64> {
    match val? {
        Json::Number(n) => n.as_u64().or_else(|| n.as_f64().map(|f| f.max(0.0) as u64)),
        Json::String(s) => s.trim().parse::<u64>().ok(),
        _ => None,
    }
}

fn json_id_str(val: &Json) -> Option<String> {
    match val {
        Json::String(s) => {
            let t = s.trim();
            (!t.is_empty()).then(|| t.to_string())
        }
        Json::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn parse_parent_ids(raw: &str) -> Vec<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("NULL") {
        return Vec::new();
    }
    if trimmed.starts_with('[')
        && let Ok(Json::Array(items)) = serde_json::from_str::<Json>(trimmed)
    {
        return items.iter().filter_map(json_id_str).collect();
    }
    trimmed
        .trim_matches(|c| matches!(c, '[' | ']'))
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("NULL"))
        .map(str::to_string)
        .collect()
}

/// Parses Snowflake `EXPLAIN USING TABULAR` output (`step`, `id`, `parentOperators`, `operation`,
/// `objects`, `expressions`, `partitionsTotal`, `partitionsAssigned`, `bytesAssigned`) into a
/// tree of [`PlanNode`]s. Falls back to [`parse_tabular`] when Snowflake's columns are absent.
pub(super) fn parse_snowflake(result: &QueryResult) -> Plan {
    let i_op = column(result, "operation");
    let i_id = column(result, "id");
    if i_op.is_none() || i_id.is_none() {
        return parse_tabular(result);
    }

    let get = |row: &[Value], name: &str| {
        column(result, name)
            .and_then(|i| row.get(i))
            .map(cell_text)
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("NULL"))
    };

    struct SfRow {
        step: String,
        parents: Vec<String>,
        node: PlanNode,
    }

    let mut rows: Vec<SfRow> = Vec::new();
    let mut id_to_idx = std::collections::HashMap::<(String, String), usize>::new();
    let mut unique_id_to_idx = std::collections::HashMap::<String, Option<usize>>::new();

    for (pos, row) in result.rows.iter().enumerate() {
        let step_opt = get(row, "step");
        let step = step_opt.clone().unwrap_or_default();
        let id = get(row, "id").unwrap_or_else(|| pos.to_string());
        let parents = get(row, "parentOperators")
            .or_else(|| get(row, "parent_operators"))
            .map(|s| parse_parent_ids(&s))
            .unwrap_or_default();
        let op = get(row, "operation").unwrap_or_else(|| "step".into());
        let subject = get(row, "objects");

        let mut metrics = Vec::new();
        if let Some(step_label) = step_opt {
            metrics.push(format!("step: {step_label}"));
        }
        match (get(row, "partitionsAssigned"), get(row, "partitionsTotal")) {
            (Some(assigned), Some(total)) => {
                metrics.push(format!("partitions: {assigned}/{total}"));
            }
            (Some(assigned), None) => metrics.push(format!("partitionsAssigned: {assigned}")),
            (None, Some(total)) => metrics.push(format!("partitionsTotal: {total}")),
            (None, None) => {}
        }
        if let Some(bytes_raw) = get(row, "bytesAssigned") {
            let formatted = bytes_raw
                .parse::<u64>()
                .map(crate::server_dashboard::format_bytes)
                .unwrap_or(bytes_raw);
            metrics.push(format!("bytesAssigned: {formatted}"));
        }

        let details = get(row, "expressions").into_iter().collect();
        let idx = rows.len();
        id_to_idx.insert((step.clone(), id.clone()), idx);
        unique_id_to_idx
            .entry(id)
            .and_modify(|entry| *entry = None)
            .or_insert(Some(idx));
        rows.push(SfRow {
            step,
            parents,
            node: PlanNode {
                op,
                subject,
                metrics,
                details,
                ..Default::default()
            },
        });
    }

    if rows.is_empty() {
        return Plan::default();
    }

    let mut children_map: Vec<Vec<usize>> = vec![Vec::new(); rows.len()];
    let mut is_child = vec![false; rows.len()];
    for (child_idx, row) in rows.iter().enumerate() {
        let mut attached = false;
        for parent_id in &row.parents {
            let resolved = id_to_idx
                .get(&(row.step.clone(), parent_id.clone()))
                .copied()
                .or_else(|| unique_id_to_idx.get(parent_id).and_then(|o| *o));
            if let Some(parent_idx) = resolved
                && parent_idx != child_idx
            {
                children_map[parent_idx].push(child_idx);
                attached = true;
            }
        }
        if attached {
            is_child[child_idx] = true;
        }
    }

    fn build_node(
        idx: usize,
        rows: &[SfRow],
        children_map: &[Vec<usize>],
        visiting: &mut std::collections::HashSet<usize>,
        depth: usize,
    ) -> PlanNode {
        let mut node = rows[idx].node.clone();
        if depth >= 64 || !visiting.insert(idx) {
            return node;
        }
        for &child_idx in &children_map[idx] {
            node.children
                .push(build_node(child_idx, rows, children_map, visiting, depth + 1));
        }
        visiting.remove(&idx);
        node
    }

    let mut roots = Vec::new();
    let mut visiting = std::collections::HashSet::new();
    for (idx, child_flag) in is_child.iter().enumerate() {
        if !child_flag {
            roots.push(build_node(idx, &rows, &children_map, &mut visiting, 0));
        }
    }
    if roots.is_empty() {
        // Defensive fallback if input contains a cycle with no root node.
        roots.push(build_node(0, &rows, &children_map, &mut visiting, 0));
    }

    Plan {
        roots,
        ..Default::default()
    }
}

/// Parses the structured `"bigquery_explain_json"` payload emitted by `BigQueryDriver::explain_query`
/// (either `mode == "dry_run"` estimate summary or `mode == "query_plan"` multi-stage tree).
///
/// Returns `(plan, dry_run_total_bytes)` so the caller can assign dry-run severity without
/// string-parsing formatted units.
pub(super) fn parse_bigquery(result: &QueryResult) -> Result<(Plan, Option<u64>), String> {
    let col_i = column(result, "bigquery_explain_json").unwrap_or(0);
    let cell = result
        .rows
        .first()
        .and_then(|r| r.get(col_i))
        .ok_or_else(|| tr("The database returned no BigQuery plan payload").to_string())?;
    let json: Json = match cell {
        Value::Json(j) => j.clone(),
        other => serde_json::from_str(&cell_text(other))
            .map_err(|e| trf!("Unreadable BigQuery plan JSON: {err}", err = e))?,
    };

    let mode = json
        .get("mode")
        .and_then(Json::as_str)
        .unwrap_or("dry_run");
    let total_bytes = json_u64(json.get("total_bytes_processed")).unwrap_or(0);
    let statement_type = json
        .get("statement_type")
        .and_then(Json::as_str)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("SELECT")
        .to_string();
    let referenced_tables: Vec<String> = json
        .get("referenced_tables")
        .and_then(Json::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Json::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();

    let formatted_bytes = crate::server_dashboard::format_bytes(total_bytes);

    if mode != "query_plan" {
        let root = PlanNode {
            op: tr("Dry Run Estimate").into(),
            subject: Some(statement_type),
            metrics: vec![
                trf!("Estimated scan: {size}", size = formatted_bytes),
                trf!("Referenced tables: {count}", count = referenced_tables.len()),
            ],
            details: referenced_tables,
            ..Default::default()
        };
        let plan = Plan {
            roots: vec![root],
            summary: Some(trf!("Estimated scan {size} (dry run — 0 bytes billed)", size = formatted_bytes)),
            analyzed: false,
            ..Default::default()
        };
        return Ok((plan, Some(total_bytes)));
    }

    let stages = json
        .get("stages")
        .and_then(Json::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    if stages.is_empty() {
        let root = PlanNode {
            op: tr("Query Plan").into(),
            subject: Some(statement_type),
            metrics: vec![
                trf!("Processed: {size}", size = formatted_bytes),
                trf!("Referenced tables: {count}", count = referenced_tables.len()),
            ],
            details: referenced_tables,
            ..Default::default()
        };
        return Ok((
            Plan {
                roots: vec![root],
                summary: Some(trf!("Processed {size}", size = formatted_bytes)),
                analyzed: true,
                ..Default::default()
            },
            None,
        ));
    }

    struct BqStage {
        input_ids: Vec<String>,
        slot_ms: u64,
        node: PlanNode,
    }

    let mut parsed: Vec<BqStage> = Vec::with_capacity(stages.len());
    let mut id_to_idx = std::collections::HashMap::<String, usize>::new();
    let mut total_slot_ms: u64 = 0;

    for (pos, stage) in stages.iter().enumerate() {
        let id = stage
            .get("id")
            .and_then(json_id_str)
            .unwrap_or_else(|| pos.to_string());
        let name = stage
            .get("name")
            .and_then(Json::as_str)
            .filter(|s| !s.trim().is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| trf!("Stage {id}", id = id));
        let input_ids: Vec<String> = stage
            .get("inputStages")
            .and_then(Json::as_array)
            .map(|arr| arr.iter().filter_map(json_id_str).collect())
            .unwrap_or_default();
        let records_read = json_u64(stage.get("recordsRead"));
        let records_written = json_u64(stage.get("recordsWritten"));
        let slot_ms = json_u64(stage.get("slotMs")).unwrap_or(0);
        total_slot_ms = total_slot_ms.saturating_add(slot_ms);
        let shuffle_bytes = json_u64(stage.get("shuffleOutputBytes"));

        let mut metrics = Vec::new();
        if let Some(rr) = records_read {
            metrics.push(trf!("Records read: {count}", count = rr));
        }
        if let Some(rw) = records_written {
            metrics.push(trf!("Records written: {count}", count = rw));
        }
        if slot_ms > 0 {
            metrics.push(trf!("Slot ms: {n}", n = slot_ms));
        }
        if let Some(sb) = shuffle_bytes {
            metrics.push(trf!("Shuffle output: {size}", size = crate::server_dashboard::format_bytes(sb)));
        }

        let details: Vec<String> = stage
            .get("steps")
            .and_then(Json::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|step| {
                        let kind = step.get("kind").and_then(Json::as_str)?;
                        let substeps: Vec<&str> = step
                            .get("substeps")
                            .and_then(Json::as_array)
                            .map(|subs| subs.iter().filter_map(Json::as_str).collect())
                            .unwrap_or_default();
                        if substeps.is_empty() {
                            Some(kind.to_string())
                        } else {
                            Some(format!("{kind}: {}", substeps.join("; ")))
                        }
                    })
                    .collect()
            })
            .unwrap_or_default();

        let idx = parsed.len();
        id_to_idx.insert(id.clone(), idx);
        parsed.push(BqStage {
            input_ids,
            slot_ms,
            node: PlanNode {
                op: name,
                subject: Some(format!("id {id}")),
                actual_rows: records_written.or(records_read).map(|r| r as f64),
                metrics,
                details,
                ..Default::default()
            },
        });
    }

    let mut is_child = vec![false; parsed.len()];
    let mut children_map: Vec<Vec<usize>> = vec![Vec::new(); parsed.len()];
    for (parent_idx, stage) in parsed.iter().enumerate() {
        for input_id in &stage.input_ids {
            if let Some(&child_idx) = id_to_idx.get(input_id)
                && child_idx != parent_idx
            {
                children_map[parent_idx].push(child_idx);
                is_child[child_idx] = true;
            }
        }
    }

    fn build_stage_node(
        idx: usize,
        parsed: &[BqStage],
        children_map: &[Vec<usize>],
        total_slot_ms: u64,
        visiting: &mut std::collections::HashSet<usize>,
        depth: usize,
    ) -> PlanNode {
        let mut node = parsed[idx].node.clone();
        if total_slot_ms > 0 {
            node.weight = Some(parsed[idx].slot_ms as f64 / total_slot_ms as f64);
        }
        if depth >= 64 || !visiting.insert(idx) {
            return node;
        }
        for &child_idx in &children_map[idx] {
            node.children.push(build_stage_node(
                child_idx,
                parsed,
                children_map,
                total_slot_ms,
                visiting,
                depth + 1,
            ));
        }
        visiting.remove(&idx);
        node
    }

    let mut roots = Vec::new();
    let mut visiting = std::collections::HashSet::new();
    for (idx, child_flag) in is_child.iter().enumerate() {
        if !child_flag {
            roots.push(build_stage_node(
                idx,
                &parsed,
                &children_map,
                total_slot_ms,
                &mut visiting,
                0,
            ));
        }
    }
    if roots.is_empty() {
        roots.push(build_stage_node(
            parsed.len() - 1,
            &parsed,
            &children_map,
            total_slot_ms,
            &mut visiting,
            0,
        ));
    }

    let mut summary = trf!("Processed {size} · {count} stages", size = formatted_bytes, count = parsed.len());
    if total_slot_ms > 0 {
        summary.push_str(" · ");
        summary.push_str(&trf!("{n} slot ms", n = total_slot_ms));
    }

    Ok((
        Plan {
            roots,
            summary: Some(summary),
            analyzed: true,
            ..Default::default()
        },
        None,
    ))
}

/// Extracts the explain JSON document from a MongoDB `QueryResult`.
///
/// `MongoDbDriver::execute_read` returns a 2-column `(_id, document)` result where `_id` is
/// `Value::Null` and `"document"` holds `Value::Json(<explain_doc>)`. Prefer `"document"`
/// before falling back to the first non-null JSON or text cell in row 0.
pub(super) fn mongo_explain_json_text(result: &QueryResult) -> Result<String, String> {
    let row = result
        .rows
        .first()
        .ok_or_else(|| tr("The database returned no MongoDB plan").to_string())?;

    if let Some(doc_col) = column(result, "document")
        && let Some(cell) = row.get(doc_col)
        && !matches!(cell, Value::Null)
    {
        let text = cell_text(cell);
        if !text.trim().is_empty() {
            return Ok(text);
        }
    }

    for cell in row {
        match cell {
            Value::Json(j) => return Ok(j.to_string()),
            Value::Text(s) if !s.trim().is_empty() => return Ok(s.clone()),
            _ => {}
        }
    }

    Err(tr("The database returned no MongoDB plan document").into())
}

fn json_compact(v: &Json) -> String {
    serde_json::to_string(v).unwrap_or_else(|_| v.to_string())
}

fn build_mongo_stage(stage: &Json, default_ns: Option<&str>, depth: usize) -> PlanNode {
    if depth > 64 {
        return PlanNode {
            op: "…".into(),
            ..Default::default()
        };
    }

    // MongoDB 7/8 SBE `winningPlan` may wrap the stage tree under `queryPlan`.
    let stage = if stage.get("stage").is_none()
        && let Some(qp) = stage.get("queryPlan")
    {
        qp
    } else {
        stage
    };

    let op = stage
        .get("stage")
        .and_then(Json::as_str)
        .unwrap_or("STAGE")
        .to_string();

    let subject = stage
        .get("indexName")
        .and_then(Json::as_str)
        .map(str::to_string)
        .or_else(|| {
            stage
                .get("shardName")
                .and_then(Json::as_str)
                .map(str::to_string)
        })
        .or_else(|| default_ns.map(str::to_string));

    let actual_rows = num(stage, "nReturned");
    let total_ms = num(stage, "executionTimeMillisEstimate");

    let mut metrics = Vec::new();
    for key in ["keysExamined", "docsExamined", "works", "advanced"] {
        if let Some(v) = num(stage, key) {
            metrics.push(format!("{key}: {}", fmt_num(v)));
        }
    }
    if let Some(bounds) = stage.get("indexBounds")
        && !bounds.is_null()
    {
        metrics.push(format!("indexBounds: {}", json_compact(bounds)));
    }
    if stage.get("usedDisk").and_then(Json::as_bool) == Some(true) {
        metrics.push("usedDisk: true".into());
    }

    let mut details = Vec::new();
    for key in ["filter", "keyPattern", "sortPattern", "transformBy"] {
        if let Some(v) = stage.get(key)
            && !v.is_null()
        {
            details.push(format!("{key}: {}", json_compact(v)));
        }
    }
    if let Some(dir) = stage.get("direction").and_then(Json::as_str) {
        details.push(format!("direction: {dir}"));
    }
    for key in ["limitAmount", "skipAmount"] {
        if let Some(v) = num(stage, key) {
            details.push(format!("{key}: {}", fmt_num(v)));
        }
    }

    let mut children = Vec::new();
    if let Some(child) = stage.get("inputStage") {
        children.push(build_mongo_stage(child, None, depth + 1));
    }
    if let Some(input_stages) = stage.get("inputStages").and_then(Json::as_array) {
        for child in input_stages {
            children.push(build_mongo_stage(child, None, depth + 1));
        }
    }
    for key in ["outerStage", "innerStage"] {
        if let Some(child) = stage.get(key) {
            children.push(build_mongo_stage(child, None, depth + 1));
        }
    }
    if let Some(shards) = stage.get("shards").and_then(Json::as_array) {
        for shard in shards {
            let shard_name = shard
                .get("shardName")
                .and_then(Json::as_str)
                .map(str::to_string);
            if let Some(exec_stage) = shard.get("executionStages") {
                let mut child = build_mongo_stage(exec_stage, None, depth + 1);
                if child.subject.is_none() {
                    child.subject = shard_name;
                }
                children.push(child);
            } else if let Some(win) = shard.get("winningPlan") {
                let mut child = build_mongo_stage(win, None, depth + 1);
                if child.subject.is_none() {
                    child.subject = shard_name;
                }
                children.push(child);
            }
        }
    }

    PlanNode {
        op,
        subject,
        actual_rows,
        total_ms,
        metrics,
        details,
        children,
        ..Default::default()
    }
}

fn parse_mongo_query_doc(doc: &Json, depth: usize) -> Option<(PlanNode, bool, Option<f64>, Option<String>)> {
    let ns = doc
        .get("queryPlanner")
        .and_then(|qp| qp.get("namespace"))
        .and_then(Json::as_str);

    if let Some(stats) = doc.get("executionStats") {
        let exec_ms = num(stats, "executionTimeMillis");
        let n_returned = num(stats, "nReturned");
        let total_docs = num(stats, "totalDocsExamined");
        let total_keys = num(stats, "totalKeysExamined");

        let mut parts = Vec::new();
        if let Some(ms) = exec_ms {
            parts.push(trf!("Execution {time} ms", time = fmt_num(ms)));
        }
        if let Some(n) = n_returned {
            parts.push(trf!("Returned {count}", count = fmt_num(n)));
        }
        if let Some(d) = total_docs {
            parts.push(trf!("Docs {count}", count = fmt_num(d)));
        }
        if let Some(k) = total_keys {
            parts.push(trf!("Keys {count}", count = fmt_num(k)));
        }
        let summary = (!parts.is_empty()).then(|| parts.join(" · "));

        if let Some(stages) = stats.get("executionStages") {
            let node = build_mongo_stage(stages, ns, depth);
            return Some((node, true, exec_ms, summary));
        }
        if let Some(win) = doc
            .get("queryPlanner")
            .and_then(|qp| qp.get("winningPlan"))
        {
            let node = build_mongo_stage(win, ns, depth);
            return Some((node, true, exec_ms, summary));
        }
    }

    if let Some(win) = doc
        .get("queryPlanner")
        .and_then(|qp| qp.get("winningPlan"))
    {
        let node = build_mongo_stage(win, ns, depth);
        let summary = ns.map(|n| trf!("Namespace: {name}", name = n));
        return Some((node, false, None, summary));
    }

    None
}

fn parse_mongo_agg_stages(stages: &[Json], depth: usize) -> (Vec<PlanNode>, bool, Option<f64>, Option<String>) {
    let mut roots = Vec::new();
    let mut analyzed = false;
    let mut execution_ms: Option<f64> = None;
    let mut summary: Option<String> = None;

    for stage in stages {
        let Some(obj) = stage.as_object() else {
            continue;
        };
        let actual_rows = num(stage, "nReturned");
        let total_ms = num(stage, "executionTimeMillisEstimate");
        if actual_rows.is_some() || total_ms.is_some() {
            analyzed = true;
        }

        if let Some(cursor) = obj.get("$cursor") {
            let ns = cursor
                .get("queryPlanner")
                .and_then(|qp| qp.get("namespace"))
                .and_then(Json::as_str)
                .map(str::to_string);
            let mut children = Vec::new();
            if let Some((inner, inner_analyzed, inner_ms, inner_summary)) =
                parse_mongo_query_doc(cursor, depth + 1)
            {
                analyzed |= inner_analyzed;
                if inner_ms.is_some() {
                    execution_ms = inner_ms;
                }
                if summary.is_none() {
                    summary = inner_summary;
                }
                children.push(inner);
            }
            roots.push(PlanNode {
                op: "$cursor".into(),
                subject: ns,
                actual_rows,
                total_ms,
                children,
                ..Default::default()
            });
            continue;
        }

        // Find the pipeline operator key (starts with `$`).
        let op_entry = obj.iter().find(|(k, _)| k.starts_with('$'));
        let (op, spec_val) = match op_entry {
            Some((k, v)) => (k.clone(), Some(v)),
            None => ("STAGE".to_string(), None),
        };

        let mut metrics = Vec::new();
        if obj.get("usedDisk").and_then(Json::as_bool) == Some(true) {
            metrics.push("usedDisk: true".into());
        }
        if let Some(bytes) = num(stage, "totalDataSizeSortedBytesEstimate") {
            metrics.push(format!("sortedBytesEstimate: {}", fmt_num(bytes)));
        }
        if let Some(mem) = num(stage, "maxMemoryUsageBytes") {
            metrics.push(format!("maxMemoryUsageBytes: {}", fmt_num(mem)));
        }

        let details = spec_val
            .filter(|v| !v.is_null())
            .map(|v| vec![json_compact(v)])
            .unwrap_or_default();

        roots.push(PlanNode {
            op,
            actual_rows,
            total_ms,
            metrics,
            details,
            ..Default::default()
        });
    }

    (roots, analyzed, execution_ms, summary)
}

/// Parses a MongoDB `.explain("queryPlanner" | "executionStats" | "allPlansExecution")` JSON
/// document into a [`Plan`], supporting `find`/`count` (`queryPlanner.winningPlan` &
/// `executionStats.executionStages`), `aggregate` (`stages`), and sharded (`shards`) plans.
pub(super) fn parse_mongodb(raw_json: &str) -> Result<Plan, String> {
    let json: Json =
        serde_json::from_str(raw_json).map_err(|e| trf!("Unreadable MongoDB plan: {err}", err = e))?;

    // 1. Standard `find` / `count` explain document.
    if let Some((root, analyzed, execution_ms, summary)) = parse_mongo_query_doc(&json, 0) {
        return Ok(Plan {
            roots: vec![root],
            summary,
            execution_ms,
            analyzed,
            ..Default::default()
        });
    }

    // 2. Aggregation explain document (`stages` array).
    if let Some(stages) = json.get("stages").and_then(Json::as_array) {
        let (roots, analyzed, execution_ms, summary) = parse_mongo_agg_stages(stages, 0);
        if !roots.is_empty() {
            return Ok(Plan {
                roots,
                summary,
                execution_ms,
                analyzed,
                ..Default::default()
            });
        }
    }

    // 3. Sharded top-level `shards` map (`{ "shard01": { "stages": [...] | "queryPlanner": ... } }`).
    if let Some(shards_obj) = json.get("shards").and_then(Json::as_object) {
        let mut shard_names: Vec<&String> = shards_obj.keys().collect();
        shard_names.sort();

        let mut roots = Vec::new();
        let mut analyzed = false;
        let mut max_ms: Option<f64> = None;

        for name in shard_names {
            let shard_val = &shards_obj[name];
            if let Some((child, shard_analyzed, shard_ms, _)) =
                parse_mongo_query_doc(shard_val, 1)
            {
                analyzed |= shard_analyzed;
                if let Some(ms) = shard_ms {
                    max_ms = Some(max_ms.map_or(ms, |prev| prev.max(ms)));
                }
                roots.push(PlanNode {
                    op: "SHARD".into(),
                    subject: Some(name.clone()),
                    children: vec![child],
                    ..Default::default()
                });
            } else if let Some(stages) = shard_val.get("stages").and_then(Json::as_array) {
                let (children, shard_analyzed, shard_ms, _) = parse_mongo_agg_stages(stages, 1);
                analyzed |= shard_analyzed;
                if let Some(ms) = shard_ms {
                    max_ms = Some(max_ms.map_or(ms, |prev| prev.max(ms)));
                }
                roots.push(PlanNode {
                    op: "SHARD".into(),
                    subject: Some(name.clone()),
                    children,
                    ..Default::default()
                });
            }
        }

        if !roots.is_empty() {
            let summary = max_ms
                .map(|ms| trf!("{count} shards · Max execution {time} ms", count = roots.len(), time = fmt_num(ms)))
                .or_else(|| Some(trf!("{count} shards", count = roots.len())));
            return Ok(Plan {
                roots,
                summary,
                execution_ms: max_ms,
                analyzed,
                ..Default::default()
            });
        }
    }

    Err(tr("Unreadable MongoDB plan: missing `executionStats`, `queryPlanner`, `stages`, or `shards`")
        .into())
}
