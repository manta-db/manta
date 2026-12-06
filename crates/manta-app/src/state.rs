//! Pure-Rust workspace state: one [`WorktreeState`] per (connection, database) pair.
//!
//! No GPUI types live here so the model can be unit-tested. Switching worktrees only changes
//! which entry is active; nothing is dropped, so tabs, drafts, splits and live agent sessions
//! survive (Review Focus #5).
//!
//! Layout model: `tabs` stores every open tab; `split_root` lays out the panes, and each leaf
//! is a [`TabGroup`] — a pane with its own tab strip and the one tab it shows. Every tab is in
//! exactly one group. Opening a tab never splits; splits come only from moving a tab.
//! Whenever a worktree has tabs, `active_tab` (the focused tab) is its group's shown tab.
//!
//! Bridge wiring: [`WorkspaceState::apply_ui_event`] and
//! [`WorkspaceState::apply_approval_event`] fold the bridge's events into the model; the
//! approval cards, their status line ([`card_status`]) and each worktree's session history
//! live here too.

use std::collections::HashMap;
use std::time::{SystemTime, UNIX_EPOCH};

use manta_core::approval::{ApprovalEvent, ApprovalRecord, ApprovalState};
use manta_core::classifier::StatementKind;
use manta_core::connection::{EngineKind, WorktreeKey};
use manta_core::driver::{CellEdit, QueryResult, RoutineInfo, Value};
use manta_core::ipc::UiEvent;
use manta_drivers::sql_util::{build_edit_sql, build_edit_sql_in};

/// How long a finished card shows its outcome before only the history keeps it.
pub const RESULT_FLASH_MS: u64 = 3_000;

/// Milliseconds since the Unix epoch (the clock approval timestamps use).
pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Identifier of a tab, unique within its worktree.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TabId(pub u64);

/// What a tab shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TabKind {
    Table {
        object: String,
        jump: Option<String>,
    },
    /// `saved`: id of the saved query this tab edits (Save overwrites it).
    Query {
        draft: String,
        saved: Option<String>,
    },
    Schema {
        object: String,
    },
    NewTable {
        schema: Option<String>,
    },
    Agent {
        agent_session_id: String,
    },
    Result {
        title: String,
    },
    ErDiagram {
        schema: Option<String>,
    },
    Routine {
        routine: RoutineInfo,
    },
    CompareSync,
    ServerDashboard,
    /// Interactive native database CLI (`psql`, `mysql`, `sqlite3`, `duckdb`) on a PTY.
    Cli {
        label: String,
    },
}

