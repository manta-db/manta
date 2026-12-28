//! GPUI-free EXPLAIN plan comparison: baseline history, metric deltas with a 15% noise band,
//! mode/context mismatch guards, structural tree node diffing, and plain-text copy formatting.

use crate::i18n::tr;
use crate::trf;
use chrono::{Local, TimeZone};
use manta_core::connection::EngineKind;

use super::format::{fmt_cost, fmt_ms, fmt_rows};
use super::{Plan, PlanNode};

/// Relative changes strictly below 15% are treated as measurement noise rather than a
/// meaningful speedup or regression.
pub const NOISE_THRESHOLD: f64 = 0.15;

/// One captured EXPLAIN run with its execution context.
#[derive(Debug, Clone, PartialEq)]
pub struct PlanSnapshot {
    pub plan: Plan,
    pub engine: EngineKind,
    pub database: String,
    pub sql: String,
    /// Local wall-clock label captured when the plan arrived, e.g. `14:32:08`.
    pub captured_label: String,
}

impl PlanSnapshot {
    pub fn new(
        plan: Plan,
        engine: EngineKind,
        database: impl Into<String>,
        sql: impl Into<String>,
        at_ms: u64,
    ) -> Self {
        Self {
            plan,
            engine,
            database: database.into(),
            sql: sql.into(),
            captured_label: fmt_clock_hms(at_ms),
        }
    }
}

/// Formats epoch milliseconds as local `HH:MM:SS`.
pub fn fmt_clock_hms(at_ms: u64) -> String {
    Local
        .timestamp_millis_opt(at_ms as i64)
        .single()
        .unwrap_or_else(|| Local.timestamp_millis_opt(0).unwrap())
        .format("%H:%M:%S")
        .to_string()
}

/// Baseline plan held for comparison in a Query tab.
#[derive(Debug, Clone, PartialEq)]
pub struct BaselineSlot {
    pub snapshot: PlanSnapshot,
    pub pinned: bool,
}

/// In-memory per-tab baseline & current plan state.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PlanHistory {
    pub current: Option<PlanSnapshot>,
    pub baseline: Option<BaselineSlot>,
}

impl PlanHistory {
    /// Records a newly run plan. If a baseline is pinned, it stays locked; otherwise the
    /// previous current plan becomes the unpinned baseline.
    pub fn push(&mut self, next: PlanSnapshot) {
        if let Some(prev) = self.current.replace(next) {
            let keep_pinned = self.baseline.as_ref().is_some_and(|b| b.pinned);
            if !keep_pinned {
                self.baseline = Some(BaselineSlot {
                    snapshot: prev,
                    pinned: false,
                });
            }
        }
    }

    /// Pins the current plan as baseline, or unpins if the baseline is already pinned to the
    /// exact same snapshot as `current`.
    pub fn toggle_pin_current(&mut self) {
        let Some(cur) = self.current.clone() else {
            return;
        };
        if let Some(slot) = &mut self.baseline
            && slot.pinned
            && slot.snapshot == cur
        {
            slot.pinned = false;
            return;
        }
        self.baseline = Some(BaselineSlot {
            snapshot: cur,
            pinned: true,
        });
    }

    /// Toggles the pinned flag on the existing baseline slot without changing which snapshot it
    /// holds.
    pub fn toggle_pin_baseline(&mut self) {
        if let Some(slot) = &mut self.baseline {
            slot.pinned = !slot.pinned;
        }
    }

    /// Clears the stored baseline.
    pub fn clear_baseline(&mut self) {
        self.baseline = None;
    }

    /// True when the baseline is pinned to the current snapshot.
    pub fn is_current_pinned(&self) -> bool {
        matches!(
            (&self.baseline, &self.current),
            (Some(b), Some(c)) if b.pinned && b.snapshot == *c
        )
    }

    /// True when a baseline exists and differs from the exact same pinned-before-rerun state
    /// (still `true` if the user actually ran the same query twice and got two captures).
    pub fn has_baseline(&self) -> bool {
        self.baseline.is_some()
    }

    /// True when baseline is pinned to `current` before any subsequent Explain has run.
    pub fn waiting_for_next_run(&self) -> bool {
        matches!(
            (&self.baseline, &self.current),
            (Some(b), Some(c)) if b.pinned && b.snapshot == *c
        )
    }
}

