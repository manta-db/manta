//! EXPLAIN for the Query editor: wraps one read statement in the engine's EXPLAIN form, runs it
//! through the read path only, and turns the engine's answer into one plan tree:
//!
//! - PostgreSQL: `EXPLAIN (FORMAT JSON)` (with `ANALYZE, BUFFERS` when analyzing);
//! - MySQL: `EXPLAIN FORMAT=TREE` / `EXPLAIN ANALYZE` (indented `->` text);
//! - MariaDB: classic tabular `EXPLAIN` (one flat node per table);
//! - SQLite: `EXPLAIN QUERY PLAN` (`id`/`parent`/`detail` rows).

pub mod compare;
pub mod dialect;
pub mod format;
pub mod layout;
mod parse;

use crate::i18n::tr;
use crate::trf;
pub use dialect::{ExplainDialect, explain_dialect};
pub use layout::{Diagram, Placed, card_width, diagram};

use manta_core::classifier::{QueryClassifier, StatementKind};
use manta_core::connection::{AccessMode, EngineKind};
use manta_core::driver::{DriverAdapter, QueryResult};
use manta_core::policy::{ExecutionIntent, check_execution};

/// One operation of a plan.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct PlanNode {
    /// The operation: `Seq Scan`, `Hash Join`, `Table scan`, `SCAN`…
    pub op: String,
    /// What it works on: `users u · users_pkey`, a join type, `InitPlan 1 · …`.
    pub subject: Option<String>,
    /// PostgreSQL startup..total cost.
    pub cost: Option<(f64, f64)>,
    /// Estimated rows per loop.
    pub est_rows: Option<f64>,
    /// Measured rows per loop.
    pub actual_rows: Option<f64>,
    pub loops: Option<f64>,
    /// Measured time including children, over all loops.
    pub total_ms: Option<f64>,
    /// Measured time of the node itself (total minus children).
    pub self_ms: Option<f64>,
    /// Facts not modelled above, as `Key: value` (buffers, sort memory, `cost=…`…).
    pub metrics: Vec<String>,
    /// Conditions and notes, e.g. `Filter: (id = 1)`.
    pub details: Vec<String>,
    /// Share (0..=1) of the whole plan spent in this node itself, when the engine reports it.
    pub weight: Option<f64>,
    /// How much attention the node deserves (set by [`parse_plan`]).
    pub severity: Severity,
    /// Estimated and actual rows differ at least [`MISESTIMATE_FACTOR`] times.
    pub misestimate: Option<Misestimate>,
    pub children: Vec<PlanNode>,
}

impl PlanNode {
    /// Measured with zero loops: the database never ran it (the other side of a join was
    /// empty, a subplan was not needed, a partition was pruned).
    pub fn never_executed(&self) -> bool {
        self.loops == Some(0.)
    }

    /// `op subject`, or `op` alone.
    pub fn title(&self) -> String {
        match &self.subject {
            Some(subject) => format!("{} {subject}", self.op),
            None => self.op.clone(),
        }
    }
}

/// How far the row estimate was off: `factor` = larger / smaller (smaller at least 1).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Misestimate {
    pub factor: f64,
    /// More rows came out than were estimated.
    pub under: bool,
}

/// Estimates off by this factor or more are flagged.
pub const MISESTIMATE_FACTOR: f64 = 10.;

