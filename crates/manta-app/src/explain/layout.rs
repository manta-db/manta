//! Diagram layout: plan nodes placed top-down as a tidy tree.

use super::{Plan, PlanNode};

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

#[cfg(test)]
mod tests {
    use super::*;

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
}
