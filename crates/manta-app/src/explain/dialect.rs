//! Domain dialect trait and exhaustive 3-state registration for SQL `EXPLAIN` plans.

use manta_core::connection::EngineKind;
use manta_core::driver::QueryResult;
use manta_core::engine_spec::DialectSupport;

use super::{Plan, PlanNode, Severity, finalize_plan, parse};

/// Engine-specific `EXPLAIN` syntax wrapping and plan output parsing.
pub trait ExplainDialect: Send + Sync {
    /// Whether this engine supports executing `EXPLAIN ANALYZE` (live measurement).
    fn supports_analyze(&self) -> bool;

    /// Wraps one validated read-only statement in this engine's `EXPLAIN` form.
    fn wrap_explain_sql(&self, sql: &str, analyze: bool) -> String;

    /// Parses the database's `EXPLAIN` result set into a rated [`Plan`].
    fn parse_plan(&self, result: &QueryResult) -> Result<Plan, String>;
}

pub struct PostgresExplain;
pub struct MySqlExplain;
pub struct MariaDbExplain;
pub struct SqliteExplain;
pub struct TabularExplain;
pub struct TrinoExplain;
pub struct ExplainPlanFor;
pub struct SnowflakeExplain;
pub struct BigQueryExplain;
pub struct MongoExplain;

static POSTGRES_EXPLAIN: PostgresExplain = PostgresExplain;
static MYSQL_EXPLAIN: MySqlExplain = MySqlExplain;
static MARIADB_EXPLAIN: MariaDbExplain = MariaDbExplain;
static SQLITE_EXPLAIN: SqliteExplain = SqliteExplain;
static TABULAR_EXPLAIN: TabularExplain = TabularExplain;
static TRINO_EXPLAIN: TrinoExplain = TrinoExplain;
static EXPLAIN_PLAN_FOR: ExplainPlanFor = ExplainPlanFor;
static SNOWFLAKE_EXPLAIN: SnowflakeExplain = SnowflakeExplain;
static BIGQUERY_EXPLAIN: BigQueryExplain = BigQueryExplain;
static MONGO_EXPLAIN: MongoExplain = MongoExplain;

const BIGQUERY_MEDIUM_SCAN_BYTES: u64 = 1_073_741_824; // 1 GiB
const MONGO_HIGH_COLLSCAN_DOCS: u64 = 1_000;

fn postgres_unweighed(_node: &PlanNode) -> Severity {
    Severity::Neutral
}

fn sqlite_unweighed(node: &PlanNode) -> Severity {
    let upper = node.title().to_uppercase();
    let suspicious = (upper.starts_with("SCAN ") && !upper.contains(" USING "))
        || upper.starts_with("USE TEMP B-TREE");
    if suspicious {
        Severity::Medium
    } else {
        Severity::Low
    }
}

fn tabular_unweighed(node: &PlanNode) -> Severity {
    let upper = node.title().to_uppercase();
    let suspicious = upper.starts_with("TABLE SCAN")
        || upper.starts_with("TABLESCAN")
        || upper.contains("TEMPORARY")
        || node.op.to_uppercase().ends_with("· ALL")
        || node.details.iter().any(|d| {
            let d = d.to_uppercase();
            d.contains("USING TEMPORARY") || d.contains("USING FILESORT")
        });
    if suspicious {
        Severity::Medium
    } else {
        Severity::Low
    }
}

impl ExplainDialect for PostgresExplain {
    fn supports_analyze(&self) -> bool {
        true
    }

    fn wrap_explain_sql(&self, sql: &str, analyze: bool) -> String {
        if analyze {
            format!("EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) {sql}")
        } else {
            format!("EXPLAIN (FORMAT JSON) {sql}")
        }
    }

    fn parse_plan(&self, result: &QueryResult) -> Result<Plan, String> {
        let plan = parse::parse_postgres(&parse::first_cell_text(result)?)?;
        Ok(finalize_plan(result, plan, postgres_unweighed))
    }
}

impl ExplainDialect for MySqlExplain {
    fn supports_analyze(&self) -> bool {
        true
    }

    fn wrap_explain_sql(&self, sql: &str, analyze: bool) -> String {
        if analyze {
            format!("EXPLAIN ANALYZE {sql}")
        } else {
            format!("EXPLAIN FORMAT=TREE {sql}")
        }
    }

    fn parse_plan(&self, result: &QueryResult) -> Result<Plan, String> {
        let plan = parse::parse_mysql(result)?;
        Ok(finalize_plan(result, plan, tabular_unweighed))
    }
}

impl ExplainDialect for MariaDbExplain {
    fn supports_analyze(&self) -> bool {
        TABULAR_EXPLAIN.supports_analyze()
    }

    fn wrap_explain_sql(&self, sql: &str, analyze: bool) -> String {
        TABULAR_EXPLAIN.wrap_explain_sql(sql, analyze)
    }

    fn parse_plan(&self, result: &QueryResult) -> Result<Plan, String> {
        TABULAR_EXPLAIN.parse_plan(result)
    }
}

impl ExplainDialect for SqliteExplain {
    fn supports_analyze(&self) -> bool {
        false
    }

    fn wrap_explain_sql(&self, sql: &str, _analyze: bool) -> String {
        format!("EXPLAIN QUERY PLAN {sql}")
    }

    fn parse_plan(&self, result: &QueryResult) -> Result<Plan, String> {
        let plan = parse::parse_sqlite(result)?;
        Ok(finalize_plan(result, plan, sqlite_unweighed))
    }
}

impl ExplainDialect for TabularExplain {
    fn supports_analyze(&self) -> bool {
        false
    }