/// Direction of a numeric metric change (where lower is better).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeltaVerdict {
    /// Decreased by at least [`NOISE_THRESHOLD`].
    Improved,
    /// Increased by at least [`NOISE_THRESHOLD`].
    Regressed,
    /// Absolute relative change strictly below [`NOISE_THRESHOLD`], or informational only.
    Noise,
}

/// How to format a metric's values.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MetricUnit {
    Ms,
    Cost,
    Rows,
    Count,
}

/// One before/after metric comparison.
#[derive(Debug, Clone, PartialEq)]
pub struct MetricDelta {
    pub label: &'static str,
    pub unit: MetricUnit,
    pub before: f64,
    pub after: f64,
    /// Relative change `(after - before) / before`, or `None` when `before == 0 && after > 0`.
    pub ratio: Option<f64>,
    pub verdict: DeltaVerdict,
}

impl MetricDelta {
    /// Computes a lower-is-better metric delta with the 15% noise threshold.
    pub fn lower_is_better(label: &'static str, unit: MetricUnit, before: f64, after: f64) -> Self {
        let (ratio, verdict) = if before == 0.0 && after == 0.0 {
            (Some(0.0), DeltaVerdict::Noise)
        } else if before == 0.0 {
            (None, DeltaVerdict::Regressed)
        } else {
            let r = (after - before) / before;
            let v = if r <= -NOISE_THRESHOLD {
                DeltaVerdict::Improved
            } else if r >= NOISE_THRESHOLD {
                DeltaVerdict::Regressed
            } else {
                DeltaVerdict::Noise
            };
            (Some(r), v)
        };
        Self {
            label,
            unit,
            before,
            after,
            ratio,
            verdict,
        }
    }

    /// Informational count comparison (never colored green/red).
    pub fn count(label: &'static str, before: usize, after: usize) -> Self {
        Self {
            label,
            unit: MetricUnit::Count,
            before: before as f64,
            after: after as f64,
            ratio: None,
            verdict: DeltaVerdict::Noise,
        }
    }

    pub fn fmt_before(&self) -> String {
        fmt_metric_value(self.unit, self.before)
    }

    pub fn fmt_after(&self) -> String {
        fmt_metric_value(self.unit, self.after)
    }

    /// Compact change badge: `-87%`, `+42%`, `~`, or `+new` (when `before == 0 && after > 0`).
    pub fn badge(&self) -> String {
        if self.unit == MetricUnit::Count {
            let diff = self.after as isize - self.before as isize;
            return match diff.cmp(&0) {
                std::cmp::Ordering::Equal => "~".into(),
                std::cmp::Ordering::Greater => format!("+{diff}"),
                std::cmp::Ordering::Less => format!("{diff}"),
            };
        }
        match (self.verdict, self.ratio) {
            (DeltaVerdict::Noise, _) => "~".into(),
            (_, Some(r)) => {
                let pct = (r * 100.0).round() as i64;
                if pct > 0 {
                    format!("+{pct}%")
                } else {
                    format!("{pct}%")
                }
            }
            (DeltaVerdict::Regressed, None) => format!("+{}", tr("new")),
            (DeltaVerdict::Improved, None) => "-100%".into(),
        }
    }
}

fn fmt_metric_value(unit: MetricUnit, v: f64) -> String {
    match unit {
        MetricUnit::Ms => fmt_ms(v),
        MetricUnit::Cost => fmt_cost(v),
        MetricUnit::Rows => fmt_rows(v),
        MetricUnit::Count => format!("{}", v.round() as u64),
    }
}

/// Non-fatal warnings surfaced in the compare strip when the two plans aren't apples-to-apples.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CompareWarning {
    /// One plan is an estimate (`EXPLAIN`) and the other is measured (`EXPLAIN ANALYZE`).
    ModeMismatch {
        baseline_analyzed: bool,
        current_analyzed: bool,
    },
    /// Engine or target database changed between the two runs.
    ContextChanged,
}

impl CompareWarning {
    pub fn message(&self) -> &'static str {
        match self {
            Self::ModeMismatch { .. } => {
                tr("Estimate vs Analyze — execution timings are not directly comparable")
            }
            Self::ContextChanged => tr("Engine or database changed between baseline and current"),
        }
    }
}

/// Diff status for one flattened node on either the Baseline or Current side.
#[derive(Debug, Clone, PartialEq)]
pub enum NodeDiff {
    Unchanged,
    MetricChanged(MetricDelta),
    OpChanged {
        other_op: String,
        metric_delta: Option<MetricDelta>,
    },
    Removed,
    Added,
}

