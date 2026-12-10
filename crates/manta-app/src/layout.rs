//! Pure tab-layout model: one tab row of [`LayoutTab`]s, each a split tree of single panes
//! (leaves are [`TabId`]s). No GPUI types, so it can be unit-tested.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};

use crate::state::TabId;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SplitAxis {
    Horizontal,
    Vertical,
}

/// Which side of a pane a moved tab's new pane goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SplitSide {
    Left,
    Right,
    Up,
    Down,
}

impl SplitSide {
    pub(crate) fn axis(self) -> SplitAxis {
        match self {
            Self::Left | Self::Right => SplitAxis::Horizontal,
            Self::Up | Self::Down => SplitAxis::Vertical,
        }
    }

    pub(crate) fn before(self) -> bool {
        matches!(self, Self::Left | Self::Up)
    }
}

/// A direction to look for a neighbouring pane.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Left,
    Right,
    Up,
    Down,
}

/// Where a tab dragged over a pane's content would land.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaneDrop {
    /// A new pane on that side.
    Edge(SplitSide),
    /// Into the pane itself.
    Center,
}

/// The drop zone under point (`x`, `y`) of a `width` × `height` pane: the edge nearest
/// (relative to the pane's size) when within 25% of it, else the center.
pub fn pane_drop_zone(x: f32, y: f32, width: f32, height: f32) -> PaneDrop {
    if width <= 0.0 || height <= 0.0 {
        return PaneDrop::Center;
    }
    let (fx, fy) = (x / width, y / height);
    let (dist, side) = [
        (fx, SplitSide::Left),
        (1.0 - fx, SplitSide::Right),
        (fy, SplitSide::Up),
        (1.0 - fy, SplitSide::Down),
    ]
    .into_iter()
    .fold((f32::INFINITY, SplitSide::Left), |best, cur| {
        if cur.0 < best.0 { cur } else { best }
    });
    if dist < 0.25 {
        PaneDrop::Edge(side)
    } else {
        PaneDrop::Center
    }
}

/// The smallest share of its split a pane can be resized to.
pub const MIN_PANE_RATIO: f32 = 0.1;

/// Identifier of a layout (a tab of the tab row), unique within its worktree.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct LayoutId(pub u64);

/// A split tree of panes. Non-root splits always have at least two children; `sizes` holds
/// one ratio per child, summing to 1.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum SplitNode {
    Leaf(TabId),
    Split {
        axis: SplitAxis,
        sizes: Vec<f32>,
        children: Vec<SplitNode>,
    },
}

impl SplitNode {
    fn collect(&self, out: &mut Vec<TabId>) {
        match self {
            Self::Leaf(p) => out.push(*p),
            Self::Split { children, .. } => children.iter().for_each(|c| c.collect(out)),
        }
    }

    fn contains(&self, pane: TabId) -> bool {
        match self {
            Self::Leaf(p) => *p == pane,
            Self::Split { children, .. } => children.iter().any(|c| c.contains(pane)),
        }
    }

    /// Pane rects `[x0, y0, x1, y1]` inside `rect`, in layout order.
    fn rects(&self, rect: [f32; 4], out: &mut Vec<(TabId, [f32; 4])>) {
        match self {
            Self::Leaf(p) => out.push((*p, rect)),
            Self::Split {
                axis,
                sizes,
                children,
            } => {
                let horizontal = *axis == SplitAxis::Horizontal;
                let (lo, hi) = if horizontal { (0, 2) } else { (1, 3) };
                let mut at = rect[lo];
                for (child, size) in children.iter().zip(sizes) {
                    let mut r = rect;
                    r[lo] = at;
                    at += (rect[hi] - rect[lo]) * size;
                    r[hi] = at;
                    child.rects(r, out);
                }
            }
        }
    }

    fn leaf(&self, pane: TabId) -> Option<&SplitNode> {
        match self {
            Self::Leaf(p) => (*p == pane).then_some(self),
            Self::Split { children, .. } => children.iter().find_map(|c| c.leaf(pane)),
        }
    }