    fn wrap_explain_sql(&self, sql: &str, _analyze: bool) -> String {
        format!("EXPLAIN {sql}")
    }

    fn parse_plan(&self, result: &QueryResult) -> Result<Plan, String> {
        Ok(finalize_plan(
            result,
            parse::parse_tabular(result),
            tabular_unweighed,
        ))
    }
}

/// Strips leading whitespace and Trino 400+ box-drawing tree prefixes (`│`, `├─`, `└─`) or
/// classic `- ` markers, returning `(operator_column, has_operator_marker, rest)`.
///
/// Measuring `operator_column` at the start of the operator text ensures that Trino 400+'s
/// `Output[...]` at column `c` is the parent of `└─ InnerJoin[...]` whose `└─` sits at column `c`
/// and whose operator text starts at column `c + 3`.
fn strip_trino_tree_prefix(raw_line: &str) -> (usize, bool, &str) {
    let mut col = 0usize;
    let mut byte_idx = 0usize;
    for (idx, ch) in raw_line.char_indices() {
        if ch == ' ' || ch == '│' {
            col += 1;
            byte_idx = idx + ch.len_utf8();
        } else {
            break;
        }
    }
    let rest = &raw_line[byte_idx..];
    if let Some(after) = rest.strip_prefix("├─").or_else(|| rest.strip_prefix("└─")) {
        col += 2;
        let mut inner_bytes = 0usize;
        for (idx, ch) in after.char_indices() {
            if matches!(ch, '─' | ' ') {
                col += 1;
                inner_bytes = idx + ch.len_utf8();
            } else {
                break;
            }
        }
        let cleaned = &after[inner_bytes..];
        if let Some(stripped) = cleaned.strip_prefix("- ") {
            return (col + 2, true, stripped.trim());
        }
        return (col, true, cleaned.trim());
    }
    if let Some(after) = rest.strip_prefix("- ") {
        return (col + 2, true, after.trim());
    }
    (col, false, rest.trim())
}

/// Returns `true` when `line` starts with a Trino operator header like `Output[...]` or
/// `TableScan[table = ...]` (uppercase ASCII identifier immediately followed by `[`).
fn is_trino_operator_header(line: &str) -> bool {
    let Some((head, _)) = line.split_once('[') else {
        return false;
    };
    let mut chars = head.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_uppercase())
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn split_trino_op_node(op_line: &str) -> PlanNode {
    let (op, subject) = match op_line.find('[') {
        Some(idx) => {
            let head = op_line[..idx].trim();
            let rest = op_line[idx..].trim();
            (
                head.to_string(),
                (!rest.is_empty()).then(|| rest.to_string()),
            )
        }
        None => (op_line.trim().to_string(), None),
    };
    PlanNode {
        op: if op.is_empty() { "step".into() } else { op },
        subject,
        ..Default::default()
    }
}

/// Parses single-column Trino/Presto text plan output (`Fragment ...`, `- Operator[...]`, and
/// Trino 400+ Unicode box-drawing `│`/`├─`/`└─` trees), falling back to `parse_tabular` when
/// multi-column or unstructured.
fn parse_trino_plan(result: &QueryResult) -> Plan {
    if result.columns.len() > 1 || result.rows.is_empty() {
        return parse::parse_tabular(result);
    }

    let text = result
        .rows
        .iter()
        .filter_map(|row| row.first())
        .map(|v| match v {
            manta_core::driver::Value::Text(s) => s.clone(),
            manta_core::driver::Value::Null => String::new(),
            other => other.to_string(),
        })
        .collect::<Vec<_>>()
        .join("\n");

    fn close(stack: &mut Vec<(usize, PlanNode)>, roots: &mut Vec<PlanNode>, depth: usize) {
        while stack.last().is_some_and(|(d, _)| *d >= depth) {
            let (_, node) = stack.pop().expect("non-empty");
            match stack.last_mut() {
                Some((_, parent)) => parent.children.push(node),
                None => roots.push(node),
            }
        }
    }

    let mut stack: Vec<(usize, PlanNode)> = Vec::new();
    let mut roots: Vec<PlanNode> = Vec::new();
    let mut analyzed = false;
    for raw_line in text.lines() {
        let (depth, has_marker, cleaned) = strip_trino_tree_prefix(raw_line);
        if cleaned.is_empty() {
            continue;
        }
        if cleaned.contains("CPU:") && (cleaned.contains("Input:") || cleaned.contains("Output:")) {
            analyzed = true;
        }
        if cleaned.starts_with("Fragment ") {
            close(&mut stack, &mut roots, 0);
            stack.push((
                0,
                PlanNode {
                    op: cleaned.to_string(),
                    ..Default::default()
                },
            ));
        } else if has_marker || is_trino_operator_header(cleaned) {
            // Keep operators under a Fragment root when indented, or at root when unindented.
            let node_depth = if stack.is_empty() { 0 } else { depth.max(1) };
            close(&mut stack, &mut roots, node_depth);
            stack.push((node_depth, split_trino_op_node(cleaned)));
        } else if let Some((_, last)) = stack.last_mut() {
            last.details.push(cleaned.to_string());
        }
    }
    close(&mut stack, &mut roots, 0);

    if roots.is_empty() {
        let mut plan = parse::parse_tabular(result);
        plan.analyzed = analyzed;
        plan
    } else {
        Plan {
            roots,
            analyzed,
            ..Default::default()
        }
    }
}

impl ExplainDialect for TrinoExplain {
    fn supports_analyze(&self) -> bool {
        true
    }

    fn wrap_explain_sql(&self, sql: &str, analyze: bool) -> String {
        if analyze {
            format!("EXPLAIN ANALYZE {sql}")
        } else {
            format!("EXPLAIN {sql}")
        }
    }

