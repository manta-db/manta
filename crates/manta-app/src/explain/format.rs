//! Plan numbers as the diagram shows them, and the four text lines of a card.

use crate::i18n::tr;
use crate::trf;
use super::PlanNode;

/// Rows as an integer with thousands separators: `20,000`.
pub fn fmt_rows(v: f64) -> String {
    let digits = format!("{:.0}", v.round().abs());
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    if v.round() < 0. {
        out.insert(0, '-');
    }
    out
}

/// Cost with one decimal: `2124.0`.
pub fn fmt_cost(v: f64) -> String {
    format!("{v:.1}")
}

/// Milliseconds: two decimals under 10 ms, one from 10 ms (`6.80 ms`, `16.5 ms`).
pub fn fmt_ms(v: f64) -> String {
    if v < 10. {
        format!("{v:.2} ms")
    } else {
        format!("{v:.1} ms")
    }
}

/// A 0..=1 share as a whole percent: `41%` (never above `100%`).
pub fn fmt_share(w: f64) -> String {
    format!("{:.0}%", (w.min(1.) * 100.).round())
}

/// The text of a diagram card, line by line.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct CardLines {
    pub op: String,
    /// Empty when the node has no subject.
    pub subject: String,
    /// Line 3: `cost a..b · N rows` (actual rows when measured, `est. N rows` otherwise).
    pub numbers: String,
    /// Line 4 before the share: own time, else total time; empty without measurements.
    pub time: String,
    /// `41%` (own time share) or `cost 17%` (estimated cost share).
    pub share: Option<String>,
    /// `rows ×12 under` / `rows ×15 over`.
    pub badge: Option<String>,
}

