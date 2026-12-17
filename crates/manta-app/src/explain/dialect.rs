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

static POSTGRES_EXPLAIN: PostgresExplain = PostgresExplain;
static MYSQL_EXPLAIN: MySqlExplain = MySqlExplain;
static MARIADB_EXPLAIN: MariaDbExplain = MariaDbExplain;
static SQLITE_EXPLAIN: SqliteExplain = SqliteExplain;
static TABULAR_EXPLAIN: TabularExplain = TabularExplain;
static TRINO_EXPLAIN: TrinoExplain = TrinoExplain;
static EXPLAIN_PLAN_FOR: ExplainPlanFor = ExplainPlanFor;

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

/// Parses single-column Trino/Presto text plan output (`Fragment ...` / `- Operator[...]`),
/// falling back to `parse_tabular` when multi-column or unstructured.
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

    let mut roots: Vec<PlanNode> = Vec::new();
    let mut analyzed = false;
    for raw_line in text.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.contains("CPU:") && (trimmed.contains("Input:") || trimmed.contains("Output:")) {
            analyzed = true;
        }
        if let Some(op_line) = trimmed.strip_prefix("- ") {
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
            roots.push(PlanNode {
                op: if op.is_empty() { "step".into() } else { op },
                subject,
                ..Default::default()
            });
        } else if trimmed.starts_with("Fragment ") {
            roots.push(PlanNode {
                op: trimmed.to_string(),
                ..Default::default()
            });
        } else if let Some(last) = roots.last_mut() {
            last.details.push(trimmed.to_string());
        }
    }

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
        | EngineKind::QuestDb => DialectSupport::Supported(&TABULAR_EXPLAIN),
        EngineKind::Trino | EngineKind::Presto => DialectSupport::Supported(&TRINO_EXPLAIN),
        EngineKind::Druid | EngineKind::Pinot => DialectSupport::Supported(&EXPLAIN_PLAN_FOR),
        EngineKind::MongoDb => DialectSupport::Todo("MongoDB .explain() plan parser"),
        EngineKind::Redis => DialectSupport::NotApplicable("Redis has no query execution plan"),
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

        assert!(matches!(
            explain_dialect(EngineKind::MongoDb),
            DialectSupport::Todo(_)
        ));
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
            assert_eq!(plan.roots.len(), 3, "{plan:?}");
            assert_eq!(plan.roots[1].op, "Output");
            assert_eq!(plan.roots[2].op, "TableScan");
            assert_eq!(plan.roots[2].severity, Severity::Medium);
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
    fn unsupported_explain_engines_fail_explicitly() {
        for engine in [EngineKind::MongoDb, EngineKind::Redis] {
            assert!(crate::explain::explain_sql(engine, "SELECT 1", false).is_err());
            assert!(
                crate::explain::parse_plan(engine, &result(&["x"], vec![])).is_err()
            );
        }
    }
}