    fn parse_plan(&self, result: &QueryResult) -> Result<Plan, String> {
        Ok(finalize_plan(
            result,
            parse_trino_plan(result),
            tabular_unweighed,
        ))
    }
}

impl ExplainDialect for ExplainPlanFor {
    fn supports_analyze(&self) -> bool {
        false
    }

    fn wrap_explain_sql(&self, sql: &str, _analyze: bool) -> String {
        format!("EXPLAIN PLAN FOR {sql}")
    }

    fn parse_plan(&self, result: &QueryResult) -> Result<Plan, String> {
        Ok(finalize_plan(
            result,
            parse::parse_tabular(result),
            tabular_unweighed,
        ))
    }
}

impl ExplainDialect for SnowflakeExplain {
    fn supports_analyze(&self) -> bool {
        false
    }

    fn wrap_explain_sql(&self, sql: &str, _analyze: bool) -> String {
        format!("EXPLAIN USING TABULAR {sql}")
    }

    fn parse_plan(&self, result: &QueryResult) -> Result<Plan, String> {
        Ok(finalize_plan(
            result,
            parse::parse_snowflake(result),
            tabular_unweighed,
        ))
    }
}

impl ExplainDialect for BigQueryExplain {
    fn supports_analyze(&self) -> bool {
        true
    }

    fn wrap_explain_sql(&self, sql: &str, _analyze: bool) -> String {
        // BigQueryDriver::explain_query intercepts run_explain directly (dryRun / queryPlan).
        sql.to_string()
    }

    fn parse_plan(&self, result: &QueryResult) -> Result<Plan, String> {
        let (raw_plan, dry_run_bytes) = parse::parse_bigquery(result)?;
        let mut plan = finalize_plan(result, raw_plan, postgres_unweighed);
        if let Some(bytes) = dry_run_bytes
            && let Some(root) = plan.roots.first_mut()
        {
            root.severity = if bytes >= BIGQUERY_MEDIUM_SCAN_BYTES {
                Severity::Medium
            } else {
                Severity::Low
            };
        }
        Ok(plan)
    }
}

fn mongo_unweighed(node: &PlanNode) -> Severity {
    match node.op.as_str() {
        "COLLSCAN" => {
            let docs_examined = node
                .metrics
                .iter()
                .find_map(|m| m.strip_prefix("docsExamined: "))
                .and_then(|v| v.parse::<u64>().ok())
                .unwrap_or(0);
            if docs_examined > MONGO_HIGH_COLLSCAN_DOCS {
                Severity::High
            } else {
                Severity::Medium
            }
        }
        "SORT" | "$sort" => Severity::Medium,
        "IXSCAN" | "IDHACK" | "COUNT_SCAN" | "PROJECTION_COVERED" | "DISTINCT_SCAN" => {
            Severity::Low
        }
        _ => Severity::Neutral,
    }
}

impl ExplainDialect for MongoExplain {
    fn supports_analyze(&self) -> bool {
        true
    }

