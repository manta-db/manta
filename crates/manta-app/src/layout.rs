//! Pure tab-layout model: one tab row of [`LayoutTab`]s, each a split tree of single panes
//! (leaves are [`TabId`]s). No GPUI types, so it can be unit-tested.

use crate::state::TabId;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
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
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct LayoutId(pub u64);

/// A split tree of panes. Non-root splits always have at least two children; `sizes` holds
/// one ratio per child, summing to 1.
#[derive(Debug, Clone, PartialEq)]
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
#[derive(Debug, Clone, PartialEq)]
pub struct LayoutTab {
    pub id: LayoutId,
    pub root: SplitNode,
    pub focused: TabId,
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
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Layouts {
    tabs: Vec<LayoutTab>,
    active: Option<LayoutId>,
    next_id: u64,
}

impl Layouts {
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
        }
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
        layout
            .root
            .insert_beside(target, side.axis(), side.before(), pane)
    }

    pub fn activate(&mut self, id: LayoutId) -> bool {
        if self.get(id).is_none() {
            return false;
        }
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
            l.focused = pane;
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
                let next = idx.saturating_sub(1);
                self.active = self.tabs.get(next).map(|l| l.id);
            }
        } else {
            layout.root.remove_leaf(pane);
            if layout.focused == pane {
                layout.focused = heir.expect("layout has another pane");
            }
        }
        true
    }

    /// Moves `pane` beside `target` (another placed pane) and focuses it.
    pub fn move_beside(&mut self, pane: TabId, target: TabId, side: SplitSide) -> bool {
        if pane == target || self.layout_of(pane).is_none() || self.layout_of(target).is_none() {
            return false;
        }
        self.remove(pane);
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
