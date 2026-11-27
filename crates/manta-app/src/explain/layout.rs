//! Diagram layout: plan nodes placed top-down as a tidy tree, the shared card width, and the
//! zoom arithmetic of the diagram view.

use super::format::card_lines;
use super::{Plan, PlanNode};

/// Card height at 100 %.
pub const CARD_H: f32 = 86.;
/// Card width bounds at 100 %; every card of a plan shares one width in between.
pub const CARD_MIN_W: f32 = 220.;
pub const CARD_MAX_W: f32 = 360.;
/// Gap between neighbouring cards, between levels, and around the diagram.
pub const H_GAP: f32 = 28.;
pub const V_GAP: f32 = 40.;
pub const PAD: f32 = 24.;
pub const ZOOM_MIN: f32 = 0.4;
pub const ZOOM_MAX: f32 = 2.0;
pub const ZOOM_STEP: f32 = 0.1;
/// A new plan wider than its viewport opens fitted, but never smaller than this.
pub const AUTO_FIT_MIN: f32 = 0.6;

/// Everything around a card's text: horizontal padding (both sides), border (both sides), the
/// status dot's indent, and a little slack so text that measures just right is not cut.
pub const CARD_CHROME: f32 = 20. + 2. + 13. + 4.;
/// Padding around the badge text.
const BADGE_PAD: f32 = 16.;

/// Glyph widths at 100 % used to size cards: monospace advance of lines 3–4, average width
/// of the bold 12 px operation, badge text.
pub struct TextMetrics {
    pub mono: f32,
    pub op: f32,
    pub badge: f32,
}

pub const DEFAULT_TEXT_METRICS: TextMetrics = TextMetrics {
    mono: 6.3,
    op: 7.0,
    badge: 5.6,
};

fn chars(s: &str) -> f32 {
    s.chars().count() as f32
}

/// The width every card of `plan` gets, estimating text from average glyph widths; see
/// [`card_width_with`].
pub fn card_width(plan: &Plan, m: &TextMetrics) -> f32 {
    card_width_with(plan, m.mono, &|s| chars(s) * m.op, &|s| chars(s) * m.badge)
}

/// The width every card of `plan` gets: wide enough for the widest numbers line (`mono`
/// advance per char) and operation line (`op_width` of the bold operation plus the badge's
/// `badge_width` and padding); subjects truncate instead. Clamped to
/// [`CARD_MIN_W`]..=[`CARD_MAX_W`].
pub fn card_width_with(
    plan: &Plan,
    mono: f32,
    op_width: &dyn Fn(&str) -> f32,
    badge_width: &dyn Fn(&str) -> f32,
) -> f32 {
    let widest = plan
        .rows()
        .iter()
        .map(|row| {
            let lines = card_lines(row.node);
            let share = lines.share.as_deref().map_or(0., chars);
            let numbers = chars(&lines.numbers).max(chars(&lines.time) + share + 3.) * mono;
            let badge = lines
                .badge
                .as_deref()
                .map_or(0., |b| badge_width(b) + BADGE_PAD);
            numbers.max(op_width(&lines.op) + badge)
        })
        .fold(0., f32::max);
    (CARD_CHROME + widest).clamp(CARD_MIN_W, CARD_MAX_W)
}

/// A plan node placed in the diagram: its card's top-left corner and its parent's index.
pub struct Placed<'a> {
    pub node: &'a PlanNode,
    pub x: f32,
    pub y: f32,
    pub parent: Option<usize>,
}

/// The plan laid out top-down; sizes and positions include [`PAD`] on every side.
pub struct Diagram<'a> {
    pub boxes: Vec<Placed<'a>>,
    pub width: f32,
    pub height: f32,
}

/// Lays `plan` out with cards `card_w` wide: within a tree, leaves go left to right and each
/// parent is centred over its children; several top-level nodes (SQLite, tabular plans) are
/// stacked in one column, each below the previous one's lowest card.
pub fn diagram(plan: &Plan, card_w: f32) -> Diagram<'_> {
    fn place<'a>(
        node: &'a PlanNode,
        y: f32,
        parent: Option<usize>,
        next_x: &mut f32,
        card_w: f32,
        out: &mut Vec<Placed<'a>>,
    ) -> f32 {
        let index = out.len();
        out.push(Placed {
            node,
            x: 0.,
            y,
            parent,
        });
        let x = if node.children.is_empty() {
            let x = *next_x;
            *next_x += card_w + H_GAP;
            x
        } else {
            let xs: Vec<f32> = node
                .children
                .iter()
                .map(|c| place(c, y + CARD_H + V_GAP, Some(index), next_x, card_w, out))
                .collect();
            (xs[0] + xs[xs.len() - 1]) / 2.
        };
        out[index].x = x;
        x
    }
    let mut boxes = Vec::new();
    let mut top = 0.;
    for root in &plan.roots {
        let first = boxes.len();
        place(root, top, None, &mut 0., card_w, &mut boxes);
        let lowest = boxes[first..].iter().map(|b| b.y).fold(top, f32::max);
        top = lowest + CARD_H + V_GAP;
    }
    for b in &mut boxes {
        b.x += PAD;
        b.y += PAD;
    }
    let width = boxes.iter().map(|b| b.x + card_w).fold(0., f32::max) + PAD;
    let height = boxes.iter().map(|b| b.y + CARD_H).fold(0., f32::max) + PAD;
    Diagram {
        boxes,
        width,
        height,
    }
}