fn flag_misestimates(node: &mut PlanNode) {
    if let (Some(est), Some(actual), false) =
        (node.est_rows, node.actual_rows, node.never_executed())
    {
        let factor = est.max(actual) / est.min(actual).max(1.);
        node.misestimate = (factor >= MISESTIMATE_FACTOR).then_some(Misestimate {
            factor,
            under: actual > est,
        });
    }
    for child in &mut node.children {
        flag_misestimates(child);
    }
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

fn rate_node(node: &mut PlanNode, unweighed_severity: fn(&PlanNode) -> Severity) {
    node.severity = match node.weight {
        Some(w) if w >= HIGH_SHARE => Severity::High,
        Some(w) if w >= MEDIUM_SHARE => Severity::Medium,
        Some(_) => Severity::Low,
        None => unweighed_severity(node),
    };
    for child in &mut node.children {
        rate_node(child, unweighed_severity);
    }
}

pub(super) fn finalize_plan(
    result: &QueryResult,
    mut plan: Plan,
    unweighed_severity: fn(&PlanNode) -> Severity,
) -> Plan {
    // A lone node always takes the whole plan: its share says nothing, so it stays neutral.
    let lone = plan.roots.len() == 1 && plan.roots[0].children.is_empty();
    for root in &mut plan.roots {
        rate_node(root, unweighed_severity);
        flag_misestimates(root);
        if lone && root.weight.is_some() {
            root.severity = Severity::Neutral;
        }
    }
    plan.raw = parse::raw_text(result);
    plan.table = (result.columns.len() > 1).then(|| result.clone());
    plan
}

/// A parsed plan: its top-level operations and an optional summary line.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Plan {
    pub roots: Vec<PlanNode>,
    /// `Planning 0.1 ms · Execution 2.3 ms` (PostgreSQL ANALYZE).
    pub summary: Option<String>,
    /// PostgreSQL `Planning Time` in milliseconds when reported.
    pub planning_ms: Option<f64>,
    /// PostgreSQL `Execution Time` in milliseconds when reported.
    pub execution_ms: Option<f64>,
    /// True when the plan contains measured execution statistics (e.g. `EXPLAIN ANALYZE`).
    pub analyzed: bool,
    /// The engine's own output, as text (pretty JSON for PostgreSQL; tab-separated rows with
    /// a header line for tabular output).
    pub raw: String,
    /// The engine's own output when it is a table (several columns), shown as a grid.
    pub table: Option<QueryResult>,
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

/// Strips a trailing MongoDB MQL `.explain(...)` chain call, returning `(base_statement, analyze)`.
fn strip_mongo_explain(sql: &str) -> Option<(&str, bool)> {
    let trimmed = sql
        .trim()
        .trim_end_matches(|c: char| c == ';' || c.is_whitespace());
    if !trimmed.ends_with(')') {
        return None;
    }
    // Locate the matching `(` for the trailing `)`.
    let open = trimmed.rfind('(')?;
    let arg_raw = trimmed[open + 1..trimmed.len() - 1].trim();
    let analyze = if arg_raw.is_empty() {
        false
    } else if arg_raw == "true" {
        true
    } else if arg_raw == "false" {
        false
    } else {
        let unquoted = arg_raw
            .strip_prefix('"')
            .and_then(|s| s.strip_suffix('"'))
            .or_else(|| arg_raw.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')))?;
        match unquoted {
            "queryPlanner" => false,
            "executionStats" | "allPlansExecution" => true,
            _ => return None,
        }
    };
    let before_open = trimmed[..open].trim_end();
    let before_explain = before_open.strip_suffix("explain")?;
    let before_dot = before_explain.trim_end().strip_suffix('.')?;
    let base = before_dot.trim_end();
    if base.is_empty() || !base.ends_with(')') {
        return None;
    }
    Some((base, analyze))
}

/// When `sql` starts with an EXPLAIN prefix (`EXPLAIN QUERY PLAN`, `EXPLAIN ANALYZE`,
/// `EXPLAIN (ANALYZE, FORMAT JSON)`, `EXPLAIN FORMAT=TREE`…) or ends with a MongoDB MQL
/// `.explain(...)` chain: the statement without it and whether ANALYZE / `executionStats`
/// was requested.
pub fn strip_explain(sql: &str) -> Option<(&str, bool)> {
    if let Some(mql) = strip_mongo_explain(sql) {
        return Some(mql);
    }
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
    explain_dialect(engine)
        .as_supported()
        .is_some_and(|d| d.supports_analyze())
}

fn validate_explain_input(
    engine: EngineKind,
    sql: &str,
    analyze: bool,
) -> Result<(&'static dyn ExplainDialect, &str, bool), String> {
    let dialect = explain_dialect(engine)
        .as_supported()
        .ok_or_else(|| trf!("EXPLAIN is not supported for {engine}", engine = format!("{:?}", engine)))?;
    let sql = sql
        .trim()
        .trim_end_matches(|c: char| c == ';' || c.is_whitespace());
    let class = QueryClassifier::classify(engine, sql);
    if class.statement_count != 1 {
        return Err(tr("Explain needs exactly one statement (select it first)").into());
    }
    if class.kind != StatementKind::Read {
        return Err(tr("Explain works on read queries only").into());
    }
    let analyze = analyze && dialect.supports_analyze();
    Ok((dialect, sql, analyze))
}

/// The EXPLAIN statement for `sql`: exactly one read-only statement (trailing `;` dropped).
pub fn explain_sql(engine: EngineKind, sql: &str, analyze: bool) -> Result<String, String> {
    let (dialect, sql, analyze) = validate_explain_input(engine, sql, analyze)?;
    Ok(dialect.wrap_explain_sql(sql, analyze))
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
    let (dialect, sql, analyze) = validate_explain_input(engine, sql, analyze)?;
    check_execution(engine, access, ExecutionIntent::Read, sql).map_err(|e| e.to_string())?;
    if let Some(result) = driver
        .explain_query(database, sql, analyze)
        .await
        .map_err(|e| e.to_string())?
    {
        return dialect.parse_plan(&result);
    }
    let explain = dialect.wrap_explain_sql(sql, analyze);
    check_execution(engine, access, ExecutionIntent::Read, &explain).map_err(|e| e.to_string())?;
    let result = driver
        .execute_read(database, &explain, None)
        .await
        .map_err(|e| e.to_string())?;
    dialect.parse_plan(&result)
}

/// Turns an EXPLAIN result of `engine` into a plan, with each node rated and the raw output.
pub fn parse_plan(engine: EngineKind, result: &QueryResult) -> Result<Plan, String> {
    let dialect = explain_dialect(engine)
        .as_supported()
        .ok_or_else(|| trf!("EXPLAIN is not supported for {engine}", engine = format!("{:?}", engine)))?;
    dialect.parse_plan(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use manta_core::driver::{ColumnInfo, Value};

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
                    is_auto_generated: false,
                    origin: None,
                    is_generated: false,
                    on_update_expr: None,
                    enum_values: Vec::new(),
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
        // Trailing MQL .explain(...) forms
        assert_eq!(
            s(r#"db.users.find({}).explain()"#),
            Some((r#"db.users.find({})"#, false))
        );
        assert_eq!(
            s(r#"db.users.find({}).explain("queryPlanner")"#),
            Some((r#"db.users.find({})"#, false))
        );
        assert_eq!(
            s(r#"db.users.find({}).explain("executionStats");"#),
            Some((r#"db.users.find({})"#, true))
        );
        assert_eq!(
            s(r#"db.orders.aggregate([]).explain('allPlansExecution')"#),
            Some((r#"db.orders.aggregate([])"#, true))
        );
        assert_eq!(
            s(r#"db.users.find({}).explain(true)"#),
            Some((r#"db.users.find({})"#, true))
        );
        assert_eq!(
            s(r#"db.users.find({}).explain(false)"#),
            Some((r#"db.users.find({})"#, false))
        );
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
        assert_eq!(plan.roots[0].title(), "SIMPLE · ALL t");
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

    fn pg_result(json: &str) -> QueryResult {
        result(
            &["QUERY PLAN"],
            vec![vec![Value::Json(serde_json::from_str(json).unwrap())]],
        )
    }

    #[test]
    fn postgres_nodes_are_structured() {
        let plan = parse_plan(EngineKind::Postgres, &pg_result(PG_ANALYZE)).unwrap();
        let join = &plan.roots[0];
        assert_eq!(
            (join.op.as_str(), join.subject.as_deref()),
            ("Hash Join", Some("left"))
        );
        assert_eq!(join.cost, Some((1.0, 10.0)));
        assert_eq!(
            (join.est_rows, join.actual_rows, join.loops),
            (Some(100.0), Some(90.0), Some(1.0))
        );
        assert_eq!(join.total_ms, Some(4.0));
        assert!((join.self_ms.unwrap() - 0.5).abs() < 1e-9);
        let scan = &join.children[0];
        assert_eq!(scan.subject.as_deref(), Some("orders o"));
        assert!(scan.metrics.contains(&"Shared Hit Blocks: 12".to_string()));
        assert!(!scan.metrics.iter().any(|m| m.starts_with("Node Type")));
        // Zero counters and false flags say nothing; Raw still has them.
        assert!(
            !scan
                .metrics
                .iter()
                .any(|m| m.starts_with("Local Hit Blocks"))
        );
        assert!(!scan.metrics.iter().any(|m| m.starts_with("Parallel Aware")));
        let index = &join.children[1];
        assert_eq!(
            index.subject.as_deref(),
            Some("InitPlan 1 · users · users_pkey")
        );
        assert_eq!(index.total_ms, Some(0.5)); // 0.1 ms × 5 loops
        assert_eq!(join.title(), "Hash Join left");
    }

    #[test]
    fn mysql_tree_nodes_are_structured() {
        let text = "-> Index lookup on u using PRIMARY (id=t.u)  (cost=0.3 rows=1) (actual time=0.01..0.02 rows=1 loops=40)\n";
        let r = result(&["EXPLAIN"], vec![vec![Value::Text(text.into())]]);
        let node = &parse_plan(EngineKind::MySql, &r).unwrap().roots[0];
        assert_eq!(
            (node.op.as_str(), node.subject.as_deref()),
            ("Index lookup", Some("u using PRIMARY (id=t.u)"))
        );
        assert_eq!(
            (node.est_rows, node.actual_rows, node.loops),
            (Some(1.0), Some(1.0), Some(40.0))
        );
        assert!((node.total_ms.unwrap() - 0.8).abs() < 1e-9);
        assert_eq!(node.metrics, ["cost=0.3"]);
    }

    #[test]
    fn sqlite_nodes_split_scan_and_search() {
        let r = result(
            &["id", "parent", "notused", "detail"],
            [
                "SCAN e",
                "SEARCH u USING INTEGER PRIMARY KEY (rowid=?)",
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
        let plan = parse_plan(EngineKind::Sqlite, &r).unwrap();
        let split: Vec<_> = plan
            .roots
            .iter()
            .map(|n| (n.op.as_str(), n.subject.as_deref()))
            .collect();
        assert_eq!(
            split,
            [
                ("SCAN", Some("e")),
                ("SEARCH", Some("u USING INTEGER PRIMARY KEY (rowid=?)")),
                ("USE TEMP B-TREE FOR ORDER BY", None),
            ]
        );
    }

    #[test]
    fn tabular_nodes_are_structured() {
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
        let node = &parse_plan(EngineKind::MariaDb, &r).unwrap().roots[0];
        assert_eq!(
            (node.op.as_str(), node.subject.as_deref()),
            ("SIMPLE · ALL", Some("t"))
        );
        assert_eq!(node.est_rows, Some(42.0));
        assert_eq!(node.details, ["Using where"]);
        assert_eq!(node.severity, Severity::Medium);
    }

    #[test]
    fn misestimate_needs_ten_times() {
        let node = |est: f64, actual: f64| {
            let mut n = PlanNode {
                est_rows: Some(est),
                actual_rows: Some(actual),
                ..Default::default()
            };
            flag_misestimates(&mut n);
            n.misestimate
        };
        assert_eq!(
            node(1., 12.),
            Some(Misestimate {
                factor: 12.,
                under: true
            })
        );
        assert_eq!(node(100., 90.), None);
        assert_eq!(
            node(1000., 0.),
            Some(Misestimate {
                factor: 1000.,
                under: false
            })
        );
    }

    /// Real PostgreSQL 16 output, captured from `EXPLAIN (FORMAT JSON)` / `(ANALYZE, FORMAT
    /// JSON)`: a LIMIT over a 1.5M-row table, a parallel GROUP BY, and a join whose inner side
    /// never ran.
    const PG16_LIMIT: &str = include_str!("fixtures/pg16_limit.json");
    const PG16_GATHER: &str = include_str!("fixtures/pg16_gather.json");
    const PG16_NEVER: &str = include_str!("fixtures/pg16_never.json");

    fn all_nodes(plan: &Plan) -> Vec<&PlanNode> {
        plan.rows().into_iter().map(|r| r.node).collect()
    }

    #[test]
    fn limit_plan_shares_stay_within_the_whole() {
        // The Limit's total cost (0.1) is a fraction of its child's (30464): shares must still
        // add up to 100 %, the scan taking all of it.
        let plan = parse_plan(EngineKind::Postgres, &pg_result(PG16_LIMIT)).unwrap();
        let nodes = all_nodes(&plan);
        let sum: f64 = nodes.iter().filter_map(|n| n.weight).sum();
        assert!((sum - 1.0).abs() < 1e-9, "{sum}");
        assert!(nodes.iter().all(|n| n.weight.unwrap() <= 1.0));
        assert_eq!(nodes[1].op, "Seq Scan");
        assert!((nodes[1].weight.unwrap() - 1.0).abs() < 1e-9);
    }

    #[test]
    fn early_stopping_parent_caps_its_children() {
        // A Merge Join stops once its small side runs out: its total cost (59.6) is far below
        // its index scan's full-scan cost (54427.4). The scan cannot cost more than the join
        // that drives it, so it does not take the whole plan.
        const PG16_MERGE: &str = include_str!("fixtures/pg16_merge_join.json");
        let plan = parse_plan(EngineKind::Postgres, &pg_result(PG16_MERGE)).unwrap();
        let nodes = all_nodes(&plan);
        let sum: f64 = nodes.iter().filter_map(|n| n.weight).sum();
        assert!((sum - 1.0).abs() < 1e-9, "{sum}");
        let index = nodes.iter().find(|n| n.op == "Index Scan").unwrap();
        let w = index.weight.unwrap();
        assert!(w < 0.9, "index scan share {w}");
    }

    #[test]
    fn parallel_plan_counts_elapsed_time_not_process_time() {
        // Under Gather Merge (2 workers + leader = 3 loops) each node's time is per process:
        // elapsed time is Actual Total Time, not × loops.
        let plan = parse_plan(EngineKind::Postgres, &pg_result(PG16_GATHER)).unwrap();
        let nodes = all_nodes(&plan);
        let ops: Vec<_> = nodes.iter().map(|n| n.op.as_str()).collect();
        assert_eq!(
            ops,
            ["Aggregate", "Gather Merge", "Sort", "Aggregate", "Seq Scan"]
        );
        let scan = nodes[4];
        assert_eq!(scan.loops, Some(3.0)); // shown as measured
        assert!((scan.total_ms.unwrap() - 20.031).abs() < 1e-6);
        let sum: f64 = nodes.iter().filter_map(|n| n.weight).sum();
        assert!((sum - 1.0).abs() < 1e-9, "{sum}");
        // The partial aggregate does most of the work: 53.245 - 20.031 of 56.729 ms.
        let partial = nodes[3];
        assert!((partial.self_ms.unwrap() - 33.214).abs() < 1e-6);
        assert!((partial.weight.unwrap() - 33.214 / 56.729).abs() < 1e-6);
    }

    #[test]
    fn nodes_that_never_ran_are_not_misestimates() {
        let plan = parse_plan(EngineKind::Postgres, &pg_result(PG16_NEVER)).unwrap();
        let index = all_nodes(&plan)
            .into_iter()
            .find(|n| n.op == "Index Scan")
            .unwrap();
        assert_eq!(index.loops, Some(0.0));
        assert_eq!(index.misestimate, None);
        assert!(index.never_executed());
    }

    #[test]
    fn never_run_node_with_a_large_estimate_gets_no_badge() {
        // Estimated 500 rows, never ran (0 loops, 0 rows): not a statistics problem.
        let mut node = PlanNode {
            est_rows: Some(500.),
            actual_rows: Some(0.),
            loops: Some(0.),
            ..Default::default()
        };
        flag_misestimates(&mut node);
        assert_eq!(node.misestimate, None);
    }

    #[test]
    fn single_node_plan_is_not_alarming() {
        // A lone node always takes 100 %: that says nothing, so it is not rated by share.
        let json = r#"[{"Plan": {"Node Type": "Result", "Startup Cost": 0, "Total Cost": 0.01,
            "Plan Rows": 1}}]"#;
        let plan = parse_plan(EngineKind::Postgres, &pg_result(json)).unwrap();
        let node = &plan.roots[0];
        assert_eq!(node.weight, Some(1.0));
        assert_eq!(node.severity, Severity::Neutral);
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
           "Actual Loops": 1, "Filter": "(total > 10)", "Rows Removed by Filter": 5,
           "Shared Hit Blocks": 12, "Local Hit Blocks": 0, "Parallel Aware": false},
          {"Node Type": "Index Scan", "Index Name": "users_pkey", "Relation Name": "users",
           "Subplan Name": "InitPlan 1",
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
        let titles: Vec<_> = rows.iter().map(|r| (r.depth, r.node.op.as_str())).collect();
        assert_eq!(
            titles,
            [(0, "Hash Join"), (1, "Seq Scan"), (1, "Index Scan")]
        );
        let join = &plan.roots[0];
        assert_eq!(join.details, ["Hash Cond: (o.user_id = u.id)"]);
        assert_eq!(join.actual_rows, Some(90.0));
        let scan = &join.children[0];
        assert_eq!(
            scan.details,
            ["Filter: (total > 10)", "Rows removed by filter: 5"]
        );
        let index = &join.children[1];
        assert_eq!((index.actual_rows, index.loops), (Some(1.0), Some(5.0)));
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
        let limit = &plan.roots[0];
        assert_eq!((limit.cost, limit.est_rows), (Some((0.0, 4.0)), Some(1.0)));
        assert_eq!(
            (limit.actual_rows, limit.total_ms, limit.self_ms),
            (None, None, None)
        );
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
            .map(|r| (r.depth, r.node.title()))
            .collect();
        assert_eq!(
            rows,
            [
                (0, "Nested loop inner join".to_string()),
                (1, "Filter: (t.a = 1)".to_string()),
                (2, "Table scan t".to_string()),
                (1, "Index lookup u using PRIMARY (id=t.u)".to_string()),
            ]
        );
        let join = &plan.roots[0];
        assert_eq!(join.metrics, ["cost=1.2"]);
        assert_eq!(
            (join.est_rows, join.actual_rows, join.loops),
            (Some(2.0), Some(2.0), Some(1.0))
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
            .map(|r| (r.depth, r.node.title()))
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
        assert_eq!(node.title(), "SIMPLE · ALL t");
        assert!(node.metrics.is_empty());
        assert_eq!(node.details, ["Using where"]);
    }

    #[tokio::test]
    async fn run_explain_uses_driver_explain_query_when_provided() {
        use manta_core::driver::{
            CellEdit, DriverCapabilities, PageRequest, SchemaSummary,
        };
        use std::future::Future;
        use std::pin::Pin;
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct MockExplainDriver {
            explain_calls: AtomicUsize,
            execute_read_calls: AtomicUsize,
            explain_result: Option<QueryResult>,
            read_result: Option<QueryResult>,
        }

        impl DriverAdapter for MockExplainDriver {
            fn engine(&self) -> EngineKind {
                EngineKind::Postgres
            }
            fn capabilities(&self) -> DriverCapabilities {
                DriverCapabilities::default()
            }
            fn list_databases<'a, 't>(
                &'a self,
            ) -> Pin<Box<dyn Future<Output = manta_core::error::Result<Vec<String>>> + Send + 't>>
            where
                'a: 't,
                Self: 't,
            {
                Box::pin(async { unimplemented!() })
            }
            fn get_schema<'a, 'b, 'c, 't>(
                &'a self,
                _: &'b str,
                _: Option<&'c str>,
            ) -> Pin<Box<dyn Future<Output = manta_core::error::Result<SchemaSummary>> + Send + 't>>
            where
                'a: 't,
                'b: 't,
                'c: 't,
                Self: 't,
            {
                Box::pin(async { unimplemented!() })
            }
            fn fetch_page<'a, 'b, 't>(
                &'a self,
                _: &'b str,
                _: PageRequest,
            ) -> Pin<Box<dyn Future<Output = manta_core::error::Result<QueryResult>> + Send + 't>>
            where
                'a: 't,
                'b: 't,
                Self: 't,
            {
                Box::pin(async { unimplemented!() })
            }
            fn execute_read<'a, 'b, 'c, 't>(
                &'a self,
                _: &'b str,
                _: &'c str,
                _: Option<usize>,
            ) -> Pin<Box<dyn Future<Output = manta_core::error::Result<QueryResult>> + Send + 't>>
            where
                'a: 't,
                'b: 't,
                'c: 't,
                Self: 't,
            {
                self.execute_read_calls.fetch_add(1, Ordering::SeqCst);
                let res = self
                    .read_result
                    .clone()
                    .expect("execute_read should not be called when explain_query returns Some");
                Box::pin(async move { Ok(res) })
            }
            fn explain_query<'a, 'b, 'c, 't>(
                &'a self,
                _database: &'b str,
                _sql: &'c str,
                _analyze: bool,
            ) -> Pin<
                Box<
                    dyn Future<Output = manta_core::error::Result<Option<QueryResult>>>
                        + Send
                        + 't,
                >,
            >
            where
                'a: 't,
                'b: 't,
                'c: 't,
                Self: 't,
            {
                self.explain_calls.fetch_add(1, Ordering::SeqCst);
                let res = self.explain_result.clone();
                Box::pin(async move { Ok(res) })
            }
            fn execute_write<'a, 'b, 'c, 't>(
                &'a self,
                _: &'b str,
                _: &'c str,
            ) -> Pin<Box<dyn Future<Output = manta_core::error::Result<QueryResult>> + Send + 't>>
            where
                'a: 't,
                'b: 't,
                'c: 't,
                Self: 't,
            {
                Box::pin(async { unimplemented!() })
            }
            fn apply_edits<'a, 'b, 'c, 'd, 't>(
                &'a self,
                _: &'b str,
                _: &'c str,
                _: &'d [CellEdit],
            ) -> Pin<Box<dyn Future<Output = manta_core::error::Result<u64>> + Send + 't>>
            where
                'a: 't,
                'b: 't,
                'c: 't,
                'd: 't,
                Self: 't,
            {
                Box::pin(async { unimplemented!() })
            }
            fn close<'a, 't>(
                &'a self,
            ) -> Pin<Box<dyn Future<Output = manta_core::error::Result<()>> + Send + 't>>
            where
                'a: 't,
                Self: 't,
            {
                Box::pin(async { Ok(()) })
            }
        }

        let driver = MockExplainDriver {
            explain_calls: AtomicUsize::new(0),
            execute_read_calls: AtomicUsize::new(0),
            explain_result: Some(pg_result(PG_ANALYZE)),
            read_result: None,
        };

        // Write statement must be rejected BEFORE calling explain_query.
        let rejected = run_explain(
            &driver,
            EngineKind::Postgres,
            AccessMode::AutoApprove,
            "db",
            "DELETE FROM orders",
            false,
        )
        .await;
        assert!(rejected.is_err());
        assert_eq!(driver.explain_calls.load(Ordering::SeqCst), 0);
        assert_eq!(driver.execute_read_calls.load(Ordering::SeqCst), 0);

        let plan = run_explain(
            &driver,
            EngineKind::Postgres,
            AccessMode::ReadOnly,
            "db",
            "SELECT * FROM orders;",
            true,
        )
        .await
        .unwrap();
        assert_eq!(driver.explain_calls.load(Ordering::SeqCst), 1);
        assert_eq!(driver.execute_read_calls.load(Ordering::SeqCst), 0);
        assert_eq!(plan.roots[0].op, "Hash Join");

        // When explain_query returns Ok(None), fall back to wrap_explain_sql + execute_read.
        let fallback_driver = MockExplainDriver {
            explain_calls: AtomicUsize::new(0),
            execute_read_calls: AtomicUsize::new(0),
            explain_result: None,
            read_result: Some(pg_result(PG_ANALYZE)),
        };
        let fallback_plan = run_explain(
            &fallback_driver,
            EngineKind::Postgres,
            AccessMode::ReadOnly,
            "db",
            "SELECT * FROM orders;",
            false,
        )
        .await
        .unwrap();
        assert_eq!(fallback_driver.explain_calls.load(Ordering::SeqCst), 1);
        assert_eq!(fallback_driver.execute_read_calls.load(Ordering::SeqCst), 1);
        assert_eq!(fallback_plan.roots[0].op, "Hash Join");
    }
}