    fn swap_leaves(&mut self, a: TabId, b: TabId) {
        match self {
            Self::Leaf(p) if *p == a => *p = b,
            Self::Leaf(p) if *p == b => *p = a,
            Self::Leaf(_) => {}
            Self::Split { children, .. } => children.iter_mut().for_each(|c| c.swap_leaves(a, b)),
        }
    }

    /// The node reached by following child indices `path` from here.
    fn node_at_mut(&mut self, path: &[usize]) -> Option<&mut SplitNode> {
        match path.split_first() {
            None => Some(self),
            Some((i, rest)) => match self {
                Self::Split { children, .. } => children.get_mut(*i)?.node_at_mut(rest),
                Self::Leaf(_) => None,
            },
        }
    }

    /// Puts `new` beside `target` along `axis` (before it when `before`). In a split already
    /// running along `axis` it becomes a sibling taking half of the target's share (all
    /// siblings even out instead when that half would be at most [`MIN_PANE_RATIO`]);
    /// otherwise the target's leaf becomes a 50/50 split. False when `target` is absent.
    fn insert_beside(&mut self, target: TabId, axis: SplitAxis, before: bool, new: TabId) -> bool {
        match self {
            Self::Leaf(p) if *p == target => {
                let old = Self::Leaf(*p);
                let (first, second) = if before {
                    (Self::Leaf(new), old)
                } else {
                    (old, Self::Leaf(new))
                };
                *self = Self::Split {
                    axis,
                    sizes: vec![0.5, 0.5],
                    children: vec![first, second],
                };
                true
            }
            Self::Leaf(_) => false,
            Self::Split {
                axis: own_axis,
                sizes,
                children,
            } => {
                if *own_axis == axis
                    && let Some(i) = children
                        .iter()
                        .position(|c| matches!(c, Self::Leaf(p) if *p == target))
                {
                    let half = sizes[i] / 2.0;
                    sizes[i] = half;
                    let at = if before { i } else { i + 1 };
                    children.insert(at, Self::Leaf(new));
                    sizes.insert(at, half);
                    // Halving again would leave a pane too small to resize: even them out.
                    if half <= MIN_PANE_RATIO {
                        let even = 1.0 / sizes.len() as f32;
                        sizes.iter_mut().for_each(|s| *s = even);
                    }
                    return true;
                }
                children
                    .iter_mut()
                    .any(|c| c.insert_beside(target, axis, before, new))
            }
        }
    }

    /// Removes the leaf of `pane` from a split (never call on a root leaf). Its ratio goes
    /// to the previous sibling (else the next); single-child splits collapse into the child.
    fn remove_leaf(&mut self, pane: TabId) -> bool {
        let Self::Split {
            sizes, children, ..
        } = self
        else {
            return false;
        };
        if let Some(i) = children
            .iter()
            .position(|c| matches!(c, Self::Leaf(p) if *p == pane))
        {
            children.remove(i);
            let share = sizes.remove(i);
            let last = sizes.len().saturating_sub(1);
            if let Some(heir) = sizes.get_mut(i.saturating_sub(1).min(last)) {
                *heir += share;
            }
        } else if !children.iter_mut().any(|c| c.remove_leaf(pane)) {
            return false;
        }
        if children.len() == 1 {
            *self = children.pop().expect("one child");
        }
        true
    }
}

/// One tab of the tab row: a split tree of panes and the pane that has focus.
/// `focused` is always one of the tree's panes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LayoutTab {
    pub id: LayoutId,
    pub root: SplitNode,
    pub focused: TabId,
    pub name: Option<String>,
    /// The pane shown alone (a leaf of `root`) while zoomed.
    pub zoomed: Option<TabId>,
    /// Focus history, most recent last: no duplicates, never `focused`.
    #[serde(default)]
    pub before: Vec<TabId>,
    /// When the tab was settled (ms); settled tabs leave the tab row.
    pub settled: Option<u64>,
}