/// The zoom that shows `content` (width, height at 100 %) whole in `viewport`: at most 100 %,
/// at least [`ZOOM_MIN`].
pub fn fit_zoom(content: (f32, f32), viewport: (f32, f32)) -> f32 {
    let fit = (viewport.0 / content.0).min(viewport.1 / content.1);
    fit.clamp(ZOOM_MIN, 1.)
}

/// Pointer movement (px) below which a press and release count as a click, not a drag.
pub const CLICK_SLOP: f32 = 4.;

/// Whether a press at `down` released at `up` is a click (the pointer barely moved).
pub fn is_click(down: (f32, f32), up: (f32, f32)) -> bool {
    (up.0 - down.0).hypot(up.1 - down.1) < CLICK_SLOP
}

/// A wheel event's vertical movement: whole notches from a mouse wheel, pixels from a touchpad.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum WheelDelta {
    Lines(f32),
    Pixels(f32),
}

/// Touchpad pixels per zoom step.
pub const PIXELS_PER_ZOOM_STEP: f32 = 50.;

/// Zoom steps for one Ctrl+wheel event, given the pixels left over from earlier events: a
/// notch is one step; touchpad pixels add up, one step per [`PIXELS_PER_ZOOM_STEP`]. Returns
/// the steps (positive zooms in) and the pixels to carry to the next event.
pub fn wheel_zoom_steps(carried: f32, delta: WheelDelta) -> (i32, f32) {
    match delta {
        WheelDelta::Lines(lines) if lines > 0. => (1, 0.),
        WheelDelta::Lines(lines) if lines < 0. => (-1, 0.),
        WheelDelta::Lines(_) => (0, carried),
        WheelDelta::Pixels(px) => {
            let total = carried + px;
            let steps = (total / PIXELS_PER_ZOOM_STEP).trunc();
            (steps as i32, total - steps * PIXELS_PER_ZOOM_STEP)
        }
    }
}