    fn wrap_explain_sql(&self, sql: &str, analyze: bool) -> String {
        let base = super::strip_explain(sql).map_or(sql, |(s, _)| s);
        let verbosity = if analyze {
            "executionStats"
        } else {
            "queryPlanner"
        };
        format!(r#"{base}.explain("{verbosity}")"#)
    }

    fn parse_plan(&self, result: &QueryResult) -> Result<Plan, String> {
        let raw_json = parse::mongo_explain_json_text(result)?;
        let parsed = parse::parse_mongodb(&raw_json)?;
        let mut plan = finalize_plan(result, parsed, mongo_unweighed);
        if let Ok(json_val) = serde_json::from_str::<serde_json::Value>(&raw_json)
            && let Ok(pretty) = serde_json::to_string_pretty(&json_val)
        {
            plan.raw = pretty;
        }
        plan.table = None;
        Ok(plan)
    }
}

/// Resolves the [`ExplainDialect`] implementation or explicit gap state for `engine`.
pub fn explain_dialect(engine: EngineKind) -> DialectSupport<dyn ExplainDialect> {
    match engine {
        EngineKind::Postgres => DialectSupport::Supported(&POSTGRES_EXPLAIN),
        EngineKind::MySql => DialectSupport::Supported(&MYSQL_EXPLAIN),
        EngineKind::MariaDb => DialectSupport::Supported(&MARIADB_EXPLAIN),
        EngineKind::Sqlite => DialectSupport::Supported(&SQLITE_EXPLAIN),
        EngineKind::DuckDb
        | EngineKind::ClickHouse
        | EngineKind::MsSql
        | EngineKind::Redshift
        | EngineKind::Doris
        | EngineKind::StarRocks
        | EngineKind::QuestDb
        | EngineKind::Databricks
        | EngineKind::Athena => DialectSupport::Supported(&TABULAR_EXPLAIN),
        EngineKind::Trino | EngineKind::Presto => DialectSupport::Supported(&TRINO_EXPLAIN),
        EngineKind::Druid | EngineKind::Pinot => DialectSupport::Supported(&EXPLAIN_PLAN_FOR),
        EngineKind::Snowflake => DialectSupport::Supported(&SNOWFLAKE_EXPLAIN),
        EngineKind::BigQuery => DialectSupport::Supported(&BIGQUERY_EXPLAIN),
        EngineKind::MongoDb => DialectSupport::Supported(&MONGO_EXPLAIN),
        EngineKind::Redis | EngineKind::Valkey | EngineKind::KeyDb | EngineKind::Dragonfly => {
            DialectSupport::NotApplicable("A key-value engine has no query execution plan")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::explain::Severity;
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
    fn explain_dialect_three_state_registration_and_analyze_parity() {
        let pg = explain_dialect(EngineKind::Postgres)
            .as_supported()
            .expect("Postgres explain supported");
        assert!(pg.supports_analyze());
        assert_eq!(
            pg.wrap_explain_sql("SELECT 1", false),
            "EXPLAIN (FORMAT JSON) SELECT 1"
        );
        assert_eq!(
            pg.wrap_explain_sql("SELECT 1", true),
            "EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) SELECT 1"
        );

        let mysql = explain_dialect(EngineKind::MySql)
            .as_supported()
            .expect("MySql explain supported");
        assert!(mysql.supports_analyze());
        assert_eq!(
            mysql.wrap_explain_sql("SELECT 1", false),
            "EXPLAIN FORMAT=TREE SELECT 1"
        );
        assert_eq!(
            mysql.wrap_explain_sql("SELECT 1", true),
            "EXPLAIN ANALYZE SELECT 1"
        );

        let maria = explain_dialect(EngineKind::MariaDb)
            .as_supported()
            .expect("MariaDb explain supported");
        assert!(!maria.supports_analyze());
        assert_eq!(maria.wrap_explain_sql("SELECT 1", true), "EXPLAIN SELECT 1");

        let sqlite = explain_dialect(EngineKind::Sqlite)
            .as_supported()
            .expect("Sqlite explain supported");
        assert!(!sqlite.supports_analyze());
        assert_eq!(
            sqlite.wrap_explain_sql("SELECT 1", true),
            "EXPLAIN QUERY PLAN SELECT 1"
        );

        for engine in [
            EngineKind::DuckDb,
            EngineKind::ClickHouse,
            EngineKind::MsSql,
            EngineKind::Redshift,
            EngineKind::Doris,
            EngineKind::StarRocks,
            EngineKind::QuestDb,
        ] {
            let tabular = explain_dialect(engine)
                .as_supported()
                .unwrap_or_else(|| panic!("{engine:?} should use TabularExplain"));
            assert!(!tabular.supports_analyze(), "{engine:?}");
            assert_eq!(
                tabular.wrap_explain_sql("SELECT 1", false),
                "EXPLAIN SELECT 1"
            );
            assert_eq!(
                tabular.wrap_explain_sql("SELECT 1", true),
                "EXPLAIN SELECT 1"
            );
        }

        for engine in [EngineKind::Trino, EngineKind::Presto] {
            let trino = explain_dialect(engine)
                .as_supported()
                .unwrap_or_else(|| panic!("{engine:?} should use TrinoExplain"));
            assert!(trino.supports_analyze(), "{engine:?}");
            assert_eq!(
                trino.wrap_explain_sql("SELECT 1", false),
                "EXPLAIN SELECT 1"
            );
            assert_eq!(
                trino.wrap_explain_sql("SELECT 1", true),
                "EXPLAIN ANALYZE SELECT 1"
            );
        }

        for engine in [EngineKind::Druid, EngineKind::Pinot] {
            let epf = explain_dialect(engine)
                .as_supported()
                .unwrap_or_else(|| panic!("{engine:?} should use ExplainPlanFor"));
            assert!(!epf.supports_analyze(), "{engine:?}");
            assert_eq!(
                epf.wrap_explain_sql("SELECT 1", false),
                "EXPLAIN PLAN FOR SELECT 1"
            );
            assert_eq!(
                epf.wrap_explain_sql("SELECT 1", true),
                "EXPLAIN PLAN FOR SELECT 1"
            );
        }

        let mongo = explain_dialect(EngineKind::MongoDb)
            .as_supported()
            .expect("MongoDb explain supported");
        assert!(mongo.supports_analyze());
        assert_eq!(
            mongo.wrap_explain_sql("db.users.find({})", false),
            r#"db.users.find({}).explain("queryPlanner")"#
        );
        assert_eq!(
            mongo.wrap_explain_sql("db.users.find({})", true),
            r#"db.users.find({}).explain("executionStats")"#
        );
        assert!(matches!(
            explain_dialect(EngineKind::Redis),
            DialectSupport::NotApplicable(_)
        ));

        for &engine in EngineKind::ALL {
            let features = engine.spec().features;
            let support = explain_dialect(engine);
            assert_eq!(
                support.is_supported(),
                features.supports_explain,
                "{engine:?} explain support mismatch"
            );
            assert_eq!(
                support.as_supported().is_some_and(|d| d.supports_analyze()),
                features.supports_explain_analyze,
                "{engine:?} analyze support mismatch"
            );
        }
    }

    #[test]
    fn tabular_explain_parses_analytical_and_sqlserver_plans() {
        let qr = result(
            &["explain_key", "explain_value"],
            vec![vec![
                Value::Text("physical_plan".into()),
                Value::Text("SEQ_SCAN orders".into()),
            ]],
        );
        for engine in [
            EngineKind::DuckDb,
            EngineKind::ClickHouse,
            EngineKind::MsSql,
            EngineKind::Redshift,
            EngineKind::Doris,
            EngineKind::StarRocks,
            EngineKind::QuestDb,
        ] {
            let dialect = explain_dialect(engine).as_supported().unwrap();
            let plan = dialect.parse_plan(&qr).unwrap();
            assert_eq!(plan.roots.len(), 1);
            assert_eq!(plan.roots[0].op, "step");
            assert_eq!(plan.roots[0].severity, Severity::Low);
            assert!(plan.table.is_some());
            assert!(plan.raw.contains("SEQ_SCAN orders"));
            let wrapped = dialect.wrap_explain_sql("SELECT 1", false);
            assert_eq!(
                manta_core::classifier::QueryClassifier::classify(engine, &wrapped).kind,
                manta_core::classifier::StatementKind::Read,
                "{engine:?}: {wrapped}"
            );
        }
    }

    #[test]
    fn wave2_trino_explain_and_explain_plan_for_parse_and_classify_as_read() {
        let trino_qr = result(
            &["Query Plan"],
            vec![vec![Value::Text(
                "Fragment 0 [SINGLE]\n    Output layout: [id]\n    - Output[id]\n        CPU: 1.00ms, Input: 10 rows, Output: 10 rows\n        - TableScan[table = hive:default:events]\n".into(),
            )]],
        );
        for engine in [EngineKind::Trino, EngineKind::Presto] {
            let dialect = explain_dialect(engine).as_supported().unwrap();
            let plan = dialect.parse_plan(&trino_qr).unwrap();
            assert!(plan.analyzed, "{engine:?} should detect analyze metrics");
            assert_eq!(plan.roots.len(), 1, "{plan:?}");
            assert_eq!(plan.roots[0].op, "Fragment 0 [SINGLE]");
            assert_eq!(plan.roots[0].children.len(), 1);
            assert_eq!(plan.roots[0].children[0].op, "Output");
            assert_eq!(plan.roots[0].children[0].children.len(), 1);
            assert_eq!(plan.roots[0].children[0].children[0].op, "TableScan");
            assert_eq!(
                plan.roots[0].children[0].children[0].severity,
                Severity::Medium
            );
            assert!(plan.raw.contains("TableScan"));

            for analyze in [false, true] {
                let wrapped = dialect.wrap_explain_sql("SELECT id FROM events", analyze);
                assert_eq!(
                    manta_core::classifier::QueryClassifier::classify(engine, &wrapped).kind,
                    manta_core::classifier::StatementKind::Read,
                    "{engine:?} analyze={analyze}: {wrapped}"
                );
            }
        }

        // Trino 400+ Unicode box-drawing (`│`, `├─`, `└─`) nested tree.
        let trino400_qr = result(
            &["Query Plan"],
            vec![vec![Value::Text(
                concat!(
                    "Fragment 0 [SINGLE]\n",
                    "    Output layout: [id]\n",
                    "    Output[columnNames = [id]]\n",
                    "    │   Layout: [id:bigint]\n",
                    "    └─ InnerJoin[criteria = (a = b)]\n",
                    "       ├─ TableScan[table = hive:default:orders]\n",
                    "       │      Layout: [a:bigint]\n",
                    "       └─ LocalExchange[HASH]\n",
                    "          └─ TableScan[table = hive:default:users]\n",
                )
                .into(),
            )]],
        );
        let trino_dialect = explain_dialect(EngineKind::Trino).as_supported().unwrap();
        let trino400_plan = trino_dialect.parse_plan(&trino400_qr).unwrap();
        assert_eq!(trino400_plan.roots.len(), 1);
        let output = &trino400_plan.roots[0].children[0];
        assert_eq!(output.op, "Output");
        assert_eq!(output.details, vec!["Layout: [id:bigint]"]);
        let join = &output.children[0];
        assert_eq!(join.op, "InnerJoin");
        assert_eq!(join.children.len(), 2);
        assert_eq!(join.children[0].op, "TableScan");
        assert_eq!(join.children[0].severity, Severity::Medium);
        assert_eq!(join.children[1].op, "LocalExchange");
        assert_eq!(join.children[1].children[0].op, "TableScan");
        assert_eq!(join.children[1].children[0].severity, Severity::Medium);

        let druid_qr = result(
            &["PLAN", "RESOURCES"],
            vec![vec![
                Value::Text("DruidQueryRel(query=[{\"queryType\":\"scan\"}])".into()),
                Value::Text("[{\"name\":\"wikipedia\",\"type\":\"DATASOURCE\"}]".into()),
            ]],
        );
        let pinot_qr = result(
            &["OPERATOR", "OPERATOR_ID", "PARENT_ID"],
            vec![vec![
                Value::Text("BROKER_REDUCE(limit:10)".into()),
                Value::Int(0),
                Value::Int(-1),
            ]],
        );
        for (engine, qr) in [(EngineKind::Druid, &druid_qr), (EngineKind::Pinot, &pinot_qr)] {
            let dialect = explain_dialect(engine).as_supported().unwrap();
            let plan = dialect.parse_plan(qr).unwrap();
            assert!(!plan.analyzed);
            assert_eq!(plan.roots.len(), 1);
            assert!(plan.table.is_some());

            let wrapped = dialect.wrap_explain_sql("SELECT count(*) FROM events", false);
            assert_eq!(wrapped, "EXPLAIN PLAN FOR SELECT count(*) FROM events");
            assert_eq!(
                manta_core::classifier::QueryClassifier::classify(engine, &wrapped).kind,
                manta_core::classifier::StatementKind::Read,
                "{engine:?}: {wrapped}"
            );
        }
    }

    #[test]
    fn wave3_cloud_explain_dialects_parse_snowflake_bigquery_databricks_athena() {
        // Snowflake tabular plan with parentOperators tree wiring + TableScan severity.
        let sf_dialect = explain_dialect(EngineKind::Snowflake)
            .as_supported()
            .expect("Snowflake explain supported");
        assert!(!sf_dialect.supports_analyze());
        let sf_wrapped = sf_dialect.wrap_explain_sql("SELECT * FROM orders", false);
        assert_eq!(sf_wrapped, "EXPLAIN USING TABULAR SELECT * FROM orders");
        assert_eq!(
            manta_core::classifier::QueryClassifier::classify(EngineKind::Snowflake, &sf_wrapped)
                .kind,
            manta_core::classifier::StatementKind::Read
        );
        let sf_qr = result(
            &[
                "step",
                "id",
                "parentOperators",
                "operation",
                "objects",
                "expressions",
                "partitionsTotal",
                "partitionsAssigned",
                "bytesAssigned",
            ],
            vec![
                vec![
                    Value::Int(1),
                    Value::Int(0),
                    Value::Null,
                    Value::Text("GlobalStats".into()),
                    Value::Null,
                    Value::Null,
                    Value::Int(10),
                    Value::Int(4),
                    Value::Int(2048),
                ],
                vec![
                    Value::Int(1),
                    Value::Int(1),
                    Value::Text("[0]".into()),
                    Value::Text("Result".into()),
                    Value::Null,
                    Value::Text("ORDERS.ID".into()),
                    Value::Null,
                    Value::Null,
                    Value::Null,
                ],
                vec![
                    Value::Int(1),
                    Value::Int(2),
                    Value::Text("[1]".into()),
                    Value::Text("TableScan".into()),
                    Value::Text("ANALYTICS.PUBLIC.ORDERS".into()),
                    Value::Text("ID, AMOUNT".into()),
                    Value::Int(10),
                    Value::Int(4),
                    Value::Int(2048),
                ],
            ],
        );
        let sf_plan = sf_dialect.parse_plan(&sf_qr).unwrap();
        assert!(!sf_plan.analyzed);
        assert_eq!(sf_plan.roots.len(), 1);
        assert_eq!(sf_plan.roots[0].op, "GlobalStats");
        assert_eq!(sf_plan.roots[0].children.len(), 1);
        assert_eq!(sf_plan.roots[0].children[0].op, "Result");
        assert_eq!(sf_plan.roots[0].children[0].children.len(), 1);
        let scan = &sf_plan.roots[0].children[0].children[0];
        assert_eq!(scan.op, "TableScan");
        assert_eq!(scan.subject.as_deref(), Some("ANALYTICS.PUBLIC.ORDERS"));
        assert_eq!(scan.severity, Severity::Medium);
        assert!(scan.metrics.iter().any(|m| m.contains("4/10")));
        assert!(scan.metrics.iter().any(|m| m.contains("2.0 KiB")));

        // Snowflake multi-step plan where Step 1 and Step 2 reuse id = 0 and id = 1.
        let sf_multi_qr = result(
            &["step", "id", "parentOperators", "operation", "objects"],
            vec![
                vec![
                    Value::Int(1),
                    Value::Int(0),
                    Value::Null,
                    Value::Text("GlobalStats".into()),
                    Value::Null,
                ],
                vec![
                    Value::Int(1),
                    Value::Int(1),
                    Value::Text("[0]".into()),
                    Value::Text("TableScan".into()),
                    Value::Text("DB.S.STEP1_TBL".into()),
                ],
                vec![
                    Value::Int(2),
                    Value::Int(0),
                    Value::Null,
                    Value::Text("GlobalStats".into()),
                    Value::Null,
                ],
                vec![
                    Value::Int(2),
                    Value::Int(1),
                    Value::Text("[0]".into()),
                    Value::Text("TableScan".into()),
                    Value::Text("DB.S.STEP2_TBL".into()),
                ],
            ],
        );
        let sf_multi = sf_dialect.parse_plan(&sf_multi_qr).unwrap();
        assert_eq!(sf_multi.roots.len(), 2);
        assert_eq!(sf_multi.roots[0].children.len(), 1);
        assert_eq!(
            sf_multi.roots[0].children[0].subject.as_deref(),
            Some("DB.S.STEP1_TBL")
        );
        assert_eq!(sf_multi.roots[1].children.len(), 1);
        assert_eq!(
            sf_multi.roots[1].children[0].subject.as_deref(),
            Some("DB.S.STEP2_TBL")
        );

        // BigQuery dryRun estimate (< 1 GiB = Low, >= 1 GiB = Medium).
        let bq_dialect = explain_dialect(EngineKind::BigQuery)
            .as_supported()
            .expect("BigQuery explain supported");
        assert!(bq_dialect.supports_analyze());
        let dry_small = result(
            &["bigquery_explain_json"],
            vec![vec![Value::Json(serde_json::json!({
                "mode": "dry_run",
                "total_bytes_processed": 4096,
                "statement_type": "SELECT",
                "referenced_tables": ["proj.ds.orders", "proj.ds.users"],
                "stages": [],
            }))]],
        );
        let plan_small = bq_dialect.parse_plan(&dry_small).unwrap();
        assert!(!plan_small.analyzed);
        assert_eq!(plan_small.roots.len(), 1);
        assert_eq!(plan_small.roots[0].op, "Dry Run Estimate");
        assert_eq!(plan_small.roots[0].subject.as_deref(), Some("SELECT"));
        assert_eq!(plan_small.roots[0].severity, Severity::Low);
        assert_eq!(
            plan_small.roots[0].metrics,
            vec!["Estimated scan: 4.0 KiB", "Referenced tables: 2"]
        );
        assert_eq!(
            plan_small.roots[0].details,
            vec!["proj.ds.orders", "proj.ds.users"]
        );

        let dry_large = result(
            &["bigquery_explain_json"],
            vec![vec![Value::Json(serde_json::json!({
                "mode": "dry_run",
                "total_bytes_processed": 2_147_483_648u64,
                "statement_type": "SELECT",
                "referenced_tables": ["proj.ds.events"],
                "stages": [],
            }))]],
        );
        let plan_large = bq_dialect.parse_plan(&dry_large).unwrap();
        assert_eq!(plan_large.roots[0].severity, Severity::Medium);
        assert!(plan_large.roots[0].metrics[0].contains("2.0 GiB"));

        // BigQuery queryPlan multi-stage tree wired via inputStages with slotMs weights.
        let bq_plan_qr = result(
            &["bigquery_explain_json"],
            vec![vec![Value::Json(serde_json::json!({
                "mode": "query_plan",
                "total_bytes_processed": 10_485_760u64,
                "statement_type": "SELECT",
                "referenced_tables": ["proj.ds.orders"],
                "stages": [
                    {
                        "id": "0",
                        "name": "S00: Input",
                        "inputStages": [],
                        "recordsRead": "1000",
                        "recordsWritten": "200",
                        "slotMs": "300",
                        "shuffleOutputBytes": "1024",
                        "steps": [{"kind": "READ", "substeps": ["$1:id FROM orders"]}]
                    },
                    {
                        "id": "1",
                        "name": "S01: Output",
                        "inputStages": ["0"],
                        "recordsRead": "200",
                        "recordsWritten": "10",
                        "slotMs": "700",
                        "shuffleOutputBytes": "512",
                        "steps": [{"kind": "WRITE", "substeps": ["$1 TO __stage01_output"]}]
                    }
                ],
            }))]],
        );
        let bq_plan = bq_dialect.parse_plan(&bq_plan_qr).unwrap();
        assert!(bq_plan.analyzed);
        assert_eq!(bq_plan.roots.len(), 1);
        assert_eq!(bq_plan.roots[0].op, "S01: Output");
        assert!((bq_plan.roots[0].weight.unwrap() - 0.7).abs() < 1e-6);
        assert_eq!(bq_plan.roots[0].severity, Severity::High);
        assert_eq!(bq_plan.roots[0].children.len(), 1);
        assert_eq!(bq_plan.roots[0].children[0].op, "S00: Input");
        assert!((bq_plan.roots[0].children[0].weight.unwrap() - 0.3).abs() < 1e-6);
        assert_eq!(bq_plan.roots[0].children[0].severity, Severity::High);
        assert!(
            bq_plan.roots[0].children[0]
                .details
                .iter()
                .any(|d| d.contains("READ:"))
        );

        // Databricks & Athena reuse TabularExplain and classify as Read.
        for engine in [EngineKind::Databricks, EngineKind::Athena] {
            let dialect = explain_dialect(engine).as_supported().unwrap();
            assert!(!dialect.supports_analyze(), "{engine:?}");
            let wrapped = dialect.wrap_explain_sql("SELECT 1", false);
            assert_eq!(wrapped, "EXPLAIN SELECT 1");
            assert_eq!(
                manta_core::classifier::QueryClassifier::classify(engine, &wrapped).kind,
                manta_core::classifier::StatementKind::Read,
                "{engine:?}: {wrapped}"
            );
        }
    }

    fn mongo_fixture_qr(json_str: &str) -> QueryResult {
        result(
            &["_id", "document"],
            vec![vec![
                Value::Null,
                Value::Json(serde_json::from_str(json_str).expect("valid fixture JSON")),
            ]],
        )
    }

    #[test]
    fn mongo_explain_wraps_and_parses_collscan_ixscan_and_aggregate() {
        let wrapped_planner = crate::explain::explain_sql(
            EngineKind::MongoDb,
            r#"db.users.find({"email": "a@b.c"})"#,
            false,
        )
        .unwrap();
        assert_eq!(
            wrapped_planner,
            r#"db.users.find({"email": "a@b.c"}).explain("queryPlanner")"#
        );

        let wrapped = crate::explain::explain_sql(
            EngineKind::MongoDb,
            r#"db.users.find({"email": "a@b.c"})"#,
            true,
        )
        .unwrap();
        assert!(wrapped.ends_with(r#".explain("executionStats")"#));

        // Review Focus #3: write pipelines, statement smuggling, and unrecognized chains must be rejected.
        assert!(
            crate::explain::explain_sql(
                EngineKind::MongoDb,
                r#"db.orders.aggregate([{"$out": "x"}])"#,
                true
            )
            .is_err()
        );
        assert!(
            crate::explain::explain_sql(
                EngineKind::MongoDb,
                r#"db.orders.aggregate([{"$merge": {"into": "y"}}])"#,
                true
            )
            .is_err()
        );
        assert!(
            crate::explain::explain_sql(
                EngineKind::MongoDb,
                r#"db.users.find({}).limit(1); db.users.drop()"#,
                false
            )
            .is_err()
        );
        assert!(
            crate::explain::explain_sql(EngineKind::MongoDb, r#"db.users.find({}).evil()"#, false)
                .is_err()
        );
        assert!(
            crate::explain::explain_sql(
                EngineKind::MongoDb,
                r#"db.adminCommand({"killOp": 1, "op": 42})"#,
                false
            )
            .is_err()
        );

        let collscan = crate::explain::parse_plan(
            EngineKind::MongoDb,
            &mongo_fixture_qr(include_str!("fixtures/mongo_find_collscan.json")),
        )
        .unwrap();
        assert!(collscan.analyzed);
        assert_eq!(collscan.execution_ms, Some(18.0));
        assert!(collscan
            .rows()
            .iter()
            .any(|r| r.node.op == "COLLSCAN" && r.node.severity == Severity::High));
        assert!(collscan
            .rows()
            .iter()
            .any(|r| r.node.op == "SORT" && r.node.severity == Severity::Medium));

        let ixscan = crate::explain::parse_plan(
            EngineKind::MongoDb,
            &mongo_fixture_qr(include_str!("fixtures/mongo_find_ixscan.json")),
        )
        .unwrap();
        assert!(ixscan.analyzed);
        assert!(ixscan
            .rows()
            .iter()
            .any(|r| r.node.op == "IXSCAN"
                && r.node.severity == Severity::Low
                && r.node.subject.as_deref() == Some("email_1")
                && r.node.metrics.iter().any(|m| m.starts_with("keysExamined:"))
                && r.node.metrics.iter().any(|m| m.starts_with("indexBounds:"))));

        let agg = crate::explain::parse_plan(
            EngineKind::MongoDb,
            &mongo_fixture_qr(include_str!("fixtures/mongo_agg_stats.json")),
        )
        .unwrap();
        assert!(agg.analyzed);
        assert_eq!(agg.execution_ms, Some(14.0));
        let ops: Vec<&str> = agg.rows().iter().map(|r| r.node.op.as_str()).collect();
        assert!(ops.contains(&"$cursor"), "ops={ops:?}");
        assert!(ops.contains(&"IXSCAN"), "ops={ops:?}");
        assert!(ops.contains(&"$group"), "ops={ops:?}");
        assert!(ops.contains(&"$sort"), "ops={ops:?}");
        assert!(agg
            .rows()
            .iter()
            .any(|r| r.node.op == "$sort" && r.node.severity == Severity::Medium));

        // queryPlanner-only (no executionStats): analyzed == false, COLLSCAN without docsExamined => Medium,
        // IDHACK / COUNT_SCAN / PROJECTION_COVERED => Low.
        let planner_only_json = r#"{
            "queryPlanner": {
                "namespace": "app.logs",
                "winningPlan": {
                    "stage": "PROJECTION_COVERED",
                    "inputStage": {
                        "stage": "OR",
                        "inputStages": [
                            { "stage": "COLLSCAN" },
                            { "stage": "IDHACK" },
                            { "stage": "COUNT_SCAN" }
                        ]
                    }
                }
            }
        }"#;
        let planner_only =
            crate::explain::parse_plan(EngineKind::MongoDb, &mongo_fixture_qr(planner_only_json))
                .unwrap();
        assert!(!planner_only.analyzed);
        assert_eq!(planner_only.table, None);
        assert!(planner_only.raw.contains("\"namespace\": \"app.logs\""));
        assert!(planner_only
            .rows()
            .iter()
            .any(|r| r.node.op == "PROJECTION_COVERED" && r.node.severity == Severity::Low));
        assert!(planner_only
            .rows()
            .iter()
            .any(|r| r.node.op == "COLLSCAN" && r.node.severity == Severity::Medium));
        assert!(planner_only
            .rows()
            .iter()
            .any(|r| r.node.op == "IDHACK" && r.node.severity == Severity::Low));
        assert!(planner_only
            .rows()
            .iter()
            .any(|r| r.node.op == "COUNT_SCAN" && r.node.severity == Severity::Low));

        // Sharded plan (`shards` array inside SHARD_MERGE and top-level `shards` map).
        let sharded_find_json = r#"{
            "executionStats": {
                "executionTimeMillis": 9,
                "executionStages": {
                    "stage": "SHARD_MERGE",
                    "shards": [
                        {
                            "shardName": "shard01",
                            "executionStages": { "stage": "IXSCAN", "indexName": "k_1", "keysExamined": 5 }
                        },
                        {
                            "shardName": "shard02",
                            "executionStages": { "stage": "COLLSCAN", "docsExamined": 50 }
                        }
                    ]
                }
            }
        }"#;
        let sharded =
            crate::explain::parse_plan(EngineKind::MongoDb, &mongo_fixture_qr(sharded_find_json))
                .unwrap();
        assert!(sharded.analyzed);
        assert_eq!(sharded.roots[0].op, "SHARD_MERGE");
        assert_eq!(sharded.roots[0].children.len(), 2);
        assert_eq!(sharded.roots[0].children[0].op, "IXSCAN");
        assert_eq!(sharded.roots[0].children[0].severity, Severity::Low);
        assert_eq!(sharded.roots[0].children[1].op, "COLLSCAN");
        assert_eq!(sharded.roots[0].children[1].severity, Severity::Medium);

        let sharded_agg_json = r#"{
            "shards": {
                "shardA": {
                    "stages": [
                        { "$cursor": { "queryPlanner": { "namespace": "app.events", "winningPlan": { "stage": "COLLSCAN" } } } },
                        { "$group": { "_id": "$kind" } }
                    ]
                }
            }
        }"#;
        let sharded_agg =
            crate::explain::parse_plan(EngineKind::MongoDb, &mongo_fixture_qr(sharded_agg_json))
                .unwrap();
        assert_eq!(sharded_agg.roots.len(), 1);
        assert_eq!(sharded_agg.roots[0].op, "SHARD");
        assert_eq!(sharded_agg.roots[0].subject.as_deref(), Some("shardA"));
        assert!(sharded_agg.rows().iter().any(|r| r.node.op == "COLLSCAN"));

        // Wrapping an already-.explain(...) statement does not double-wrap.
        let rewrapped = crate::explain::explain_sql(
            EngineKind::MongoDb,
            r#"db.users.find({}).explain("queryPlanner")"#,
            true,
        )
        .unwrap();
        assert_eq!(rewrapped, r#"db.users.find({}).explain("executionStats")"#);
    }

    #[test]
    fn unsupported_explain_engines_fail_explicitly() {
        for engine in
            [EngineKind::Redis, EngineKind::Valkey, EngineKind::KeyDb, EngineKind::Dragonfly]
        {
            assert!(crate::explain::explain_sql(engine, "SELECT 1", false).is_err());
            assert!(
                crate::explain::parse_plan(engine, &result(&["x"], vec![])).is_err()
            );
        }
    }
}