/// What a drag anchors its drop overlay to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DropAnchor {
    Pane(TabId),
    TabRow,
}

/// Where a dragged pane would land.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum DropTarget {
    /// Into a pane's content: a new pane at an edge, or the pane itself.
    Pane(TabId, PaneDrop),
    /// Into an existing layout.
    Layout(LayoutId),
    /// Into a new layout at this index of the tab row.
    NewLayout(usize),
}

impl DropTarget {
    pub fn anchor(self) -> DropAnchor {
        match self {
            Self::Pane(pane, _) => DropAnchor::Pane(pane),
            Self::Layout(_) | Self::NewLayout(_) => DropAnchor::TabRow,
        }
    }
}

/// The tab row of a worktree. Every placed pane is in exactly one layout; whenever any layout
/// exists, one is active.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Layouts {
    tabs: Vec<LayoutTab>,
    active: Option<LayoutId>,
    next_id: u64,
}

impl SplitNode {
    /// Every split has two or more children and one size per child.
    fn well_formed(&self) -> bool {
        match self {
            Self::Leaf(_) => true,
            Self::Split {
                sizes, children, ..
            } => {
                children.len() >= 2
                    && sizes.len() == children.len()
                    && children.iter().all(Self::well_formed)
            }
        }
    }
}

impl Layouts {
    /// Whether the invariants hold that the rest of the model relies on, for a model loaded
    /// from disk: the panes are exactly `tab_ids`, each in one layout; trees are well-formed;
    /// focus and zoom point into their tree; ids are unique and at most `next_id` (the last
    /// id issued).
    pub fn is_consistent(&self, tab_ids: &HashSet<TabId>) -> bool {
        let mut seen = HashSet::new();
        let mut ids = HashSet::new();
        for l in &self.tabs {
            let mut panes = Vec::new();
            l.root.collect(&mut panes);
            if !ids.insert(l.id)
                || l.id.0 > self.next_id
                || !l.root.well_formed()
                || !panes.iter().all(|p| seen.insert(*p))
                || !panes.contains(&l.focused)
                || l.zoomed.is_some_and(|z| !panes.contains(&z))
            {
                return false;
            }
        }
        seen == *tab_ids && self.active.is_none_or(|a| ids.contains(&a))
    }

    /// Layouts in tab-row order.
    pub fn tabs(&self) -> &[LayoutTab] {
        &self.tabs
    }

    pub fn active(&self) -> Option<LayoutId> {
        self.active
    }

    /// The focused pane of the active layout.
    pub fn focused(&self) -> Option<TabId> {
        self.active.and_then(|id| self.get(id)).map(|l| l.focused)
    }

    pub fn get(&self, id: LayoutId) -> Option<&LayoutTab> {
        self.tabs.iter().find(|l| l.id == id)
    }

    pub fn layout_of(&self, pane: TabId) -> Option<LayoutId> {
        self.tabs
            .iter()
            .find(|l| l.root.contains(pane))
            .map(|l| l.id)
    }

    /// Panes of layout `id` in layout order (depth-first, left/top first).
    pub fn panes(&self, id: LayoutId) -> Vec<TabId> {
        let mut out = Vec::new();
        if let Some(l) = self.get(id) {
            l.root.collect(&mut out);
        }
        out
    }

    /// Panes of the active layout.
    pub fn shown(&self) -> Vec<TabId> {
        self.active.map(|id| self.panes(id)).unwrap_or_default()
    }

    fn index_of(&self, id: LayoutId) -> Option<usize> {
        self.tabs.iter().position(|l| l.id == id)
    }

    fn new_layout(&mut self, pane: TabId) -> LayoutTab {
        self.next_id += 1;
        LayoutTab {
            id: LayoutId(self.next_id),
            root: SplitNode::Leaf(pane),
            focused: pane,
            name: None,
            zoomed: None,
            before: Vec::new(),
            settled: None,
        }
    }