impl TabKind {
    fn default_title(&self) -> String {
        match self {
            Self::Table { object, .. } | Self::Schema { object } => object.clone(),
            Self::NewTable { .. } => "New Table".into(),
            Self::Query { .. } => "Query".into(),
            Self::Agent { .. } => "Agent".into(),
            Self::Result { title } => title.clone(),
            Self::ErDiagram { schema: Some(s) } => format!("ER · {s}"),
            Self::ErDiagram { schema: None } => "ER Diagram".into(),
            Self::Routine { routine } => routine.name.clone(),
            Self::CompareSync => "Compare & Sync".into(),
            Self::ServerDashboard => "Server Dashboard".into(),
            Self::Cli { label } => label.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TabState {
    pub id: TabId,
    pub kind: TabKind,
    pub title: String,
}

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
    fn axis(self) -> SplitAxis {
        match self {
            Self::Left | Self::Right => SplitAxis::Horizontal,
            Self::Up | Self::Down => SplitAxis::Vertical,
        }
    }

    fn before(self) -> bool {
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

/// Where a dragged tab would land.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum DropTarget {
    /// Into a pane's content: a new pane at an edge, or the pane itself.
    Pane(GroupId, PaneDrop),
    /// Into a group's strip at an index (counting the dragged tab where it sits).
    Strip(GroupId, usize),
}

impl DropTarget {
    fn group(self) -> GroupId {
        match self {
            Self::Pane(group, _) | Self::Strip(group, _) => group,
        }
    }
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

/// Identifier of a tab group (a pane), unique within its worktree.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct GroupId(pub u64);

/// A pane: its own tab strip (`tabs`, in strip order) and the tab it shows (`active`).
/// `tabs` is never empty and always contains `active`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TabGroup {
    pub id: GroupId,
    pub tabs: Vec<TabId>,
    pub active: TabId,
}

/// Pane layout. A worktree without tabs has an empty root `Split` (no children); after any
/// change, non-root splits always have at least two children. `sizes` holds one ratio per
/// child, summing to 1.
#[derive(Debug, Clone, PartialEq)]
pub enum SplitNode {
    Leaf(TabGroup),
    Split {
        axis: SplitAxis,
        sizes: Vec<f32>,
        children: Vec<SplitNode>,
    },
}

impl Default for SplitNode {
    fn default() -> Self {
        Self::Split {
            axis: SplitAxis::Horizontal,
            sizes: Vec::new(),
            children: Vec::new(),
        }
    }
}

impl SplitNode {
    /// Every group in layout order.
    pub fn groups(&self) -> Vec<&TabGroup> {
        let mut out = Vec::new();
        self.collect_groups(&mut out);
        out
    }

    fn collect_groups<'a>(&'a self, out: &mut Vec<&'a TabGroup>) {
        match self {
            Self::Leaf(group) => out.push(group),
            Self::Split { children, .. } => children.iter().for_each(|c| c.collect_groups(out)),
        }
    }

    fn group_mut(&mut self, id: GroupId) -> Option<&mut TabGroup> {
        match self {
            Self::Leaf(group) => (group.id == id).then_some(group),
            Self::Split { children, .. } => children.iter_mut().find_map(|c| c.group_mut(id)),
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

    /// Puts `new` beside group `target` along `axis` (before it when `before`). In a split
    /// already running along `axis` it becomes a sibling taking half of the target's share
    /// (all siblings even out instead when that half would be at most [`MIN_PANE_RATIO`]);
    /// otherwise the target's leaf becomes a 50/50 split. Returns false when `target` is gone.
    fn insert_beside(
        &mut self,
        target: GroupId,
        axis: SplitAxis,
        before: bool,
        new: &TabGroup,
    ) -> bool {
        match self {
            Self::Leaf(g) if g.id == target => {
                let old = std::mem::take(self);
                let (first, second) = if before {
                    (Self::Leaf(new.clone()), old)
                } else {
                    (old, Self::Leaf(new.clone()))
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
                        .position(|c| matches!(c, Self::Leaf(g) if g.id == target))
                {
                    let half = sizes[i] / 2.0;
                    sizes[i] = half;
                    let at = if before { i } else { i + 1 };
                    children.insert(at, Self::Leaf(new.clone()));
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

    /// Removes the leaf of group `id`. Its ratio goes to the previous sibling (else the next);
    /// splits left with a single child collapse into it; an emptied root becomes the default.
    fn remove_group(&mut self, id: GroupId) {
        if matches!(self, Self::Leaf(g) if g.id == id) {
            *self = Self::default();
            return;
        }
        self.remove_group_inner(id);
    }

    fn remove_group_inner(&mut self, id: GroupId) -> bool {
        let Self::Split {
            sizes, children, ..
        } = self
        else {
            return false;
        };
        if let Some(i) = children
            .iter()
            .position(|c| matches!(c, Self::Leaf(g) if g.id == id))
        {
            children.remove(i);
            let share = sizes.remove(i);
            let last = sizes.len().saturating_sub(1);
            if let Some(heir) = sizes.get_mut(i.saturating_sub(1).min(last)) {
                *heir += share;
            }
        } else if !children.iter_mut().any(|c| c.remove_group_inner(id)) {
            return false;
        }
        if children.len() == 1 {
            *self = children.pop().expect("one child");
        }
        true
    }
}

/// Everything open for one database of one connection.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct WorktreeState {
    pub tabs: Vec<TabState>,
    pub split_root: SplitNode,
    /// The focused tab: always the shown tab of its group (the active group).
    pub active_tab: Option<TabId>,
    /// Agent sessions with an open tab in this worktree, in launch order, without duplicates.
    pub live_agents: Vec<String>,
    /// Approval cards still waiting for a decision or running (`Pending` / `Executing`), oldest
    /// first.
    pub pending_approvals: Vec<ApprovalRecord>,
    /// Cards that reached a final state and still show it: briefly, or until dismissed when
    /// expired.
    pub finished_cards: Vec<FinishedCard>,
    /// Writes of this worktree's agent sessions, oldest first (not kept across restarts).
    pub session_history: Vec<HistoryEntry>,
    /// Rows shown by each Result tab.
    pub results: HashMap<TabId, QueryResult>,
    next_tab_id: u64,
    next_group_id: u64,
}

/// A card whose approval reached a final state.
#[derive(Debug, Clone, PartialEq)]
pub struct FinishedCard {
    pub record: ApprovalRecord,
    pub finished_at_ms: u64,
}

/// One write of an agent session: a decided approval or an auto-approved statement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryEntry {
    /// `None` for writes that needed no approval.
    pub approval_id: Option<String>,
    pub agent_session_id: String,
    /// The statement that ran (the edited one after Edit & Run).
    pub statement: String,
    pub outcome: String,
}

impl WorktreeState {
    /// Every group in layout order.
    pub fn groups(&self) -> Vec<&TabGroup> {
        self.split_root.groups()
    }

    pub fn group(&self, id: GroupId) -> Option<&TabGroup> {
        self.groups().into_iter().find(|g| g.id == id)
    }

    /// The group whose strip holds `tab`.
    pub fn group_of(&self, tab: TabId) -> Option<GroupId> {
        self.groups()
            .into_iter()
            .find(|g| g.tabs.contains(&tab))
            .map(|g| g.id)
    }

    /// The group of the focused tab.
    pub fn active_group(&self) -> Option<GroupId> {
        self.active_tab.and_then(|t| self.group_of(t))
    }

    /// The tab each group shows, in layout order.
    pub fn shown_tabs(&self) -> Vec<TabId> {
        self.groups().into_iter().map(|g| g.active).collect()
    }

    /// Agent session IDs whose tab is currently shown in one of this worktree's split panes.
    pub fn visible_agent_sessions(&self) -> Vec<&str> {
        let shown = self.shown_tabs();
        self.tabs
            .iter()
            .filter(|t| shown.contains(&t.id))
            .filter_map(|t| match &t.kind {
                TabKind::Agent { agent_session_id } => Some(agent_session_id.as_str()),
                _ => None,
            })
            .collect()
    }

    /// Opens `kind` at the end of the active group's strip, shows and focuses it. Never
    /// splits; in an empty worktree it becomes the single root group.
    pub fn open_tab(&mut self, kind: TabKind) -> TabId {
        let id = self.push_tab(kind);
        match self.active_group() {
            Some(group) => self.append_to_group(group, id),
            None => self.root_group(id),
        }
        self.active_tab = Some(id);
        id
    }

    /// Appends `tab` to `group`'s strip and shows it there (focus unchanged).
    fn append_to_group(&mut self, group: GroupId, tab: TabId) {
        if let Some(g) = self.split_root.group_mut(group) {
            g.tabs.push(tab);
            g.active = tab;
        }
    }

    /// Makes `tab` the only tab of a new root group.
    fn root_group(&mut self, tab: TabId) {
        let id = self.new_group_id();
        self.split_root = SplitNode::Leaf(TabGroup {
            id,
            tabs: vec![tab],
            active: tab,
        });
    }

    fn new_group_id(&mut self) -> GroupId {
        self.next_group_id += 1;
        GroupId(self.next_group_id)
    }

    /// Opens `kind` at the end of `group`'s strip, shows and focuses it; like [`Self::open_tab`]
    /// when `group` is gone.
    pub fn open_tab_in(&mut self, group: GroupId, kind: TabKind) -> TabId {
        if self.group(group).is_none() {
            return self.open_tab(kind);
        }
        let id = self.push_tab(kind);
        self.append_to_group(group, id);
        self.active_tab = Some(id);
        id
    }

    /// Focuses `group`'s shown tab. False when the group is gone.
    pub fn focus_group(&mut self, group: GroupId) -> bool {
        let Some(shown) = self.group(group).map(|g| g.active) else {
            return false;
        };
        self.active_tab = Some(shown);
        true
    }

    /// Whether `tab` can move into a new pane beside `target`: both exist and `tab` is not the
    /// only tab of `target` (a pane cannot split away from itself).
    pub fn can_split(&self, tab: TabId, target: GroupId) -> bool {
        self.group_of(tab).is_some()
            && self
                .group(target)
                .is_some_and(|g| g.tabs.as_slice() != [tab])
    }

    /// Moves `tab` alone into a new pane on `side` of `target` and focuses it (see
    /// [`SplitNode::insert_beside`] for the layout rule). Its old pane closes when emptied.
    /// Returns false (no change) unless [`Self::can_split`].
    pub fn split_tab(&mut self, tab: TabId, target: GroupId, side: SplitSide) -> bool {
        if !self.can_split(tab, target) {
            return false;
        }
        self.remove_from_group(tab);
        let new = TabGroup {
            id: self.new_group_id(),
            tabs: vec![tab],
            active: tab,
        };
        self.split_root
            .insert_beside(target, side.axis(), side.before(), &new);
        self.active_tab = Some(tab);
        true
    }

    /// Moves `tab` to position `index` (clamped; counted after taking `tab` out) of `to`'s
    /// strip, where it is shown and focused; reorders when `to` is its own group. Its old pane
    /// closes when emptied. False (no change) when `tab` or `to` is gone.
    pub fn move_tab(&mut self, tab: TabId, to: GroupId, index: usize) -> bool {
        let Some(from) = self.group_of(tab) else {
            return false;
        };
        if self.group(to).is_none() {
            return false;
        }
        if from != to {
            self.remove_from_group(tab);
        }
        let Some(g) = self.split_root.group_mut(to) else {
            return false;
        };
        g.tabs.retain(|t| *t != tab);
        g.tabs.insert(index.min(g.tabs.len()), tab);
        g.active = tab;
        self.active_tab = Some(tab);
        true
    }

    /// Moves the boundary between children `index` and `index + 1` of the split at `path`
    /// (child indices from the root) to `at`, a fraction of that split's length. Only those two
    /// children change; each keeps at least [`MIN_PANE_RATIO`]. False when there is no such
    /// divider.
    pub fn set_divider(&mut self, path: &[usize], index: usize, at: f32) -> bool {
        let Some(SplitNode::Split { sizes, .. }) = self.split_root.node_at_mut(path) else {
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

    /// Drops the dragged `tab` on `target` after it landed on pane `onto`: reorders or moves
    /// it into a strip, splits at a pane edge, or moves it into a pane. A target recorded for
    /// another pane does nothing (returns false), as does one the layout rejects.
    pub fn drop_tab(&mut self, tab: TabId, target: DropTarget, onto: GroupId) -> bool {
        if target.group() != onto {
            return false;
        }
        match target {
            DropTarget::Strip(group, index) => {
                let from = self
                    .group(group)
                    .and_then(|g| g.tabs.iter().position(|t| *t == tab));
                let index = match from {
                    Some(from) if from < index => index - 1,
                    _ => index,
                };
                self.move_tab(tab, group, index)
            }
            DropTarget::Pane(group, PaneDrop::Edge(side)) => self.split_tab(tab, group, side),
            DropTarget::Pane(group, PaneDrop::Center) => {
                if self.group_of(tab) == Some(group) {
                    return false;
                }
                let end = self.group(group).map_or(0, |g| g.tabs.len());
                self.move_tab(tab, group, end)
            }
        }
    }

    /// The other tabs of `tab`'s group, in strip order.
    pub fn other_tabs(&self, tab: TabId) -> Vec<TabId> {
        self.group_of(tab)
            .and_then(|g| self.group(g))
            .map(|g| g.tabs.iter().copied().filter(|t| *t != tab).collect())
            .unwrap_or_default()
    }

    /// Shows `id` in its own group and focuses it; it never moves. Returns false (and changes
    /// nothing) when `id` is not open.
    pub fn activate_tab(&mut self, id: TabId) -> bool {
        let Some(group) = self.group_of(id) else {
            return false;
        };
        if let Some(g) = self.split_root.group_mut(group) {
            g.active = id;
        }
        self.active_tab = Some(id);
        true
    }

    /// Closes `id` and returns its agent session id when it was an Agent tab and no other
    /// open tab uses that session, so the caller can revoke the session token. Its group then
    /// shows the tab right of it (else left); an emptied group is removed. Focus moves only
    /// when `id` was focused: to its group's new shown tab, or — when the group vanished — to
    /// the group before it in layout order (else the first group).
    pub fn close_tab(&mut self, id: TabId) -> Option<String> {
        let idx = self.tabs.iter().position(|t| t.id == id)?;
        let tab = self.tabs.remove(idx);
        self.results.remove(&id);
        let next = self.remove_from_group(id);
        if self.active_tab == Some(id) {
            self.active_tab = next;
        }
        match tab.kind {
            TabKind::Agent { agent_session_id } if !self.uses_session(&agent_session_id) => {
                self.live_agents.retain(|s| *s != agent_session_id);
                Some(agent_session_id)
            }
            _ => None,
        }
    }

    /// Stores the editor text of a Query tab; other tab kinds are left untouched.
    pub fn set_draft(&mut self, id: TabId, text: String) {
        if let Some(TabState {
            kind: TabKind::Query { draft, .. },
            ..
        }) = self.tabs.iter_mut().find(|t| t.id == id)
        {
            *draft = text;
        }
    }

    /// Shows the Query tab of saved query `id`, opening one titled `name` with `sql` unless
    /// it is already open.
    pub fn open_saved_query(&mut self, id: &str, name: &str, sql: &str) -> TabId {
        let open = self
            .tabs
            .iter()
            .find(|t| matches!(&t.kind, TabKind::Query { saved: Some(s), .. } if s == id))
            .map(|t| t.id);
        if let Some(tab) = open {
            self.activate_tab(tab);
            return tab;
        }
        let tab = self.open_tab(TabKind::Query {
            draft: sql.to_string(),
            saved: Some(id.to_string()),
        });
        self.link_query(tab, id, name);
        tab
    }

    /// The saved query a Query tab edits.
    pub fn query_link(&self, tab: TabId) -> Option<&str> {
        self.tabs
            .iter()
            .find(|t| t.id == tab)
            .and_then(|t| match &t.kind {
                TabKind::Query { saved, .. } => saved.as_deref(),
                _ => None,
            })
    }

    /// Makes the Query tab `tab` edit saved query `id`, titled `name`.
    pub fn link_query(&mut self, tab: TabId, id: &str, name: &str) {
        if let Some(t) = self.tabs.iter_mut().find(|t| t.id == tab)
            && let TabKind::Query { saved, .. } = &mut t.kind
        {
            *saved = Some(id.to_string());
            t.title = name.to_string();
        }
    }

    /// Retitles tab `tab`.
    pub fn set_title(&mut self, tab: TabId, title: String) {
        if let Some(t) = self.tabs.iter_mut().find(|t| t.id == tab) {
            t.title = title;
        }
    }

    /// After saved query `id` was deleted: its tabs keep their text as plain Query tabs.
    pub fn unlink_saved(&mut self, id: &str) {
        for t in &mut self.tabs {
            if let TabKind::Query { saved, .. } = &mut t.kind
                && saved.as_deref() == Some(id)
            {
                *saved = None;
                t.title = t.kind.default_title();
            }
        }
    }

    /// Shows `object`'s Table tab, opening one unless a plain (non-jump) one is already open.
    pub fn open_object(&mut self, object: String) -> TabId {
        match self.plain_table_tab(&object) {
            Some(id) => {
                self.activate_tab(id);
                id
            }
            None => self.open_tab(TabKind::Table { object, jump: None }),
        }
    }

    /// Opens `kind` for an agent (`manta open`, `manta query --open-tab`) without covering any
    /// agent's terminal: it is shown in the first group (layout order) not showing an agent,
    /// taking focus only when that is the focused group; when every group shows an agent it
    /// joins the active group's strip in the background. Never splits.
    pub fn open_tab_for_agent(&mut self, kind: TabKind) -> TabId {
        let id = self.push_tab(kind);
        match (self.agent_free_group(), self.active_group()) {
            (Some(group), _) => {
                self.append_to_group(group, id);
                self.follow_if_focused(group, id);
            }
            (None, Some(active)) => {
                if let Some(g) = self.split_root.group_mut(active) {
                    g.tabs.push(id);
                }
            }
            (None, None) => {
                self.root_group(id);
                self.active_tab = Some(id);
            }
        }
        id
    }

    /// `manta open` of `object`: an open plain Table tab is shown in its own group unless that
    /// group shows an agent (then nothing changes); otherwise opens like
    /// [`Self::open_tab_for_agent`].
    pub fn open_object_for_agent(&mut self, object: String) -> TabId {
        let Some(id) = self.plain_table_tab(&object) else {
            return self.open_tab_for_agent(TabKind::Table { object, jump: None });
        };
        let group = self.group_of(id).expect("open tabs have a group");
        let shows_agent = self
            .group(group)
            .is_some_and(|g| g.active != id && self.is_agent_tab(g.active));
        if !shows_agent {
            if let Some(g) = self.split_root.group_mut(group) {
                g.active = id;
            }
            self.follow_if_focused(group, id);
        }
        id
    }

    /// The first group in layout order whose shown tab is not an agent.
    fn agent_free_group(&self) -> Option<GroupId> {
        self.groups()
            .into_iter()
            .find(|g| !self.is_agent_tab(g.active))
            .map(|g| g.id)
    }

    /// Focuses `tab` (now shown in `group`) when `group` is the active group or nothing is
    /// focused.
    fn follow_if_focused(&mut self, group: GroupId, tab: TabId) {
        if self.active_tab.is_none() || self.active_group() == Some(group) {
            self.active_tab = Some(tab);
        }
    }

    fn is_agent_tab(&self, id: TabId) -> bool {
        self.tabs
            .iter()
            .any(|t| t.id == id && matches!(t.kind, TabKind::Agent { .. }))
    }

    /// The open Table tab of `object` without a jump filter.
    fn plain_table_tab(&self, object: &str) -> Option<TabId> {
        self.tabs.iter().find_map(|t| match &t.kind {
            TabKind::Table {
                object: o,
                jump: None,
            } if o == object => Some(t.id),
            _ => None,
        })
    }

    /// Always opens a new Table tab of `object` filtered by `filter`, titled `title`; activates it.
    pub fn open_jump(&mut self, object: String, filter: String, title: String) -> TabId {
        let id = self.open_tab(TabKind::Table {
            object,
            jump: Some(filter),
        });
        if let Some(tab) = self.tabs.iter_mut().find(|t| t.id == id) {
            tab.title = title;
        }
        id
    }

    /// Opens a New Table tab (in Create mode) in the active group, optionally pre-selecting `schema`.
    pub fn open_new_table(&mut self, schema: Option<String>) -> TabId {
        self.open_tab(TabKind::NewTable { schema })
    }

    /// Shows the ER Diagram tab for `schema`, opening one unless one with the same schema is
    /// already open.
    pub fn open_er_diagram(&mut self, schema: Option<String>) -> TabId {
        if let Some(id) = self.tabs.iter().find_map(|t| match &t.kind {
            TabKind::ErDiagram { schema: s } if *s == schema => Some(t.id),
            _ => None,
        }) {
            self.activate_tab(id);
            return id;
        }
        self.open_tab(TabKind::ErDiagram { schema })
    }

    /// Shows the tab for `routine`, opening one unless a tab for an equal routine (same
    /// signature, so overloads stay separate) is already open.
    pub fn open_routine(&mut self, routine: RoutineInfo) -> TabId {
        if let Some(id) = self.tabs.iter().find_map(|t| match &t.kind {
            TabKind::Routine { routine: r } if *r == routine => Some(t.id),
            _ => None,
        }) {
            self.activate_tab(id);
            return id;
        }
        self.open_tab(TabKind::Routine { routine })
    }

    /// Updates an ER Diagram tab's schema and title; other tab kinds are left untouched.
    pub fn set_er_diagram_schema(&mut self, id: TabId, schema: Option<String>) {
        if let Some(t) = self.tabs.iter_mut().find(|t| t.id == id)
            && matches!(t.kind, TabKind::ErDiagram { .. })
        {
            t.kind = TabKind::ErDiagram { schema };
            t.title = t.kind.default_title();
        }
    }

    /// Shows the Compare & Sync tab, opening one unless one is already open in this worktree.
    pub fn open_compare_sync(&mut self) -> TabId {
        if let Some(id) = self.tabs.iter().find_map(|t| match &t.kind {
            TabKind::CompareSync => Some(t.id),
            _ => None,
        }) {
            self.activate_tab(id);
            return id;
        }
        self.open_tab(TabKind::CompareSync)
    }

    /// Shows the Server Dashboard tab, opening one unless one is already open in this worktree.
    pub fn open_server_dashboard(&mut self) -> TabId {
        if let Some(id) = self.tabs.iter().find_map(|t| match &t.kind {
            TabKind::ServerDashboard => Some(t.id),
            _ => None,
        }) {
            self.activate_tab(id);
            return id;
        }
        self.open_tab(TabKind::ServerDashboard)
    }

    /// Converts a `NewTable` tab in place into a plain `Table` tab for `object`, keeping its
    /// exact `TabId`, group, and strip position. Returns `false` when `tab` is missing or not
    /// a `NewTable` tab.
    pub fn replace_tab_with_table(&mut self, tab: TabId, object: String) -> bool {
        let Some(t) = self.tabs.iter_mut().find(|t| t.id == tab) else {
            return false;
        };
        if !matches!(t.kind, TabKind::NewTable { .. }) {
            return false;
        }
        t.kind = TabKind::Table { object, jump: None };
        t.title = t.kind.default_title();
        true
    }

    /// Updates all `Table` (plain and jump) and `Schema` tabs referencing `old` to `new`,
    /// updating their titles (including jump titles) and returning the updated tab ids.
    pub fn rename_object_tabs(&mut self, old: &str, new: &str) -> Vec<TabId> {
        if old == new {
            return Vec::new();
        }
        let old_bare = old.rsplit('.').next().unwrap_or(old);
        let new_bare = new.rsplit('.').next().unwrap_or(new);
        let mut updated = Vec::new();
        for t in &mut self.tabs {
            match &mut t.kind {
                TabKind::Table { object, jump } if object == old => {
                    *object = new.to_string();
                    if jump.is_some() {
                        if let Some(rest) = t.title.strip_prefix(&format!("{old} · ")) {
                            t.title = format!("{new} · {rest}");
                        } else if let Some(rest) = t.title.strip_prefix(&format!("{old_bare} · "))
                        {
                            t.title = format!("{new_bare} · {rest}");
                        } else if t.title == old {
                            t.title = new.to_string();
                        } else if t.title == old_bare {
                            t.title = new_bare.to_string();
                        }
                    } else {
                        t.title = t.kind.default_title();
                    }
                    updated.push(t.id);
                }
                TabKind::Schema { object } if object == old => {
                    *object = new.to_string();
                    t.title = t.kind.default_title();
                    updated.push(t.id);
                }
                _ => {}
            }
        }
        updated
    }

    /// Closes all `Table` and `Schema` tabs referencing `object`, returning the closed tab ids.
    pub fn close_object_tabs(&mut self, object: &str) -> Vec<TabId> {
        let ids: Vec<TabId> = self
            .tabs
            .iter()
            .filter_map(|t| match &t.kind {
                TabKind::Table { object: o, .. } | TabKind::Schema { object: o } if o == object => {
                    Some(t.id)
                }
                _ => None,
            })
            .collect();
        for &id in &ids {
            self.close_tab(id);
        }
        ids
    }

    /// Every card on screen: undecided and running ones, then finished ones.
    pub fn cards(&self) -> impl Iterator<Item = &ApprovalRecord> {
        self.pending_approvals
            .iter()
            .chain(self.finished_cards.iter().map(|c| &c.record))
    }

    /// Approvals still waiting for a decision.
    pub fn pending_count(&self) -> usize {
        self.pending_approvals
            .iter()
            .filter(|r| r.state == ApprovalState::Pending)
            .count()
    }

    /// Removes a finished card early (the history keeps it).
    pub fn dismiss_card(&mut self, approval_id: &str) {
        self.finished_cards
            .retain(|c| c.record.request.id != approval_id);
    }

    /// Drops finished cards shown for [`RESULT_FLASH_MS`]; expired cards stay until dismissed.
    /// Returns whether any card went.
    fn prune_finished(&mut self, now_ms: u64) -> bool {
        let before = self.finished_cards.len();
        self.finished_cards.retain(|c| {
            c.record.state == ApprovalState::Expired
                || now_ms.saturating_sub(c.finished_at_ms) < RESULT_FLASH_MS
        });
        self.finished_cards.len() != before
    }

    /// True when `agent_session_id` has needed an approval here, so its writes reach the
    /// history through the approval events and its audit lines are duplicates.
    fn session_uses_approvals(&self, agent_session_id: &str) -> bool {
        self.pending_approvals
            .iter()
            .any(|r| r.request.agent_session_id == agent_session_id)
            || self
                .session_history
                .iter()
                .any(|h| h.approval_id.is_some() && h.agent_session_id == agent_session_id)
    }

    fn apply_audit(&mut self, agent_session_id: String, statement: String, outcome: String) {
        // The executor reports a session closed mid-run only through the audit line; the
        // record is gone, so no final approval event will clear its card.
        let running = self.pending_approvals.iter().position(|r| {
            r.request.agent_session_id == agent_session_id
                && matches!(&r.state, ApprovalState::Executing { statement: s, .. } if *s == statement)
        });
        if let Some(i) = running
            && outcome.ends_with("(session closed)")
        {
            let record = self.pending_approvals.remove(i);
            self.session_history.push(HistoryEntry {
                approval_id: Some(record.request.id),
                agent_session_id,
                statement,
                outcome,
            });
            return;
        }
        if self.session_uses_approvals(&agent_session_id) {
            return;
        }
        self.session_history.push(HistoryEntry {
            approval_id: None,
            agent_session_id,
            statement,
            outcome,
        });
    }

    /// Returns true when `record` is a new `Pending` card.
    fn apply_approval(&mut self, record: ApprovalRecord, now_ms: u64) -> bool {
        let id = record.request.id.clone();
        let live = self
            .pending_approvals
            .iter()
            .position(|r| r.request.id == id);
        let recorded = self
            .session_history
            .iter()
            .any(|h| h.approval_id.as_deref() == Some(id.as_str()));
        if !record.state.is_terminal() {
            return match live {
                Some(i) => {
                    self.pending_approvals[i] = record;
                    false
                }
                None if recorded => false,
                None => {
                    let new = record.state == ApprovalState::Pending;
                    self.pending_approvals.push(record);
                    new
                }
            };
        }
        let ran = live.and_then(|i| match self.pending_approvals.remove(i).state {
            ApprovalState::Executing { statement, .. } => Some(statement),
            _ => None,
        });
        if recorded {
            // A repeated final event, e.g. the last waiter leaving.
            if let Some(card) = self
                .finished_cards
                .iter_mut()
                .find(|c| c.record.request.id == id)
            {
                card.record = record;
            }
            return false;
        }
        self.session_history.push(HistoryEntry {
            approval_id: Some(id),
            agent_session_id: record.request.agent_session_id.clone(),
            statement: ran.unwrap_or_else(|| record.request.statement.clone()),
            outcome: outcome_text(&record.state),
        });
        self.finished_cards.push(FinishedCard {
            record,
            finished_at_ms: now_ms,
        });
        false
    }

    fn uses_session(&self, agent_session_id: &str) -> bool {
        self.tabs.iter().any(
            |t| matches!(&t.kind, TabKind::Agent { agent_session_id: s } if s == agent_session_id),
        )
    }

    /// Takes `tab` out of its group: the group then shows the tab right of it (else left), or
    /// is removed when emptied. Returns the tab to focus if `tab` was the focused one: the
    /// group's new shown tab, or the shown tab of the group before the removed one in layout
    /// order (else the first group); `None` when no group is left.
    fn remove_from_group(&mut self, tab: TabId) -> Option<TabId> {
        let group = self.group_of(tab)?;
        let order: Vec<GroupId> = self.groups().iter().map(|g| g.id).collect();
        let g = self.split_root.group_mut(group)?;
        let i = g.tabs.iter().position(|t| *t == tab)?;
        g.tabs.remove(i);
        if !g.tabs.is_empty() {
            if g.active == tab {
                g.active = g.tabs[i.min(g.tabs.len() - 1)];
            }
            return Some(g.active);
        }
        self.split_root.remove_group(group);
        let pos = order.iter().position(|id| *id == group)?;
        let fallback = pos
            .checked_sub(1)
            .map(|p| order[p])
            .or_else(|| order.get(pos + 1).copied())?;
        self.group(fallback).map(|g| g.active)
    }

    fn push_tab(&mut self, kind: TabKind) -> TabId {
        self.next_tab_id += 1;
        let id = TabId(self.next_tab_id);
        if let TabKind::Agent { agent_session_id } = &kind
            && !self.live_agents.contains(agent_session_id)
        {
            self.live_agents.push(agent_session_id.clone());
        }
        self.tabs.push(TabState {
            id,
            title: kind.default_title(),
            kind,
        });
        id
    }
}

/// Which panel the right dock shows when open.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RightDockTab {
    #[default]
    Inspector,
    Approvals,
}

/// Open/closed state and active tab of the right dock.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RightDockState {
    pub open: bool,
    pub tab: RightDockTab,
}

impl RightDockState {
    pub fn toggle(&mut self) {
        self.open = !self.open;
    }

    pub fn open_tab(&mut self, tab: RightDockTab) {
        self.open = true;
        self.tab = tab;
    }

    pub fn toggle_tab(&mut self, tab: RightDockTab) {
        if self.open && self.tab == tab {
            self.open = false;
        } else {
            self.open = true;
            self.tab = tab;
        }
    }

    /// Auto-opens to `Approvals` on arrival of a new undocked pending approval; subsequent
    /// manual `close()` stays closed until the next arrival.
    pub fn on_undocked_approval_arrived(&mut self) {
        self.open = true;
        self.tab = RightDockTab::Approvals;
    }

    pub fn close(&mut self) {
        self.open = false;
    }
}

/// All worktrees plus the current selection in the connections and worktree panes.
#[derive(Debug, Default)]
pub struct WorkspaceState {
    selected_connection: Option<String>,
    active_worktree: Option<WorktreeKey>,
    worktrees: HashMap<WorktreeKey, WorktreeState>,
    last_database_for_connection: HashMap<String, String>,
}

impl WorkspaceState {
    /// Sets `selected_connection = Some(id)`. If `active_worktree` belongs to a *different*
    /// connection, clears `active_worktree = None` (keeping all entries in `worktrees` intact).
    pub fn select_connection(&mut self, connection_id: impl Into<String>) {
        let id = connection_id.into();
        if self
            .active_worktree
            .as_ref()
            .is_some_and(|key| key.connection_id != id)
        {
            self.active_worktree = None;
        }
        self.selected_connection = Some(id);
    }

    /// Clears `selected_connection` and `active_worktree` to return to `ConnectionHub`,
    /// preserving every opened `WorktreeState` and live agent session.
    pub fn open_connection_hub(&mut self) {
        self.selected_connection = None;
        self.active_worktree = None;
    }

    /// Records `key` as `last_database_for_connection[key.connection_id]` as well as setting
    /// `selected_connection` and `active_worktree`.
    pub fn select_worktree(&mut self, key: WorktreeKey) {
        self.selected_connection = Some(key.connection_id.clone());
        self.last_database_for_connection
            .insert(key.connection_id.clone(), key.database.clone());
        self.worktrees.entry(key.clone()).or_default();
        self.active_worktree = Some(key);
    }

    /// Picks the initial database when `list_databases()` finishes for `connection_id`:
    /// 1. `last_database` used on `connection_id` (if in `dbs`),
    /// 2. `default_database` (if `Some(non_empty)` and in `dbs`),
    /// 3. `dbs.first()`.
    pub fn resolve_initial_worktree(
        &self,
        connection_id: &str,
        default_database: Option<&str>,
        dbs: &[String],
    ) -> Option<WorktreeKey> {
        let chosen = self
            .last_database_for_connection
            .get(connection_id)
            .filter(|last| dbs.iter().any(|db| db == *last))
            .map(String::as_str)
            .or_else(|| {
                default_database.filter(|def| !def.is_empty() && dbs.iter().any(|db| db == def))
            })
            .or_else(|| dbs.first().map(String::as_str))?;
        Some(WorktreeKey::new(connection_id, chosen))
    }

    pub fn selected_connection(&self) -> Option<&str> {
        self.selected_connection.as_deref()
    }

    pub fn active_worktree_key(&self) -> Option<&WorktreeKey> {
        self.active_worktree.as_ref()
    }

    pub fn active_worktree(&self) -> Option<&WorktreeState> {
        self.worktrees.get(self.active_worktree.as_ref()?)
    }

    /// State of `key`, if it was ever opened.
    pub fn worktree(&self, key: &WorktreeKey) -> Option<&WorktreeState> {
        self.worktrees.get(key)
    }

    /// Every worktree opened so far, in no particular order.
    pub fn worktrees(&self) -> impl Iterator<Item = (&WorktreeKey, &WorktreeState)> {
        self.worktrees.iter()
    }

    /// State of `key`, created empty on first use.
    pub fn worktree_mut(&mut self, key: &WorktreeKey) -> &mut WorktreeState {
        self.worktrees.entry(key.clone()).or_default()
    }

    /// Drops every worktree of a deleted connection, and the selection when it pointed there.
    pub fn forget_connection(&mut self, connection_id: &str) {
        self.worktrees
            .retain(|key, _| key.connection_id != connection_id);
        self.last_database_for_connection.remove(connection_id);
        if self.selected_connection.as_deref() == Some(connection_id) {
            self.selected_connection = None;
        }
        if self
            .active_worktree
            .as_ref()
            .is_some_and(|key| key.connection_id == connection_id)
        {
            self.active_worktree = None;
        }
    }

    /// Applies a bridge event to its worktree: `manta open` shows (or reuses) the object's
    /// Table tab, `manta query --open-tab` opens a Result tab, and audit lines extend the
    /// session history. The active worktree does not change.
    pub fn apply_ui_event(&mut self, event: UiEvent) {
        match event {
            UiEvent::OpenObjectTab { worktree, object } => {
                self.worktree_mut(&worktree).open_object_for_agent(object);
            }
            UiEvent::OpenQueryResultTab {
                worktree,
                title,
                result,
            } => {
                let wt = self.worktree_mut(&worktree);
                let id = wt.open_tab_for_agent(TabKind::Result { title });
                wt.results.insert(id, result);
            }
            UiEvent::AuditLogged {
                worktree,
                agent_session_id,
                statement,
                outcome,
            } => self
                .worktree_mut(&worktree)
                .apply_audit(agent_session_id, statement, outcome),
        }
    }

    /// Applies an approval change to its worktree's cards: undecided and running records are
    /// cards; a final state moves the card to the session history and keeps it on screen as a
    /// finished card. Returns true when a new `Pending` card appeared (to notify the user).
    pub fn apply_approval_event(&mut self, event: ApprovalEvent, now_ms: u64) -> bool {
        let ApprovalEvent::Changed(record) = event;
        let key = record.request.worktree.clone();
        self.worktree_mut(&key).apply_approval(record, now_ms)
    }

    /// Returns true iff `worktree` is currently active and `agent_session_id` has a shown
    /// `Agent` tab in its split layout (so cards dock directly beneath its terminal).
    pub fn is_approval_docked(&self, worktree: &WorktreeKey, agent_session_id: &str) -> bool {
        if self.active_worktree.as_ref() != Some(worktree) {
            return false;
        }
        self.worktrees
            .get(worktree)
            .is_some_and(|wt| wt.visible_agent_sessions().contains(&agent_session_id))
    }

    /// Applies `event` and auto-opens `right_dock` to `Approvals` iff a new `Pending` approval
    /// arrived that is not docked under a visible agent pane. Returns true when a new
    /// `Pending` approval arrived.
    pub fn receive_approval_event(
        &mut self,
        event: ApprovalEvent,
        now_ms: u64,
        right_dock: &mut RightDockState,
    ) -> bool {
        let ApprovalEvent::Changed(ref record) = event;
        let worktree = record.request.worktree.clone();
        let session_id = record.request.agent_session_id.clone();
        let new_pending = self.apply_approval_event(event, now_ms);
        if new_pending && !self.is_approval_docked(&worktree, &session_id) {
            right_dock.on_undocked_approval_arrived();
        }
        new_pending
    }

    /// Replaces every worktree's undecided and running cards with `pending` (all pending
    /// records, after the event stream lagged or at startup).
    pub fn resync_approvals(&mut self, pending: Vec<ApprovalRecord>) {
        for wt in self.worktrees.values_mut() {
            wt.pending_approvals.clear();
        }
        for record in pending {
            let key = record.request.worktree.clone();
            self.worktree_mut(&key).pending_approvals.push(record);
        }
    }

    /// Drops finished cards that have been shown long enough. Returns whether any went.
    pub fn prune_finished(&mut self, now_ms: u64) -> bool {
        self.worktrees
            .values_mut()
            .map(|wt| wt.prune_finished(now_ms))
            .filter(|pruned| *pruned)
            .count()
            > 0
    }

    /// Cards of every worktree.
    pub fn all_cards(&self) -> impl Iterator<Item = &ApprovalRecord> {
        self.worktrees.values().flat_map(WorktreeState::cards)
    }

    /// Where the title-bar approvals button should take the user: `None` when the active
    /// worktree has pending approvals (or no worktree has any), so the button just toggles the
    /// drawer; otherwise the worktree with the oldest pending approval.
    pub fn approvals_target(&self) -> Option<WorktreeKey> {
        if self
            .active_worktree()
            .is_some_and(|wt| wt.pending_count() > 0)
        {
            return None;
        }
        self.worktrees
            .iter()
            .flat_map(|(key, wt)| {
                wt.pending_approvals
                    .iter()
                    .filter(|r| r.state == ApprovalState::Pending)
                    .map(move |r| (r.request.created_at_ms, key))
            })
            .min_by(|(at_a, a), (at_b, b)| {
                at_a.cmp(at_b)
                    .then_with(|| a.connection_id.cmp(&b.connection_id))
                    .then_with(|| a.database.cmp(&b.database))
            })
            .map(|(_, key)| key.clone())
    }

    /// The ⚠ count of a worktree: its pending approvals, unless it is active (its cards are
    /// on screen then).
    pub fn badge_count(&self, key: &WorktreeKey) -> usize {
        if self.active_worktree.as_ref() == Some(key) {
            return 0;
        }
        self.worktrees
            .get(key)
            .map_or(0, WorktreeState::pending_count)
    }

    /// The ⚠ count of a connection: pending approvals of its inactive worktrees.
    pub fn connection_badge_count(&self, connection_id: &str) -> usize {
        self.worktrees
            .keys()
            .filter(|k| k.connection_id == connection_id)
            .map(|k| self.badge_count(k))
            .sum()
    }
}

/// The card's status line: how long the agent still waits on it, or its outcome.
pub fn card_status(record: &ApprovalRecord, now_ms: u64) -> String {
    match &record.state {
        ApprovalState::Pending if record.active_waiters > 0 => {
            let since = record
                .waiting_since_ms
                .unwrap_or(record.request.created_at_ms);
            let waited = now_ms.saturating_sub(since) / 1000;
            format!(
                "Agent đang chờ (còn {}s)",
                u64::from(record.request.wait_secs).saturating_sub(waited)
            )
        }
        ApprovalState::Pending => "Agent đã tạm dừng — sẽ nhận kết quả khi quay lại".into(),
        state => outcome_text(state),
    }
}

/// Whether an approval card's controls (Approve & Run, Edit & Run, Reject, Run edited
/// statement, Cancel and the reject note) accept input: only while the approval is pending and
/// no decision was sent from the card yet, so one decision disables them all (single shot).
pub fn card_actions_enabled(busy: bool, state: &ApprovalState) -> bool {
    !busy && *state == ApprovalState::Pending
}

/// Approvals among `records` still waiting for a decision, counted as the title-bar badge
/// counts them: finished cards still on show are not waiting.
pub fn waiting_count<'a>(records: impl IntoIterator<Item = &'a ApprovalRecord>) -> usize {
    records
        .into_iter()
        .filter(|r| r.state == ApprovalState::Pending)
        .count()
}

/// What the approval drawer says when it holds no card: with approvals waiting on cards
/// docked under a visible agent, it only has no *other* approvals.
pub fn drawer_empty_text(docked_waiting: usize) -> &'static str {
    if docked_waiting > 0 {
        "No other approvals waiting"
    } else {
        "No approvals waiting"
    }
}

/// Shortest an approval card's read-only SQL block gets (Phase 1's fixed height).
pub const SQL_MIN_H: f32 = 96.;
/// Tallest the block grows with the statement before it scrolls.
pub const SQL_MAX_H: f32 = 160.;
/// Row height of the library editor, relative to the mono font size (its own constant is
/// private).
const EDITOR_LINE_HEIGHT: f32 = 1.5;
/// Room for the editor's own vertical padding around the rows.
const SQL_PAD_Y: f32 = 16.;
/// Text width of the SQL block on the narrowest card (in the drawer), and a mono glyph's
/// advance relative to the font size: together they estimate where the editor soft-wraps.
const SQL_TEXT_W: f32 = 300.;
const MONO_ADVANCE: f32 = 0.6;

/// Height of an approval card's read-only SQL block at `mono_font_size`: the statement's rows
/// as the editor soft-wraps them (a long line takes several), between [`SQL_MIN_H`] and
/// [`SQL_MAX_H`].
pub fn sql_block_height(sql: &str, mono_font_size: f32) -> f32 {
    let cols = ((SQL_TEXT_W / (mono_font_size * MONO_ADVANCE)) as usize).max(1);
    let rows: usize = sql
        .lines()
        .map(|line| line.chars().count().div_ceil(cols).max(1))
        .sum();
    let line_h = mono_font_size * EDITOR_LINE_HEIGHT;
    (rows.max(1) as f32 * line_h + SQL_PAD_Y).clamp(SQL_MIN_H, SQL_MAX_H)
}

/// Time left before a pending card expires, e.g. `Hết hạn sau 29:41`.
pub fn expiry_text(record: &ApprovalRecord, now_ms: u64) -> String {
    let secs = record.expires_at_ms.saturating_sub(now_ms).div_ceil(1000);
    format!("Hết hạn sau {}:{:02}", secs / 60, secs % 60)
}

/// Short outcome of an approval, for finished cards and the session history.
pub fn outcome_text(state: &ApprovalState) -> String {
    match state {
        ApprovalState::Pending => "Đang chờ duyệt".into(),
        ApprovalState::Executing { .. } => "Đang chạy…".into(),
        ApprovalState::Executed { result } => {
            let n = result.rows_affected;
            format!("✓ {n} {} affected", if n == 1 { "row" } else { "rows" })
        }
        ApprovalState::Failed { error } => format!("✗ {error}"),
        ApprovalState::Rejected { note: Some(note) } => format!("Đã từ chối: {note}"),
        ApprovalState::Rejected { note: None } => "Đã từ chối".into(),
        ApprovalState::Expired => "Đã hết hạn".into(),
        ApprovalState::Cancelled => "Đã hủy".into(),
    }
}

/// Human name of a statement kind.
pub fn statement_kind_label(kind: StatementKind) -> &'static str {
    match kind {
        StatementKind::Read => "read",
        StatementKind::Write => "write",
        StatementKind::Ddl => "DDL",
        StatementKind::SessionSwitch => "session switch",
        StatementKind::Unknown => "unrecognized statement",
    }
}

/// Body of the OS notification for a new approval: agent, connection/database and statement
/// kind only. Never the SQL, the reason or preview values — it may show on a lock screen.
pub fn notification_body(record: &ApprovalRecord, connection_name: &str) -> String {
    let r = &record.request;
    format!(
        "{} · {connection_name}/{} · {}",
        r.agent_name,
        r.worktree.database,
        statement_kind_label(r.statement_kind)
    )
}

/// Cell edits staged in a data grid, in staging order, until the user commits or discards.
/// A cell is identified by its row's primary key and its column.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct StagedEdits {
    edits: Vec<CellEdit>,
}

impl StagedEdits {
    /// Stages `value` for the cell, replacing a value already staged for it.
    pub fn stage(&mut self, row_pk: Vec<(String, Value)>, column: impl Into<String>, value: Value) {
        let column = column.into();
        match self.position(&row_pk, &column) {
            Some(i) => self.edits[i].new_value = value,
            None => self.edits.push(CellEdit {
                primary_key: row_pk,
                column,
                new_value: value,
                extra_sets: Vec::new(),
                limit_one: false,
            }),
        }
    }

    /// Like [`Self::stage`], but staging the cell's `original` value removes its entry.
    pub fn stage_against_original(
        &mut self,
        row_pk: Vec<(String, Value)>,
        column: impl Into<String>,
        value: Value,
        original: &Value,
    ) {
        let column = column.into();
        if value == *original {
            if let Some(i) = self.position(&row_pk, &column) {
                self.edits.remove(i);
            }
        } else {
            self.stage(row_pk, column, value);
        }
    }

    /// The value staged for the cell, if any.
    pub fn get(&self, row_pk: &[(String, Value)], column: &str) -> Option<&Value> {
        self.position(row_pk, column)
            .map(|i| &self.edits[i].new_value)
    }

    pub fn len(&self) -> usize {
        self.edits.len()
    }

    pub fn is_empty(&self) -> bool {
        self.edits.is_empty()
    }

    /// One parameterised `UPDATE` per staged edit, each followed by a comment listing its
    /// parameters (new value, then the primary-key values). `table` is the driver's object
    /// reference (`schema.table` on PostgreSQL). Display only: never executed.
    pub fn preview_sql(&self, engine: EngineKind, table: &str) -> Vec<String> {
        self.edits
            .iter()
            .map(|edit| {
                let sql = match (engine, table.split_once('.')) {
                    (EngineKind::Postgres, Some((schema, name))) => {
                        build_edit_sql_in(engine, Some(schema), name, edit)
                    }
                    _ => build_edit_sql(engine, table, edit),
                };
                let params: Vec<String> = std::iter::once(&edit.new_value)
                    .chain(edit.primary_key.iter().map(|(_, v)| v))
                    .map(sql_literal)
                    .collect();
                match sql {
                    Ok(sql) => format!("{sql}; -- {}", params.join(", ")).replace('\n', "\\n"),
                    Err(err) => format!("-- {err}"),
                }
            })
            .collect()
    }

    /// Drops every staged edit, so the grid shows the original values again.
    pub fn discard(&mut self) {
        self.edits.clear();
    }

    /// Hands over every staged edit in staging order and leaves the set empty.
    pub fn take(&mut self) -> Vec<CellEdit> {
        std::mem::take(&mut self.edits)
    }

    /// All staged cell edits in staging order.
    pub fn as_slice(&self) -> &[CellEdit] {
        &self.edits
    }

    fn position(&self, row_pk: &[(String, Value)], column: &str) -> Option<usize> {
        self.edits
            .iter()
            .position(|e| e.column == column && e.primary_key == row_pk)
    }
}

/// A value written as an SQL literal, for previews.
fn sql_literal(value: &Value) -> String {
    match value {
        Value::Null => "NULL".into(),
        Value::Bool(b) => if *b { "TRUE" } else { "FALSE" }.into(),
        Value::Int(i) => i.to_string(),
        Value::Float(f) => f.to_string(),
        Value::Text(s) => format!("'{}'", s.replace('\'', "''")),
        Value::Json(j) => format!("'{}'", j.to_string().replace('\'', "''")),
        Value::Bytes(b) => format!("<{} bytes>", b.len()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn open_jump_always_opens_new_tab() {
        let mut wt = WorktreeState::default();
        let t1 = wt.open_jump(
            "customers".into(),
            "\"id\" = 42".into(),
            "customers · id = 42".into(),
        );
        let t2 = wt.open_jump(
            "customers".into(),
            "\"id\" = 42".into(),
            "customers · id = 42".into(),
        );
        assert_ne!(t1, t2);
        assert_eq!(wt.tabs.len(), 2);
        assert_eq!(wt.active_tab, Some(t2));
        for tab in &wt.tabs {
            assert_eq!(tab.title, "customers · id = 42");
            assert_eq!(
                tab.kind,
                TabKind::Table {
                    object: "customers".into(),
                    jump: Some("\"id\" = 42".into()),
                }
            );
        }
    }

    #[test]
    fn open_object_skips_jump_tabs() {
        let mut wt = WorktreeState::default();
        let jump_id = wt.open_jump(
            "customers".into(),
            "\"id\" = 42".into(),
            "customers · id = 42".into(),
        );
        let plain_id = wt.open_object("customers".into());
        assert_ne!(plain_id, jump_id);
        assert_eq!(wt.tabs.len(), 2);
        assert_eq!(wt.active_tab, Some(plain_id));

        let reused = wt.open_object("customers".into());
        assert_eq!(reused, plain_id);
        assert_eq!(wt.tabs.len(), 2);
    }

    #[test]
    fn open_er_diagram_and_set_schema_behave_cleanly() {
        let mut wt = WorktreeState::default();
        let pub_id = wt.open_er_diagram(Some("public".into()));
        assert_eq!(wt.tabs[0].title, "ER · public");
        assert_eq!(wt.open_er_diagram(Some("public".into())), pub_id);
        assert_eq!(wt.tabs.len(), 1);

        let other_id = wt.open_er_diagram(Some("analytics".into()));
        assert_ne!(other_id, pub_id);
        assert_eq!(wt.tabs.len(), 2);

        let bare_id = wt.open_er_diagram(None);
        assert_eq!(wt.tabs[2].title, "ER Diagram");
        wt.set_er_diagram_schema(bare_id, Some("sales".into()));
        assert_eq!(wt.tabs[2].title, "ER · sales");
        assert_eq!(
            wt.tabs[2].kind,
            TabKind::ErDiagram {
                schema: Some("sales".into()),
            }
        );
    }

    #[test]
    fn open_compare_sync_is_singleton_per_worktree() {
        let mut wt = WorktreeState::default();
        let id = wt.open_compare_sync();
        assert_eq!(wt.tabs[0].title, "Compare & Sync");
        assert_eq!(wt.tabs[0].kind, TabKind::CompareSync);
        assert_eq!(wt.open_compare_sync(), id);
        assert_eq!(wt.tabs.len(), 1);
    }

    #[test]
    fn open_server_dashboard_is_singleton_per_worktree() {
        let mut wt = WorktreeState::default();
        let id = wt.open_server_dashboard();
        assert_eq!(wt.tabs[0].title, "Server Dashboard");
        assert_eq!(wt.tabs[0].kind, TabKind::ServerDashboard);
        assert_eq!(wt.open_server_dashboard(), id);
        assert_eq!(wt.tabs.len(), 1);
    }
}