/// One row rendered in either side of the Compare tree.
#[derive(Debug, Clone, PartialEq)]
pub struct ComparedRow {
    pub depth: usize,
    pub node: PlanNode,
    pub diff: NodeDiff,
}

/// Full comparison result between a baseline snapshot and the current snapshot.
#[derive(Debug, Clone, PartialEq)]
pub struct PlanComparison {
    pub metrics: Vec<MetricDelta>,
    pub warnings: Vec<CompareWarning>,
    pub baseline_rows: Vec<ComparedRow>,
    pub current_rows: Vec<ComparedRow>,
    pub structural_changes: usize,
    pub metric_changes: usize,
}

impl PlanComparison {
    /// Total significant changes (structural + metric >= 15%) for subtle tab badge display.
    pub fn notable_change_count(&self) -> usize {
        self.structural_changes + self.metric_changes
    }
}

/// Extracts total cost for a node: PostgreSQL `node.cost`, else MySQL `cost=…` inside `metrics`.
pub fn node_total_cost(node: &PlanNode) -> Option<f64> {
    if let Some((_, total)) = node.cost {
        return Some(total);
    }
    for m in &node.metrics {
        for tok in m.split_whitespace() {
            if let Some(rest) = tok.strip_prefix("cost=") {
                let target = rest.rsplit("..").next().unwrap_or(rest);
                if let Ok(v) = target.parse::<f64>() {
                    return Some(v);
                }
            }
        }
    }
    None
}

fn plan_execution_ms(plan: &Plan) -> Option<f64> {
    if !plan.analyzed {
        return None;
    }
    if let Some(ms) = plan.execution_ms {
        return Some(ms);
    }
    let roots: Vec<f64> = plan.roots.iter().filter_map(|r| r.total_ms).collect();
    (!roots.is_empty()).then(|| roots.into_iter().sum())
}

fn plan_total_cost(plan: &Plan) -> Option<f64> {
    let costs: Vec<f64> = plan.roots.iter().filter_map(node_total_cost).collect();
    (!costs.is_empty()).then(|| costs.into_iter().sum())
}

fn plan_rows_value(plan: &Plan, use_actual: bool) -> Option<f64> {
    let vals: Vec<f64> = plan
        .roots
        .iter()
        .filter_map(|r| {
            if use_actual {
                r.actual_rows.map(|rows| rows * r.loops.unwrap_or(1.0))
            } else {
                r.est_rows
            }
        })
        .collect();
    (!vals.is_empty()).then(|| vals.into_iter().sum())
}

/// Primary comparable metric for an individual node: `self_ms` when analyzed, else `total_ms`,
/// else `cost`, else `est_rows`.
fn node_primary_metric(node: &PlanNode, both_analyzed: bool) -> Option<(MetricUnit, f64)> {
    if both_analyzed
        && let Some(ms) = node.self_ms.or(node.total_ms)
    {
        return Some((MetricUnit::Ms, ms));
    }
    if let Some(cost) = node_total_cost(node) {
        return Some((MetricUnit::Cost, cost));
    }
    node.est_rows.map(|r| (MetricUnit::Rows, r))
}

/// Extracts the target table/relation name from a node's `subject` for Pass-2 operator-change
/// matching (e.g. `"users u · users_pkey"` → `"users"`, `"users USING INDEX idx"` → `"users"`).
fn target_relation(node: &PlanNode) -> Option<String> {
    let subject = node.subject.as_deref()?.trim();
    if subject.is_empty() {
        return None;
    }
    let head = subject
        .split([' ', '·', '('])
        .next()
        .unwrap_or("")
        .trim_matches(|c| c == '"' || c == '`' || c == '[' || c == ']');
    if head.is_empty() {
        None
    } else {
        Some(head.to_ascii_lowercase())
    }
}