    fn unzoom(&mut self, id: LayoutId) {
        if let Some(l) = self.tabs.iter_mut().find(|l| l.id == id) {
            l.zoomed = None;
        }
    }

    /// Sets (trimmed; empty clears) the name of layout `id`.
    pub fn rename(&mut self, id: LayoutId, name: Option<String>) -> bool {
        let Some(l) = self.tabs.iter_mut().find(|l| l.id == id) else {
            return false;
        };
        l.name = name.map(|n| n.trim().to_string()).filter(|n| !n.is_empty());
        true
    }

    /// Unsettled layouts in tab-row order.
    pub fn shown_tabs(&self) -> Vec<LayoutId> {
        self.tabs
            .iter()
            .filter(|l| l.settled.is_none())
            .map(|l| l.id)
            .collect()
    }

    /// How many layouts are out of the tab row.
    pub fn settled_count(&self) -> usize {
        self.tabs.len() - self.shown_tabs().len()
    }

    pub fn nth_shown(&self, n: usize) -> Option<LayoutId> {
        self.shown_tabs().get(n).copied()
    }

    /// Activates the shown tab `by` places from the active one, wrapping. False with no shown tab.
    pub fn step(&mut self, by: isize) -> bool {
        let shown = self.shown_tabs();
        if shown.is_empty() {
            return false;
        }
        let len = shown.len() as isize;
        let target = match shown.iter().position(|id| Some(*id) == self.active) {
            Some(p) => (p as isize + by).rem_euclid(len),
            None if by >= 0 => 0,
            None => len - 1,
        };
        self.activate(shown[target as usize])
    }

    /// Zooms `pane` to fill its layout, or ends the zoom when it already is. Returns whether
    /// `pane` is now zoomed; a one-pane layout never zooms.
    pub fn toggle_zoom(&mut self, pane: TabId) -> bool {
        let Some(id) = self.layout_of(pane) else {
            return false;
        };
        let zoom = self.get(id).is_some_and(|l| l.zoomed != Some(pane)) && self.panes(id).len() > 1;
        if zoom {
            self.focus(pane);
        }
        let l = self
            .tabs
            .iter_mut()
            .find(|l| l.id == id)
            .expect("layout exists");
        l.zoomed = zoom.then_some(pane);
        zoom
    }

    /// What layout `id` draws: the zoomed leaf when zoomed, else its root.
    pub fn visible_root(&self, id: LayoutId) -> Option<&SplitNode> {
        let l = self.get(id)?;
        match l.zoomed {
            Some(z) => l.root.leaf(z),
            None => Some(&l.root),
        }
    }

    /// Takes layout `id` out of the tab row. The active one hands over to the next unsettled
    /// tab (wrapping), else nothing is active. False when gone or already settled.
    pub fn settle(&mut self, id: LayoutId, now_ms: u64) -> bool {
        let Some(idx) = self.index_of(id) else {
            return false;
        };
        if self.tabs[idx].settled.is_some() {
            return false;
        }
        self.tabs[idx].settled = Some(now_ms);
        if self.active == Some(id) {
            let n = self.tabs.len();
            self.active = (1..n)
                .map(|k| &self.tabs[(idx + k) % n])
                .find(|l| l.settled.is_none())
                .map(|l| l.id);
        }
        true
    }

    /// Returns layout `id` to the tab row. False when it was not settled.
    pub fn unsettle(&mut self, id: LayoutId) -> bool {
        match self.tabs.iter_mut().find(|l| l.id == id) {
            Some(l) if l.settled.is_some() => {
                l.settled = None;
                // Settling the last shown tab left nothing active; the returning tab is it.
                self.active.get_or_insert(id);
                true
            }
            _ => false,
        }
    }