pub fn card_lines(node: &PlanNode) -> CardLines {
    let mut numbers = Vec::new();
    if let Some((a, b)) = node.cost {
        numbers.push(format!("{}..{}", fmt_cost(a), fmt_cost(b)));
    }
    match (node.actual_rows, node.est_rows) {
        _ if node.never_executed() => numbers.push(tr("never executed").into()),
        (Some(rows), _) => numbers.push(match node.loops.filter(|l| *l > 1.) {
            Some(loops) => trf!("{rows} rows × {loops} loops", rows = fmt_rows(rows), loops = fmt_rows(loops)),
            None => trf!("{rows} rows", rows = fmt_rows(rows)),
        }),
        (None, Some(est)) => numbers.push(trf!("est. {rows} rows", rows = fmt_rows(est))),
        (None, None) => {}
    }
    CardLines {
        op: node.op.clone(),
        subject: node.subject.clone().unwrap_or_default(),
        numbers: numbers.join(" · "),
        time: node
            .self_ms
            .or(node.total_ms)
            .filter(|_| !node.never_executed())
            .map(fmt_ms)
            .unwrap_or_default(),
        share: node
            .weight
            .filter(|_| !node.never_executed())
            .map(|w| match node.self_ms {
                Some(_) => fmt_share(w),
                None => trf!("cost {share}", share = fmt_share(w)),
            }),
        badge: node.misestimate.map(|m| {
            let factor = m.factor.round();
            if m.under {
                trf!("rows ×{factor} under", factor = factor)
            } else {
                trf!("rows ×{factor} over", factor = factor)
            }
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::explain::{Misestimate, PlanNode};

    #[test]
    fn number_formats() {
        assert_eq!(fmt_rows(20000.), "20,000");
        assert_eq!(fmt_rows(9578.), "9,578");
        assert_eq!(fmt_rows(0.), "0");
        assert_eq!(fmt_rows(4999872.), "4,999,872");
        assert_eq!(fmt_cost(2124.), "2124.0");
        assert_eq!(fmt_cost(0.4), "0.4");
        assert_eq!(fmt_ms(6.8), "6.80 ms");
        assert_eq!(fmt_ms(16.524), "16.5 ms");
        assert_eq!(fmt_ms(1873.49), "1873.5 ms");
        assert_eq!(fmt_share(0.41), "41%");
        assert_eq!(fmt_share(0.004), "0%");
    }

    #[test]
    fn card_lines_analysed() {
        let node = PlanNode {
            op: "Seq Scan".into(),
            subject: Some("users u".into()),
            cost: Some((0., 996.)),
            est_rows: Some(20000.),
            actual_rows: Some(20000.),
            loops: Some(1.),
            total_ms: Some(6.8),
            self_ms: Some(6.8),
            weight: Some(0.41),
            ..Default::default()
        };
        let lines = card_lines(&node);
        assert_eq!(lines.op, "Seq Scan");
        assert_eq!(lines.subject, "users u");
        assert_eq!(lines.numbers, "0.0..996.0 · 20,000 rows");
        assert_eq!(lines.time, "6.80 ms");
        assert_eq!(lines.share.as_deref(), Some("41%"));
        assert_eq!(lines.badge, None);
    }

    #[test]
    fn card_lines_without_analyze() {
        let node = PlanNode {
            op: "Seq Scan".into(),
            cost: Some((0., 3.)),
            est_rows: Some(10.),
            weight: Some(0.75),
            ..Default::default()
        };
        let lines = card_lines(&node);
        assert_eq!(lines.subject, "");
        assert_eq!(lines.numbers, "0.0..3.0 · est. 10 rows");
        assert_eq!(lines.time, "");
        assert_eq!(lines.share.as_deref(), Some("cost 75%"));
    }

    #[test]
    fn card_lines_loops_and_zero_rows() {
        let node = PlanNode {
            op: "Index Scan".into(),
            est_rows: Some(1000.),
            actual_rows: Some(0.),
            loops: Some(50000.),
            misestimate: Some(Misestimate {
                factor: 1000.,
                under: false,
            }),
            ..Default::default()
        };
        let lines = card_lines(&node);
        assert_eq!(lines.numbers, "0 rows × 50,000 loops");
        assert_eq!(lines.badge.as_deref(), Some("rows ×1000 over"));
        let under = PlanNode {
            misestimate: Some(Misestimate {
                factor: 12.4,
                under: true,
            }),
            ..Default::default()
        };
        assert_eq!(card_lines(&under).badge.as_deref(), Some("rows ×12 under"));
    }

    #[test]
    fn card_lines_never_executed() {
        let node = PlanNode {
            op: "Index Scan".into(),
            cost: Some((0.29, 8.45)),
            est_rows: Some(1.),
            actual_rows: Some(0.),
            loops: Some(0.),
            total_ms: Some(0.),
            self_ms: Some(0.),
            weight: Some(0.),
            ..Default::default()
        };
        let lines = card_lines(&node);
        assert_eq!(lines.numbers, "0.3..8.4 · never executed");
        assert_eq!(lines.time, "");
        assert_eq!(lines.share, None);
    }

    #[test]
    fn shares_never_show_above_100() {
        assert_eq!(fmt_share(10211.76), "100%");
    }

    #[test]
    fn card_lines_sqlite() {
        let node = PlanNode {
            op: "SCAN".into(),
            subject: Some("e".into()),
            ..Default::default()
        };
        let lines = card_lines(&node);
        assert_eq!((lines.op.as_str(), lines.subject.as_str()), ("SCAN", "e"));
        assert_eq!((lines.numbers.as_str(), lines.time.as_str()), ("", ""));
        assert_eq!((lines.share, lines.badge), (None, None));
    }

    #[test]
    fn card_lines_mysql_total_time_without_share() {
        let node = PlanNode {
            op: "Table scan".into(),
            est_rows: Some(3.),
            actual_rows: Some(3.),
            loops: Some(1.),
            total_ms: Some(0.25),
            ..Default::default()
        };
        let lines = card_lines(&node);
        assert_eq!(lines.numbers, "3 rows");
        assert_eq!(lines.time, "0.25 ms");
        assert_eq!(lines.share, None);
    }
}