/// `zoom + delta`, rounded to a tenth and kept within [`ZOOM_MIN`]..=[`ZOOM_MAX`].
pub fn step_zoom(zoom: f32, delta: f32) -> f32 {
    (((zoom + delta) * 10.).round() / 10.).clamp(ZOOM_MIN, ZOOM_MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn leaf(title: &str) -> PlanNode {
        PlanNode {
            op: title.into(),
            ..Default::default()
        }
    }

    fn plan_of(roots: Vec<PlanNode>) -> Plan {
        Plan {
            roots,
            ..Default::default()
        }
    }

    #[test]
    fn diagram_centres_parents_over_children() {
        let plan = plan_of(vec![PlanNode {
            children: vec![
                leaf("a"),
                PlanNode {
                    children: vec![leaf("b")],
                    ..leaf("hash")
                },
            ],
            ..leaf("join")
        }]);
        let d = diagram(&plan, 100.);
        let at: Vec<_> = d
            .boxes
            .iter()
            .map(|b| (b.node.op.as_str(), b.x, b.y, b.parent))
            .collect();
        assert_eq!(
            at,
            [
                ("join", 88., 24., None),
                ("a", 24., 150., Some(0)),
                ("hash", 152., 150., Some(0)),
                ("b", 152., 276., Some(2)),
            ]
        );
        assert_eq!((d.width, d.height), (276., 386.));
    }

    #[test]
    fn roots_stack_vertically() {
        let plan = plan_of(vec![leaf("x"), leaf("y")]);
        let d = diagram(&plan, 100.);
        let at: Vec<_> = d.boxes.iter().map(|b| (b.x, b.y, b.parent)).collect();
        assert_eq!(at, [(PAD, PAD, None), (PAD, PAD + CARD_H + V_GAP, None)]);
        assert_eq!(d.width, 100. + 2. * PAD);
        assert_eq!(d.height, 2. * CARD_H + V_GAP + 2. * PAD);
    }

    #[test]
    fn stacked_roots_keep_their_subtrees() {
        // Second root goes below the first root's lowest card.
        let first = PlanNode {
            children: vec![leaf("c")],
            ..leaf("p")
        };
        let plan = plan_of(vec![first, leaf("q")]);
        let d = diagram(&plan, 100.);
        assert_eq!(d.boxes[2].y, PAD + 2. * (CARD_H + V_GAP));
        assert_eq!(d.boxes[2].x, PAD);
    }

    #[test]
    fn diagram_single_node() {
        let plan = plan_of(vec![leaf("Result")]);
        let d = diagram(&plan, CARD_MIN_W);
        assert_eq!(d.boxes.len(), 1);
        assert_eq!(
            (d.boxes[0].x, d.boxes[0].y, d.boxes[0].parent),
            (PAD, PAD, None)
        );
        assert_eq!(
            (d.width, d.height),
            (CARD_MIN_W + 2. * PAD, CARD_H + 2. * PAD)
        );
    }

    #[test]
    fn card_width_follows_content_and_clamps() {
        let m = DEFAULT_TEXT_METRICS;
        let sqlite = plan_of(vec![PlanNode {
            subject: Some("e".into()),
            ..leaf("SCAN")
        }]);
        assert_eq!(card_width(&sqlite, &m), CARD_MIN_W);
        let big = plan_of(vec![PlanNode {
            cost: Some((254311.6, 1873492.4)),
            actual_rows: Some(4999872.),
            loops: Some(12.),
            ..leaf("Hash Join")
        }]);
        // "254311.6..1873492.4 · 4,999,872 rows × 12 loops" is 47 chars.
        assert!((card_width(&big, &m) - (CARD_CHROME + 47. * 6.3)).abs() < 1e-3);
        let long_subject = plan_of(vec![PlanNode {
            subject: Some("x".repeat(200)),
            ..leaf("X")
        }]);
        assert_eq!(card_width(&long_subject, &m), CARD_MIN_W);
        let huge = plan_of(vec![PlanNode {
            cost: Some((123456789012.5, 123456789012.5)),
            actual_rows: Some(123456789012.),
            loops: Some(123456789.),
            ..leaf("Hash Join")
        }]);
        assert_eq!(card_width(&huge, &m), CARD_MAX_W);
    }

    #[test]
    fn card_width_uses_measured_operation_text() {
        // The view measures the bold operation with the real font: uppercase SQLite steps are
        // wider than an average-width estimate.
        let plan = plan_of(vec![leaf("USE TEMP B-TREE FOR GROUP BY")]);
        let measured = card_width_with(&plan, 6.3, &|s| s.chars().count() as f32 * 9., &|_| 0.);
        assert_eq!(measured, CARD_CHROME + 28. * 9.);
    }

    #[test]
    fn wheel_zoom_steps_per_notch_or_per_50_pixels() {
        // A mouse wheel notch (line delta) is one step.
        assert_eq!(wheel_zoom_steps(0., WheelDelta::Lines(1.)), (1, 0.));
        assert_eq!(wheel_zoom_steps(0., WheelDelta::Lines(-1.)), (-1, 0.));
        // A touchpad sends many small pixel deltas: they add up, one step per 50 px.
        assert_eq!(wheel_zoom_steps(0., WheelDelta::Pixels(12.)), (0, 12.));
        assert_eq!(wheel_zoom_steps(40., WheelDelta::Pixels(12.)), (1, 2.));
        assert_eq!(wheel_zoom_steps(-45., WheelDelta::Pixels(-110.)), (-3, -5.));
    }

    #[test]
    fn a_press_is_a_click_only_if_the_pointer_barely_moved() {
        assert!(is_click((100., 100.), (102., 101.)));
        assert!(!is_click((100., 100.), (100., 105.)));
        assert!(!is_click((100., 100.), (140., 100.)));
    }

    #[test]
    fn fit_zoom_clamps_to_min() {
        assert_eq!(fit_zoom((500., 300.), (1000., 800.)), 1.0);
        assert!((fit_zoom((2000., 300.), (1000., 800.)) - 0.5).abs() < 1e-6);
        assert_eq!(fit_zoom((200. * 248., 300.), (1000., 800.)), ZOOM_MIN);
    }

    #[test]
    fn step_zoom_rounds_and_clamps() {
        assert_eq!(step_zoom(1.0, 0.1), 1.1);
        assert_eq!(step_zoom(0.4, -0.1), 0.4);
        assert_eq!(step_zoom(1.95, 0.1), 2.0);
        assert_eq!(step_zoom(0.73, -0.1), 0.6);
    }
}