    /// The adjacent pane on side `dir` of `pane` with the most overlap (ties: layout order).
    pub fn neighbour(&self, pane: TabId, dir: Direction) -> Option<TabId> {
        let mut rects = Vec::new();
        self.get(self.layout_of(pane)?)?
            .root
            .rects([0.0, 0.0, 1.0, 1.0], &mut rects);
        let me = rects.iter().find(|(p, _)| *p == pane)?.1;
        let (axis, far) = match dir {
            Direction::Left => (0, false),
            Direction::Right => (0, true),
            Direction::Up => (1, false),
            Direction::Down => (1, true),
        };
        let other = 1 - axis;
        let edge = me[axis + if far { 2 } else { 0 }];
        let mut best: Option<(TabId, f32)> = None;
        for (p, r) in &rects {
            let theirs = r[axis + if far { 0 } else { 2 }];
            let overlap = r[other + 2].min(me[other + 2]) - r[other].max(me[other]);
            if *p != pane
                && (theirs - edge).abs() < 1e-4
                && overlap > 1e-4
                && best.is_none_or(|b| overlap > b.1 + 1e-4)
            {
                best = Some((*p, overlap));
            }
        }
        best.map(|b| b.0)
    }

    /// Swaps the positions of panes `a` and `b` of one layout; focus follows `a`.
    pub fn swap(&mut self, a: TabId, b: TabId) -> bool {
        let Some(id) = self.layout_of(a) else {
            return false;
        };
        if a == b || self.layout_of(b) != Some(id) {
            return false;
        }
        let l = self
            .tabs
            .iter_mut()
            .find(|l| l.id == id)
            .expect("layout exists");
        l.root.swap_leaves(a, b);
        self.focus(a)
    }

    /// Adds `pane` as a new single-pane layout at the end; activates it when `activate` or when
    /// it is the first layout.
    pub fn push(&mut self, pane: TabId, activate: bool) -> LayoutId {
        let layout = self.new_layout(pane);
        let id = layout.id;
        if activate || self.tabs.is_empty() {
            self.active = Some(id);
        }
        self.tabs.push(layout);
        id
    }

    /// Splits `pane` in beside `target`. Focus and active layout are unchanged. False when
    /// `target` is not placed or `pane` already is.
    pub fn insert_beside(&mut self, target: TabId, pane: TabId, side: SplitSide) -> bool {
        if self.layout_of(pane).is_some() {
            return false;
        }
        let Some(layout) = self.tabs.iter_mut().find(|l| l.root.contains(target)) else {
            return false;
        };
        layout.zoomed = None;
        layout
            .root
            .insert_beside(target, side.axis(), side.before(), pane)
    }

    pub fn activate(&mut self, id: LayoutId) -> bool {
        let Some(l) = self.tabs.iter_mut().find(|l| l.id == id) else {
            return false;
        };
        l.settled = None;
        self.active = Some(id);
        true
    }

    /// Focuses `pane`, activating its layout.
    pub fn focus(&mut self, pane: TabId) -> bool {
        let Some(id) = self.layout_of(pane) else {
            return false;
        };
        self.active = Some(id);
        if let Some(l) = self.tabs.iter_mut().find(|l| l.id == id) {
            l.settled = None;
            if l.focused != pane {
                l.before.retain(|p| *p != pane && *p != l.focused);
                l.before.push(l.focused);
                l.focused = pane;
            }
            if l.zoomed.is_some() {
                l.zoomed = Some(pane);
            }
        }
        true
    }