/// Compares `baseline` against `current` and returns top-level metric deltas, warnings, and
/// per-node structural/metric diffs for both sides.
pub fn compare_plans(baseline: &PlanSnapshot, current: &PlanSnapshot) -> PlanComparison {
    let mut warnings = Vec::new();
    let both_analyzed = baseline.plan.analyzed && current.plan.analyzed;
    if baseline.plan.analyzed != current.plan.analyzed {
        warnings.push(CompareWarning::ModeMismatch {
            baseline_analyzed: baseline.plan.analyzed,
            current_analyzed: current.plan.analyzed,
        });
    }
    if baseline.engine != current.engine || baseline.database != current.database {
        warnings.push(CompareWarning::ContextChanged);
    }

    let mut metrics = Vec::new();
    if both_analyzed
        && let (Some(b), Some(c)) = (
            plan_execution_ms(&baseline.plan),
            plan_execution_ms(&current.plan),
        )
    {
        metrics.push(MetricDelta::lower_is_better(
            tr("Execution"),
            MetricUnit::Ms,
            b,
            c,
        ));
    }
    if let (Some(b), Some(c)) = (baseline.plan.planning_ms, current.plan.planning_ms) {
        metrics.push(MetricDelta::lower_is_better(
            tr("Planning"),
            MetricUnit::Ms,
            b,
            c,
        ));
    }
    if let (Some(b), Some(c)) = (
        plan_total_cost(&baseline.plan),
        plan_total_cost(&current.plan),
    ) {
        metrics.push(MetricDelta::lower_is_better(
            tr("Cost"),
            MetricUnit::Cost,
            b,
            c,
        ));
    }
    if let (Some(b), Some(c)) = (
        plan_rows_value(&baseline.plan, both_analyzed),
        plan_rows_value(&current.plan, both_analyzed),
    ) {
        metrics.push(MetricDelta::lower_is_better(
            tr("Rows"),
            MetricUnit::Rows,
            b,
            c,
        ));
    }

    let b_flat = baseline.plan.rows();
    let c_flat = current.plan.rows();
    metrics.push(MetricDelta::count(tr("Nodes"), b_flat.len(), c_flat.len()));

    // Two-pass greedy 1-to-1 pairing between baseline and current rows.
    let mut b_pair: Vec<Option<(usize, bool)>> = vec![None; b_flat.len()]; // (cur_idx, exact)
    let mut c_pair: Vec<Option<(usize, bool)>> = vec![None; c_flat.len()]; // (base_idx, exact)

    // Pass 1: exact (op, subject) match, preferring identical depth first.
    for same_depth_only in [true, false] {
        for (bi, brow) in b_flat.iter().enumerate() {
            if b_pair[bi].is_some() {
                continue;
            }
            let found = c_flat.iter().enumerate().position(|(ci, crow)| {
                c_pair[ci].is_none()
                    && (!same_depth_only || crow.depth == brow.depth)
                    && crow.node.op == brow.node.op
                    && crow.node.subject == brow.node.subject
            });
            if let Some(ci) = found {
                b_pair[bi] = Some((ci, true));
                c_pair[ci] = Some((bi, true));
            }
        }
    }

    // Pass 2: operator changed on the same target relation (e.g. Seq Scan -> Index Scan).
    for (bi, brow) in b_flat.iter().enumerate() {
        if b_pair[bi].is_some() {
            continue;
        }
        let Some(rel) = target_relation(brow.node) else {
            continue;
        };
        let found = c_flat.iter().enumerate().position(|(ci, crow)| {
            c_pair[ci].is_none() && target_relation(crow.node).as_deref() == Some(rel.as_str())
        });
        if let Some(ci) = found {
            b_pair[bi] = Some((ci, false));
            c_pair[ci] = Some((bi, false));
        }
    }

    let mut structural_changes = 0usize;
    let mut metric_changes = 0usize;

    let compute_node_delta = |b_node: &PlanNode, c_node: &PlanNode| -> Option<MetricDelta> {
        let (unit, bv) = node_primary_metric(b_node, both_analyzed)?;
        let (c_unit, cv) = node_primary_metric(c_node, both_analyzed)?;
        if unit != c_unit {
            return None;
        }
        let d = MetricDelta::lower_is_better("Node", unit, bv, cv);
        (d.verdict != DeltaVerdict::Noise).then_some(d)
    };

    let baseline_rows = b_flat
        .iter()
        .enumerate()
        .map(|(bi, brow)| {
            let diff = match b_pair[bi] {
                Some((ci, true)) => match compute_node_delta(brow.node, c_flat[ci].node) {
                    Some(delta) => NodeDiff::MetricChanged(delta),
                    None => NodeDiff::Unchanged,
                },
                Some((ci, false)) => NodeDiff::OpChanged {
                    other_op: c_flat[ci].node.op.clone(),
                    metric_delta: compute_node_delta(brow.node, c_flat[ci].node),
                },
                None => {
                    structural_changes += 1;
                    NodeDiff::Removed
                }
            };
            ComparedRow {
                depth: brow.depth,
                node: brow.node.clone(),
                diff,
            }
        })
        .collect();

    let current_rows = c_flat
        .iter()
        .enumerate()
        .map(|(ci, crow)| {
            let diff = match c_pair[ci] {
                Some((bi, true)) => match compute_node_delta(b_flat[bi].node, crow.node) {
                    Some(delta) => {
                        metric_changes += 1;
                        NodeDiff::MetricChanged(delta)
                    }
                    None => NodeDiff::Unchanged,
                },
                Some((bi, false)) => {
                    structural_changes += 1;
                    NodeDiff::OpChanged {
                        other_op: b_flat[bi].node.op.clone(),
                        metric_delta: compute_node_delta(b_flat[bi].node, crow.node),
                    }
                }
                None => {
                    structural_changes += 1;
                    NodeDiff::Added
                }
            };
            ComparedRow {
                depth: crow.depth,
                node: crow.node.clone(),
                diff,
            }
        })
        .collect();

    PlanComparison {
        metrics,
        warnings,
        baseline_rows,
        current_rows,
        structural_changes,
        metric_changes,
    }
}

/// Formats a readable plain-text summary of `cmp` for clipboard copy on the Compare tab.
pub fn format_comparison_text(
    baseline: &PlanSnapshot,
    current: &PlanSnapshot,
    pinned: bool,
    cmp: &PlanComparison,
) -> String {
    let mut out = String::new();
    let (before, after) = (&baseline.captured_label, &current.captured_label);
    out.push_str(&if pinned {
        trf!("EXPLAIN Compare — Baseline (Pinned · {before}) vs Current ({after})", before = before, after = after)
    } else {
        trf!("EXPLAIN Compare — Baseline (Previous · {before}) vs Current ({after})", before = before, after = after)
    });
    out.push('\n');
    for w in &cmp.warnings {
        out.push_str(&trf!("Warning: {message}", message = w.message()));
        out.push('\n');
    }
    if !cmp.metrics.is_empty() {
        let parts: Vec<String> = cmp
            .metrics
            .iter()
            .map(|m| {
                format!(
                    "{}: {} -> {} ({})",
                    m.label,
                    m.fmt_before(),
                    m.fmt_after(),
                    m.badge()
                )
            })
            .collect();
        out.push_str(&parts.join(" | "));
        out.push('\n');
    }
    let write_side = |out: &mut String, title: &str, rows: &[ComparedRow]| {
        out.push_str(&format!("\n{title}:\n"));
        for row in rows {
            let indent = "  ".repeat(row.depth);
            let marker = match &row.diff {
                NodeDiff::Removed => "-",
                NodeDiff::Added => "+",
                NodeDiff::OpChanged { .. } => "~",
                NodeDiff::MetricChanged(_) => "*",
                NodeDiff::Unchanged => " ",
            };
            let suffix = match &row.diff {
                NodeDiff::MetricChanged(d) => format!(" [{}]", d.badge()),
                NodeDiff::OpChanged {
                    metric_delta: Some(d),
                    ..
                } => format!(" [{}]", d.badge()),
                _ => String::new(),
            };
            out.push_str(&format!("{marker} {indent}{}{suffix}\n", row.node.title()));
        }
    };
    write_side(&mut out, tr("Baseline"), &cmp.baseline_rows);
    write_side(&mut out, tr("Current"), &cmp.current_rows);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::explain::parse_plan;
    use manta_core::driver::{ColumnInfo, QueryResult, Value};

    fn qr(cols: &[&str], rows: Vec<Vec<Value>>) -> QueryResult {
        QueryResult {
            columns: cols
                .iter()
                .map(|n| ColumnInfo {
                    name: (*n).into(),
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

    fn pg_snap(json: &str, at: u64) -> PlanSnapshot {
        let r = qr(
            &["QUERY PLAN"],
            vec![vec![Value::Json(serde_json::from_str(json).unwrap())]],
        );
        let plan = parse_plan(EngineKind::Postgres, &r).unwrap();
        PlanSnapshot::new(plan, EngineKind::Postgres, "app", "SELECT 1", at)
    }

    #[test]
    fn noise_threshold_and_zero_boundaries() {
        let under = MetricDelta::lower_is_better("Execution", MetricUnit::Ms, 100.0, 114.9);
        assert_eq!(under.verdict, DeltaVerdict::Noise);
        assert_eq!(under.badge(), "~");

        let regressed = MetricDelta::lower_is_better("Execution", MetricUnit::Ms, 100.0, 115.0);
        assert_eq!(regressed.verdict, DeltaVerdict::Regressed);
        assert_eq!(regressed.badge(), "+15%");

        let improved = MetricDelta::lower_is_better("Execution", MetricUnit::Ms, 100.0, 85.0);
        assert_eq!(improved.verdict, DeltaVerdict::Improved);
        assert_eq!(improved.badge(), "-15%");

        let zero_zero = MetricDelta::lower_is_better("Cost", MetricUnit::Cost, 0.0, 0.0);
        assert_eq!(zero_zero.verdict, DeltaVerdict::Noise);

        let zero_pos = MetricDelta::lower_is_better("Cost", MetricUnit::Cost, 0.0, 5.0);
        assert_eq!(zero_pos.verdict, DeltaVerdict::Regressed);
        assert_eq!(zero_pos.badge(), "+new");
    }

    #[test]
    fn postgres_analyze_compare_detects_speedup_and_op_change() {
        let before = pg_snap(
            r#"[{
                "Planning Time": 0.5,
                "Execution Time": 100.0,
                "Plan": {
                    "Node Type": "Seq Scan",
                    "Relation Name": "users",
                    "Startup Cost": 0.0,
                    "Total Cost": 500.0,
                    "Plan Rows": 1000,
                    "Actual Total Time": 98.0,
                    "Actual Rows": 1000,
                    "Actual Loops": 1
                }
            }]"#,
            1_000,
        );
        let after = pg_snap(
            r#"[{
                "Planning Time": 0.52,
                "Execution Time": 10.0,
                "Plan": {
                    "Node Type": "Index Scan",
                    "Relation Name": "users",
                    "Index Name": "users_email_idx",
                    "Startup Cost": 0.2,
                    "Total Cost": 12.0,
                    "Plan Rows": 1000,
                    "Actual Total Time": 9.5,
                    "Actual Rows": 1000,
                    "Actual Loops": 1
                }
            }]"#,
            2_000,
        );
        let cmp = compare_plans(&before, &after);
        assert!(cmp.warnings.is_empty());

        let exec = cmp.metrics.iter().find(|m| m.label == "Execution").unwrap();
        assert_eq!(exec.verdict, DeltaVerdict::Improved);
        assert_eq!(exec.badge(), "-90%");

        let plan = cmp.metrics.iter().find(|m| m.label == "Planning").unwrap();
        assert_eq!(plan.verdict, DeltaVerdict::Noise);

        let cost = cmp.metrics.iter().find(|m| m.label == "Cost").unwrap();
        assert_eq!(cost.verdict, DeltaVerdict::Improved);

        assert_eq!(cmp.structural_changes, 1);
        assert!(matches!(
            cmp.current_rows[0].diff,
            NodeDiff::OpChanged {
                ref other_op,
                metric_delta: Some(ref d)
            } if other_op == "Seq Scan" && d.verdict == DeltaVerdict::Improved
        ));

        let text = format_comparison_text(&before, &after, true, &cmp);
        assert!(text.contains("Execution:"));
        assert!(text.contains("-90%"));
        assert!(text.contains("Index Scan users"));
    }

    #[test]
    fn estimate_vs_analyze_warns_and_omits_execution_delta() {
        let est = pg_snap(
            r#"[{
                "Plan": {
                    "Node Type": "Seq Scan",
                    "Relation Name": "orders",
                    "Startup Cost": 0.0,
                    "Total Cost": 200.0,
                    "Plan Rows": 50
                }
            }]"#,
            1_000,
        );
        let ana = pg_snap(
            r#"[{
                "Planning Time": 0.2,
                "Execution Time": 4.0,
                "Plan": {
                    "Node Type": "Seq Scan",
                    "Relation Name": "orders",
                    "Startup Cost": 0.0,
                    "Total Cost": 100.0,
                    "Plan Rows": 50,
                    "Actual Total Time": 3.5,
                    "Actual Rows": 50,
                    "Actual Loops": 1
                }
            }]"#,
            2_000,
        );
        let cmp = compare_plans(&est, &ana);
        assert!(cmp.warnings.iter().any(|w| matches!(
            w,
            CompareWarning::ModeMismatch {
                baseline_analyzed: false,
                current_analyzed: true
            }
        )));
        assert!(cmp.metrics.iter().all(|m| m.label != "Execution"));
        assert!(cmp.metrics.iter().any(|m| m.label == "Cost"));
    }

    #[test]
    fn mysql_tree_extracts_cost_from_metrics_and_total_ms() {
        let t1 = "-> Table scan on users  (cost=120.0 rows=1000) (actual time=0.1..50.0 rows=1000 loops=1)\n";
        let t2 = "-> Index lookup on users using idx_email  (cost=10.0 rows=1000) (actual time=0.05..4.0 rows=1000 loops=1)\n";
        let s1 = PlanSnapshot::new(
            parse_plan(EngineKind::MySql, &qr(&["EXPLAIN"], vec![vec![Value::Text(t1.into())]])).unwrap(),
            EngineKind::MySql,
            "db",
            "SELECT * FROM users",
            1_000,
        );
        let s2 = PlanSnapshot::new(
            parse_plan(EngineKind::MySql, &qr(&["EXPLAIN"], vec![vec![Value::Text(t2.into())]])).unwrap(),
            EngineKind::MySql,
            "db",
            "SELECT * FROM users",
            2_000,
        );
        let cmp = compare_plans(&s1, &s2);
        let exec = cmp.metrics.iter().find(|m| m.label == "Execution").unwrap();
        assert_eq!(exec.verdict, DeltaVerdict::Improved);
        let cost = cmp.metrics.iter().find(|m| m.label == "Cost").unwrap();
        assert_eq!(cost.verdict, DeltaVerdict::Improved);
        assert_eq!(cmp.structural_changes, 1);
    }

    #[test]
    fn sqlite_structural_diff_detects_scan_to_search() {
        let mk = |detail: &str| {
            let r = qr(
                &["id", "parent", "notused", "detail"],
                vec![vec![
                    Value::Int(2),
                    Value::Int(0),
                    Value::Int(0),
                    Value::Text(detail.into()),
                ]],
            );
            PlanSnapshot::new(
                parse_plan(EngineKind::Sqlite, &r).unwrap(),
                EngineKind::Sqlite,
                "main",
                "SELECT * FROM users WHERE email = ?",
                1_000,
            )
        };
        let cmp = compare_plans(&mk("SCAN users"), &mk("SEARCH users USING INDEX idx_email (email=?)"));
        assert_eq!(cmp.structural_changes, 1);
        assert!(matches!(
            cmp.current_rows[0].diff,
            NodeDiff::OpChanged { ref other_op, .. } if other_op == "SCAN"
        ));
    }

    #[test]
    fn plan_history_pin_and_auto_previous_lifecycle() {
        let mk = |ms: u64| {
            PlanSnapshot::new(
                Plan {
                    raw: format!("plan-{ms}"),
                    ..Default::default()
                },
                EngineKind::Sqlite,
                "main",
                "SELECT 1",
                ms,
            )
        };
        let mut h = PlanHistory::default();
        let p1 = mk(1_000);
        let p2 = mk(2_000);
        let p3 = mk(3_000);
        let p4 = mk(4_000);

        h.push(p1.clone());
        assert!(!h.has_baseline());

        // Auto-previous: pushing p2 promotes p1 as unpinned baseline.
        h.push(p2.clone());
        assert_eq!(h.baseline.as_ref().unwrap().snapshot, p1);
        assert!(!h.baseline.as_ref().unwrap().pinned);

        // Pin baseline (p1), then push p3 -> p1 remains baseline.
        h.toggle_pin_baseline();
        assert!(h.baseline.as_ref().unwrap().pinned);
        h.push(p3.clone());
        assert_eq!(h.baseline.as_ref().unwrap().snapshot, p1);
        assert_eq!(h.current.as_ref().unwrap(), &p3);

        // Unpin baseline, then push p4 -> p3 becomes unpinned baseline.
        h.toggle_pin_baseline();
        h.push(p4.clone());
        assert_eq!(h.baseline.as_ref().unwrap().snapshot, p3);

        // Pin current (p4) -> waiting_for_next_run is true until next push.
        h.toggle_pin_current();
        assert!(h.waiting_for_next_run());
        assert!(h.is_current_pinned());

        // Clear baseline.
        h.clear_baseline();
        assert!(!h.has_baseline());
    }
}