    /// Removes `pane` from its layout. A focused pane hands focus to the previous pane (else the
    /// next); an emptied layout is removed, and if active, the previous layout (else the next)
    /// takes over.
    pub fn remove(&mut self, pane: TabId) -> bool {
        let Some(id) = self.layout_of(pane) else {
            return false;
        };
        let order = self.panes(id);
        let pos = order.iter().position(|p| *p == pane).expect("placed");
        let heir = pos
            .checked_sub(1)
            .map(|i| order[i])
            .or_else(|| order.get(1).copied());
        let idx = self.index_of(id).expect("layout exists");
        let layout = &mut self.tabs[idx];
        if matches!(layout.root, SplitNode::Leaf(_)) {
            self.tabs.remove(idx);
            if self.active == Some(id) {
                let (left, right) = self.tabs.split_at(idx);
                self.active = left
                    .iter()
                    .rev()
                    .chain(right)
                    .find(|l| l.settled.is_none())
                    .map(|l| l.id);
            }
        } else {
            layout.root.remove_leaf(pane);
            layout.before.retain(|p| *p != pane);
            if layout.zoomed == Some(pane) || matches!(layout.root, SplitNode::Leaf(_)) {
                layout.zoomed = None;
            }
            if layout.focused == pane {
                let back = layout.before.iter().rposition(|p| layout.root.contains(*p));
                layout.focused = match back {
                    Some(i) => layout.before.remove(i),
                    None => heir.expect("layout has another pane"),
                };
            }
        }
        true
    }

    /// Moves `pane` beside `target` (another placed pane) and focuses it.
    pub fn move_beside(&mut self, pane: TabId, target: TabId, side: SplitSide) -> bool {
        if pane == target || self.layout_of(pane).is_none() || self.layout_of(target).is_none() {
            return false;
        }
        let source = self.layout_of(pane).expect("checked above");
        self.remove(pane);
        self.unzoom(source);
        let placed = self.insert_beside(target, pane, side);
        debug_assert!(placed);
        self.focus(pane)
    }

    /// Moves `pane` into `layout`, right of that layout's focused pane. False when it is
    /// already there.
    pub fn move_to_layout(&mut self, pane: TabId, layout: LayoutId) -> bool {
        let Some(target) = self.get(layout).map(|l| l.focused) else {
            return false;
        };
        if self.layout_of(pane).is_none() || self.layout_of(pane) == Some(layout) {
            return false;
        }
        self.move_beside(pane, target, SplitSide::Right)
    }

    /// Moves `pane` into its own layout at tab-row `index` (clamped). A pane already alone in
    /// its layout just reorders that layout. Focuses `pane`.
    pub fn move_to_new_layout(&mut self, pane: TabId, index: usize) -> bool {
        let Some(id) = self.layout_of(pane) else {
            return false;
        };
        if self.panes(id).len() == 1 {
            self.reorder(id, index);
        } else {
            self.remove(pane);
            self.unzoom(id);
            let layout = self.new_layout(pane);
            self.tabs.insert(index.min(self.tabs.len()), layout);
        }
        self.focus(pane)
    }

    /// Moves layout `id` to `index`, clamped and counted after removing it. Active is unchanged.
    pub fn reorder(&mut self, id: LayoutId, index: usize) -> bool {
        let Some(from) = self.index_of(id) else {
            return false;
        };
        let layout = self.tabs.remove(from);
        self.tabs.insert(index.min(self.tabs.len()), layout);
        true
    }

    /// Moves the boundary between children `index` and `index + 1` of the split at `path`
    /// (child indices from the root of layout `id`) to `at`, a fraction of that split's length.
    /// Only those two children change; each keeps at least [`MIN_PANE_RATIO`]. False when there
    /// is no such divider.
    pub fn set_divider(&mut self, id: LayoutId, path: &[usize], index: usize, at: f32) -> bool {
        let Some(layout) = self.tabs.iter_mut().find(|l| l.id == id) else {
            return false;
        };
        let Some(SplitNode::Split { sizes, .. }) = layout.root.node_at_mut(path) else {
            return false;
        };
        if index + 1 >= sizes.len() {
            return false;
        }
        let offset: f32 = sizes[..index].iter().sum();
        let pair = sizes[index] + sizes[index + 1];
        let min = MIN_PANE_RATIO.min(pair / 2.0);
        let first = (at - offset).clamp(min, pair - min);
        sizes[index] = first;
        sizes[index + 1] = pair - first;
        true
    }
}
