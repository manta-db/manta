//! Pure-Rust workspace state: one [`WorktreeState`] per (connection, database) pair.
//!
//! No GPUI types live here so the model can be unit-tested. Switching worktrees only changes
//! which entry is active; nothing is dropped, so tabs, drafts, layouts and live agent sessions
//! survive (Review Focus #5).
//!
//! Layout model: `tabs` stores every open tab; [`Layouts`] is the tab row, and each of its
//! layouts is a split tree of single-view panes (one pane per tab). Every tab is a pane of
//! exactly one layout. Opening a tab adds a layout; splits come from opening beside a pane or
//! moving one. Whenever a worktree has tabs, `active_tab()` is the active layout's focused pane.
//!
//! Bridge wiring: [`WorkspaceState::apply_ui_event`] and
//! [`WorkspaceState::apply_approval_event`] fold the bridge's events into the model; the
//! approval cards, their status line ([`card_status`]) and each worktree's session history
//! live here too.

use crate::i18n::{mark, tr};
use crate::trf;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use std::time::{SystemTime, UNIX_EPOCH};

use manta_core::agent_resume::AgentSessionRecord;
use manta_core::approval::{ApprovalEvent, ApprovalRecord, ApprovalRequest, ApprovalState};
use manta_core::classifier::StatementKind;
use manta_core::connection::{EngineKind, EnvTag, WorktreeKey};
use manta_core::driver::{CellEdit, DataModel, QueryResult, RoutineInfo, Value};
use manta_core::ipc::UiEvent;
use manta_drivers::sql_util::{build_edit_sql, build_edit_sql_in};

use crate::keyvalue::shown_pattern;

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
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TabId(pub u64);

/// What a tab shows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum TabKind {
    Table {
        object: String,
        jump: Option<String>,
    },
    /// `saved`: id of the saved query this tab edits (Save overwrites it). `file`: the `.sql`
    /// file this tab saves to instead.
    Query {
        draft: String,
        saved: Option<String>,
        #[serde(default)]
        file: Option<PathBuf>,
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
    /// Standalone document collection browser (`DataModel::Document`).
    Document {
        object: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        initial_filter: Option<String>,
    },
    /// Key browser of a key-value database (`DataModel::KeyValue`). `selected_key`: the open
    /// key as `KvBytes::display` writes it.
    KeyValue {
        pattern: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        selected_key: Option<String>,
    },
    /// Interactive native database CLI (`psql`, `mysql`, `sqlite3`, `duckdb`) on a PTY.
    Cli {
        label: String,
    },
}

impl TabKind {
    /// The tab that shows `object` on a connection of data model `model`.
    pub fn for_object(model: DataModel, object: String) -> Self {
        match model {
            DataModel::Tabular => Self::Table { object, jump: None },
            DataModel::Document => Self::Document {
                object,
                initial_filter: None,
            },
            DataModel::KeyValue => Self::KeyValue {
                pattern: object,
                selected_key: None,
            },
        }
    }

    /// Whether an open tab of this kind already shows what opening `wanted` would.
    fn shows(&self, wanted: &TabKind) -> bool {
        match (self, wanted) {
            (Self::KeyValue { pattern: open, .. }, Self::KeyValue { pattern, .. }) => {
                open == pattern
            }
            _ => self == wanted,
        }
    }

    fn default_title(&self) -> String {
        match self {
            Self::Table { object, .. }
            | Self::Schema { object }
            | Self::Document { object, .. } => object.clone(),
            Self::KeyValue { pattern, .. } => shown_pattern(pattern),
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

impl TabState {
    /// The title to show. The workspace file keeps titles in English, so a fixed default one
    /// is translated here.
    pub fn shown_title(&self) -> String {
        if self.title != self.kind.default_title() {
            return self.title.clone();
        }
        match &self.kind {
            TabKind::NewTable { .. } => tr("New Table").into(),
            TabKind::Query { .. } => tr("Query").into(),
            TabKind::Agent { .. } => tr("Agent").into(),
            TabKind::ErDiagram { schema: None } => tr("ER Diagram").into(),
            TabKind::CompareSync => tr("Compare & Sync").into(),
            TabKind::ServerDashboard => tr("Server Dashboard").into(),
            _ => self.title.clone(),
        }
    }
}

pub use crate::layout::{
    Direction, DropAnchor, DropTarget, LayoutId, LayoutTab, Layouts, MIN_PANE_RATIO, PaneDrop,
    SplitAxis, SplitNode, SplitSide, pane_drop_zone,
};

/// Everything open for one database of one connection.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct WorktreeState {
    pub tabs: Vec<TabState>,
    /// The tab row: every open tab is a pane of exactly one layout.
    layouts: Layouts,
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
    /// Panes opened beside each agent session's pane, oldest first.
    agent_companions: HashMap<String, Vec<TabId>>,
    /// Background layouts an agent open overflowed into, keyed to the agent's layout.
    overflow_from: HashMap<LayoutId, LayoutId>,
    /// Anchor pane and side for the next pane the user opens (set by the split chords).
    pub pending_placement: Option<(TabId, SplitSide)>,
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
    /// The tab row: layouts of panes.
    pub fn layouts(&self) -> &Layouts {
        &self.layouts
    }

    /// The focused tab: the focused pane of the active layout.
    pub fn active_tab(&self) -> Option<TabId> {
        self.layouts.focused()
    }

    /// The panes of the active layout, in layout order.
    pub fn shown_tabs(&self) -> Vec<TabId> {
        self.layouts.shown()
    }

    /// Agent session IDs with a pane in the active layout.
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

    /// The pane that names layout `id` in the tab row: its first agent pane in layout order,
    /// else its first pane.
    pub fn layout_lead(&self, id: LayoutId) -> Option<TabId> {
        let panes = self.layouts.panes(id);
        panes
            .iter()
            .copied()
            .find(|p| self.is_agent_tab(*p))
            .or_else(|| panes.first().copied())
    }

    /// Opens `kind` as a new layout at the end of the tab row, activated and focused.
    pub fn open_tab(&mut self, kind: TabKind) -> TabId {
        let id = self.push_tab(kind);
        self.layouts.push(id, true);
        self.place_opened(id);
        id
    }

    /// Moves the just-opened pane `new` beside the pending placement's anchor (if it is still
    /// open) and clears the placement either way.
    pub fn place_opened(&mut self, new: TabId) {
        if let Some((anchor, side)) = self.pending_placement.take() {
            self.layouts.move_beside(new, anchor, side);
        }
    }

    /// Opens `kind` in a new pane on `side` of pane `target` and focuses it; like
    /// [`Self::open_tab`] when `target` is not open.
    pub fn open_tab_beside(&mut self, target: TabId, kind: TabKind, side: SplitSide) -> TabId {
        if self.layouts.layout_of(target).is_none() {
            return self.open_tab(kind);
        }
        let id = self.push_tab(kind);
        self.layouts.insert_beside(target, id, side);
        self.layouts.focus(id);
        id
    }

    /// Focuses pane `id` and activates its layout; it never moves. False (no change) when `id`
    /// is not open.
    pub fn activate_tab(&mut self, id: TabId) -> bool {
        // Focusing an existing pane (an open deduped to it) consumes the placement.
        self.pending_placement = None;
        if let Some(l) = self.layouts.layout_of(id) {
            self.overflow_from.remove(&l);
        }
        self.layouts.focus(id)
    }

    /// Activates layout `id` (its focused pane takes focus). False when it is gone.
    pub fn activate_layout(&mut self, id: LayoutId) -> bool {
        self.overflow_from.remove(&id);
        self.layouts.activate(id)
    }

    /// Whether pane `tab` can move into a new pane beside pane `target`: both are open and
    /// differ.
    pub fn can_split(&self, tab: TabId, target: TabId) -> bool {
        tab != target
            && self.layouts.layout_of(tab).is_some()
            && self.layouts.layout_of(target).is_some()
    }

    /// Moves pane `tab` into a new pane on `side` of `target` and focuses it (see
    /// [`Layouts::insert_beside`] for the layout rule); its old layout closes when emptied.
    /// Returns false (no change) unless [`Self::can_split`].
    pub fn split_tab(&mut self, tab: TabId, target: TabId, side: SplitSide) -> bool {
        self.layouts.move_beside(tab, target, side)
    }

    /// Moves pane `tab` into `layout`, right of its focused pane, and focuses it. False (no
    /// change) when either is gone or `tab` is already there.
    pub fn move_to_layout(&mut self, tab: TabId, layout: LayoutId) -> bool {
        self.layouts.move_to_layout(tab, layout)
    }

    /// Moves pane `tab` into its own layout at tab-row `index` (clamped) and focuses it.
    pub fn move_to_new_layout(&mut self, tab: TabId, index: usize) -> bool {
        self.layouts.move_to_new_layout(tab, index)
    }

    /// Moves layout `id` to tab-row `index` (clamped). The active layout is unchanged.
    pub fn reorder_layout(&mut self, id: LayoutId, index: usize) -> bool {
        self.layouts.reorder(id, index)
    }

    /// Moves a divider of `layout`; see [`Layouts::set_divider`].
    pub fn set_divider(&mut self, layout: LayoutId, path: &[usize], index: usize, at: f32) -> bool {
        self.layouts.set_divider(layout, path, index, at)
    }

    /// Drops the dragged pane `tab` on `target` after the drop landed on `onto`: splits at a
    /// pane edge, or moves it into a layout or a new one. A target recorded for another place
    /// does nothing (returns false), as does a pane's center or a move the layout rejects.
    pub fn drop_tab(&mut self, tab: TabId, target: DropTarget, onto: DropAnchor) -> bool {
        if target.anchor() != onto {
            return false;
        }
        match target {
            DropTarget::Pane(pane, PaneDrop::Edge(side)) => self.split_tab(tab, pane, side),
            DropTarget::Pane(_, PaneDrop::Center) => false,
            DropTarget::Layout(layout) => self.move_to_layout(tab, layout),
            DropTarget::NewLayout(index) => self.move_to_new_layout(tab, index),
        }
    }

    /// The other panes of `tab`'s layout, in layout order.
    pub fn other_tabs(&self, tab: TabId) -> Vec<TabId> {
        self.layouts
            .layout_of(tab)
            .map(|l| self.layouts.panes(l))
            .unwrap_or_default()
            .into_iter()
            .filter(|t| *t != tab)
            .collect()
    }

    /// Closes `id` and returns its agent session id when it was an Agent tab and no other
    /// open tab uses that session, so the caller can revoke the session token. Its pane leaves
    /// its layout (see [`Layouts::remove`] for where focus goes); an emptied layout closes.
    pub fn close_tab(&mut self, id: TabId) -> Option<String> {
        let idx = self.tabs.iter().position(|t| t.id == id)?;
        let tab = self.tabs.remove(idx);
        self.results.remove(&id);
        self.layouts.remove(id);
        for c in self.agent_companions.values_mut() {
            c.retain(|p| *p != id);
        }
        let layouts = &self.layouts;
        self.overflow_from
            .retain(|from, to| layouts.get(*from).is_some() && layouts.get(*to).is_some());
        match tab.kind {
            TabKind::Agent { agent_session_id } if !self.uses_session(&agent_session_id) => {
                self.live_agents.retain(|s| *s != agent_session_id);
                Some(agent_session_id)
            }
            _ => None,
        }
    }

    /// Points Agent tab `tab` at `agent_session_id` (a restored tab's relaunched session),
    /// keeping its place in the tab row and in `live_agents`. False when `tab` is not an Agent
    /// tab.
    pub fn set_agent_session(&mut self, tab: TabId, agent_session_id: String) -> bool {
        let Some(TabKind::Agent {
            agent_session_id: id,
        }) = self
            .tabs
            .iter_mut()
            .find(|t| t.id == tab)
            .map(|t| &mut t.kind)
        else {
            return false;
        };
        let old = std::mem::replace(id, agent_session_id.clone());
        match self.live_agents.iter_mut().find(|s| **s == old) {
            Some(s) => *s = agent_session_id,
            None => self.live_agents.push(agent_session_id),
        }
        true
    }

    pub fn rename_layout(&mut self, id: LayoutId, name: Option<String>) -> bool {
        self.layouts.rename(id, name)
    }

    pub fn settle_layout(&mut self, id: LayoutId, now_ms: u64) -> bool {
        self.layouts.settle(id, now_ms)
    }

    pub fn unsettle_layout(&mut self, id: LayoutId) -> bool {
        self.layouts.unsettle(id)
    }

    pub fn step_layout(&mut self, by: isize) -> bool {
        self.layouts.step(by)
    }

    pub fn toggle_zoom(&mut self, pane: TabId) -> bool {
        self.layouts.toggle_zoom(pane)
    }

    /// Focuses the pane next to the focused one on side `dir`. False when there is none.
    pub fn focus_neighbour(&mut self, dir: Direction) -> bool {
        let next = self
            .layouts
            .focused()
            .and_then(|p| self.layouts.neighbour(p, dir));
        next.is_some_and(|p| self.layouts.focus(p))
    }

    /// Swaps the focused pane with its neighbour on side `dir`; focus stays on it.
    pub fn swap_neighbour(&mut self, dir: Direction) -> bool {
        let Some(cur) = self.layouts.focused() else {
            return false;
        };
        self.layouts
            .neighbour(cur, dir)
            .is_some_and(|n| self.layouts.swap(cur, n))
    }

    /// Closes every pane of layout `id` in layout order; returns the agent sessions to revoke.
    pub fn close_layout(&mut self, id: LayoutId) -> Vec<String> {
        self.layouts
            .panes(id)
            .into_iter()
            .filter_map(|pane| self.close_tab(pane))
            .collect()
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

    /// Points Query tab `id` at the `.sql` file it saves to; other tab kinds are left untouched.
    pub fn set_query_file(&mut self, id: TabId, path: PathBuf) {
        if let Some(TabState {
            kind: TabKind::Query { file, .. },
            ..
        }) = self.tabs.iter_mut().find(|t| t.id == id)
        {
            *file = Some(path);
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
            file: None,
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

    /// Shows `object`'s Table tab, opening one unless a plain (non-jump) one is already open in
    /// any layout (that pane is focused and its layout activated).
    pub fn open_object(&mut self, object: String) -> TabId {
        match self.plain_table_tab(&object) {
            Some(id) => {
                self.activate_tab(id);
                id
            }
            None => self.open_tab(TabKind::Table { object, jump: None }),
        }
    }

    /// Shows `object`'s Document tab (`DataModel::Document`). Reuses an open plain Document tab
    /// when `initial_filter` is `None`; opens a new tab when `initial_filter` is `Some`.
    pub fn open_document(&mut self, object: String, initial_filter: Option<String>) -> TabId {
        if initial_filter.is_none()
            && let Some(id) = self.plain_document_tab(&object)
        {
            self.activate_tab(id);
            return id;
        }
        self.open_tab(TabKind::Document {
            object,
            initial_filter,
        })
    }

    /// The open Document tab of `object` without an initial filter.
    fn plain_document_tab(&self, object: &str) -> Option<TabId> {
        self.tabs.iter().find_map(|t| match &t.kind {
            TabKind::Document {
                object: o,
                initial_filter: None,
            } if o == object => Some(t.id),
            _ => None,
        })
    }

    /// Shows the KeyValue tab of `pattern` (`DataModel::KeyValue`), opening one unless one is
    /// already open; its selected key stays.
    pub fn open_keyvalue(&mut self, pattern: String) -> TabId {
        let kind = TabKind::for_object(DataModel::KeyValue, pattern);
        let open = self.tabs.iter().find(|t| t.kind.shows(&kind)).map(|t| t.id);
        match open {
            Some(id) => {
                self.activate_tab(id);
                id
            }
            None => self.open_tab(kind),
        }
    }

    /// Stores the selected key of a KeyValue tab; other tab kinds are left untouched.
    pub fn set_selected_key(&mut self, id: TabId, key: Option<String>) {
        if let Some(TabState {
            kind: TabKind::KeyValue { selected_key, .. },
            ..
        }) = self.tabs.iter_mut().find(|t| t.id == id)
        {
            *selected_key = key;
        }
    }

    /// Opens `kind` for an agent (`manta open`, `manta query --open-tab`). With a live agent
    /// pane for `agent_session_id` it lands beside it: right of the agent, then stacked below
    /// the previous companion, up to [`Self::MAX_AGENT_COMPANIONS`]; further opens overflow into
    /// a background tab (see [`Self::agent_overflow_count`]). Otherwise (no session, or its
    /// pane is closed) it is a new background layout. It never changes the active layout or
    /// the focus, unless it is the worktree's first layout.
    pub fn open_tab_for_agent(&mut self, kind: TabKind, agent_session_id: Option<&str>) -> TabId {
        let agent = agent_session_id.and_then(|s| {
            self.tabs
                .iter()
                .find(|t| matches!(&t.kind, TabKind::Agent { agent_session_id: a } if a == s))
                .map(|t| (s, t.id))
        });
        let Some((session, agent)) = agent.filter(|(_, a)| self.layouts.layout_of(*a).is_some())
        else {
            let id = self.push_tab(kind);
            // The first layout becomes active regardless (see `Layouts::push`).
            self.layouts.push(id, false);
            return id;
        };
        let layout = self.layouts.layout_of(agent).expect("filtered above");
        let panes = self.layouts.panes(layout);
        let mut companions = self.agent_companions.remove(session).unwrap_or_default();
        companions.retain(|p| panes.contains(p));
        let id = self.push_tab(kind);
        match companions.last().copied() {
            None => {
                self.layouts.insert_beside(agent, id, SplitSide::Right);
            }
            Some(last) if companions.len() < Self::MAX_AGENT_COMPANIONS => {
                self.layouts.insert_beside(last, id, SplitSide::Down);
            }
            Some(_) => {
                let new = self.layouts.push(id, false);
                self.overflow_from.insert(new, layout);
                self.agent_companions.insert(session.into(), companions);
                return id;
            }
        }
        companions.push(id);
        self.agent_companions.insert(session.into(), companions);
        id
    }

    pub const MAX_AGENT_COMPANIONS: usize = 3;

    /// How many agent opens overflowed into background tabs from `layout` (the "+N" hint).
    pub fn agent_overflow_count(&self, layout: LayoutId) -> usize {
        self.overflow_from
            .iter()
            .filter(|(from, to)| **to == layout && self.layouts.get(**from).is_some())
            .count()
    }

    /// `manta open` of `object` in the tab for `model`: an open plain pane of it in the agent's
    /// own layout is returned unchanged (nothing moves or takes focus); otherwise opens like
    /// [`Self::open_tab_for_agent`]. Without a live agent pane any open plain tab counts.
    pub fn open_object_for_agent(
        &mut self,
        object: String,
        model: DataModel,
        agent_session_id: Option<&str>,
    ) -> TabId {
        let kind = TabKind::for_object(model, object);
        let agent_layout = agent_session_id
            .and_then(|s| {
                self.tabs
                    .iter()
                    .find(|t| matches!(&t.kind, TabKind::Agent { agent_session_id: a } if a == s))
            })
            .and_then(|t| self.layouts.layout_of(t.id));
        let existing = match agent_layout {
            Some(l) => self
                .layouts
                .panes(l)
                .into_iter()
                .find(|p| self.tabs.iter().any(|t| t.id == *p && t.kind.shows(&kind))),
            None => self.tabs.iter().find(|t| t.kind.shows(&kind)).map(|t| t.id),
        };
        match existing {
            Some(id) => id,
            None => self.open_tab_for_agent(kind, agent_session_id),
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

    /// Opens a New Table tab (in Create mode) as a new layout, optionally pre-selecting `schema`.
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
    /// exact `TabId` and its place in its layout. Returns `false` when `tab` is missing or not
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
                TabKind::Document { object, .. } if object == old => {
                    *object = new.to_string();
                    t.title = t.kind.default_title();
                    updated.push(t.id);
                }
                _ => {}
            }
        }
        updated
    }

    /// Closes all `Table`, `Schema`, and `Document` tabs referencing `object`, returning the closed tab ids.
    pub fn close_object_tabs(&mut self, object: &str) -> Vec<TabId> {
        let ids: Vec<TabId> = self
            .tabs
            .iter()
            .filter_map(|t| match &t.kind {
                TabKind::Table { object: o, .. }
                | TabKind::Schema { object: o }
                | TabKind::Document { object: o, .. }
                    if o == object =>
                {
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
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum RightDockTab {
    #[default]
    Inspector,
    Approvals,
    History,
}

impl RightDockTab {
    pub const ALL: [RightDockTab; 3] = [Self::Inspector, Self::Approvals, Self::History];

    /// Stable key stored in `ui.json`.
    pub fn key(self) -> &'static str {
        match self {
            Self::Inspector => "inspector",
            Self::Approvals => "approvals",
            Self::History => "history",
        }
    }

    pub fn from_key(s: &str) -> Option<Self> {
        // The Database tab moved into the sidebar tree and the Usage tab into the status-bar
        // popover; old prefs open the Inspector.
        if s == "database" || s == "usage" {
            return Some(Self::Inspector);
        }
        Self::ALL.into_iter().find(|t| t.key() == s)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Inspector => tr("Inspector"),
            Self::Approvals => tr("Approvals"),
            Self::History => tr("History"),
        }
    }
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

    pub fn close(&mut self) {
        self.open = false;
    }
}

/// Saved form of [`WorkspaceState`]: every worktree's tabs and layouts, no live state.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SavedWorkspace {
    pub version: u32,
    #[serde(default)]
    pub last_database_for_connection: HashMap<String, String>,
    pub worktrees: Vec<SavedWorktree>,
}

impl Default for SavedWorkspace {
    fn default() -> Self {
        Self {
            version: 1,
            last_database_for_connection: HashMap::new(),
            worktrees: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SavedWorktree {
    pub key: WorktreeKey,
    pub tabs: Vec<SavedTab>,
    pub layouts: Layouts,
    /// Restore raises it past every saved tab id.
    #[serde(default)]
    pub next_tab_id: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SavedTab {
    pub id: TabId,
    pub title: String,
    pub kind: SavedTabKind,
}

/// Adjacent tagging: a newtype over `TabKind` (which has unit variants) cannot be internally
/// tagged.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "data", rename_all = "snake_case")]
pub enum SavedTabKind {
    /// Every kind except Agent, Cli, Result and NewTable.
    Plain(TabKind),
    Agent(AgentSessionRecord),
    Cli {
        label: String,
    },
}

/// How a restored tab starts again once the user opens it.
#[derive(Debug, Clone, PartialEq)]
pub enum Wake {
    Agent(AgentSessionRecord),
    Cli,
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

    /// Drops every worktree's pending placement.
    pub fn clear_placements(&mut self) {
        for wt in self.worktrees.values_mut() {
            wt.pending_placement = None;
        }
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
    /// Table, Document or KeyValue tab (`model_of` gives a connection id's data model),
    /// `manta query --open-tab` opens a Result tab, and audit lines extend the session history.
    /// The active worktree does not change.
    pub fn apply_ui_event(&mut self, event: UiEvent, model_of: impl Fn(&str) -> DataModel) {
        match event {
            UiEvent::OpenObjectTab {
                worktree,
                object,
                agent_session_id,
            } => {
                let model = model_of(&worktree.connection_id);
                self.worktree_mut(&worktree).open_object_for_agent(
                    object,
                    model,
                    agent_session_id.as_deref(),
                );
            }
            UiEvent::OpenQueryResultTab {
                worktree,
                title,
                result,
                agent_session_id,
            } => {
                let wt = self.worktree_mut(&worktree);
                let id =
                    wt.open_tab_for_agent(TabKind::Result { title }, agent_session_id.as_deref());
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
            // The shell applies it to the agent tab's tracker (trackers live on `AgentTab`).
            UiEvent::AgentStatus { .. } | UiEvent::Launch { .. } => {}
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

    /// Every card across worktrees: the active worktree's first, then the others sorted by
    /// `(connection_id, database)`.
    pub fn ordered_cards(&self) -> Vec<&ApprovalRecord> {
        let active = self.active_worktree.as_ref();
        let mut out: Vec<&ApprovalRecord> = active
            .and_then(|k| self.worktrees.get(k))
            .map(|wt| wt.cards().collect())
            .unwrap_or_default();
        let mut others: Vec<_> = self
            .worktrees
            .iter()
            .filter(|(k, _)| Some(*k) != active)
            .collect();
        others.sort_by(|(a, _), (b, _)| {
            (&a.connection_id, &a.database).cmp(&(&b.connection_id, &b.database))
        });
        out.extend(others.into_iter().flat_map(|(_, wt)| wt.cards()));
        out
    }

    /// Position of a `Pending` approval among [`Self::ordered_cards`], for scrolling to it.
    pub fn review_target_index(&self, approval_id: &str) -> Option<usize> {
        self.ordered_cards()
            .iter()
            .position(|r| r.request.id == approval_id && r.state == ApprovalState::Pending)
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

    /// Approvals of agent `session_id` still waiting for a decision, in any worktree (a
    /// cross-connection approval lives in its target's worktree).
    pub fn session_pending_count(&self, session_id: &str) -> usize {
        self.worktrees
            .values()
            .flat_map(|wt| &wt.pending_approvals)
            .filter(|r| {
                r.request.agent_session_id == session_id && r.state == ApprovalState::Pending
            })
            .count()
    }

    /// The newest finished card of agent `session_id` in any worktree, with that worktree.
    pub fn latest_finished_for_session(
        &self,
        session_id: &str,
    ) -> Option<(&WorktreeKey, &FinishedCard)> {
        self.worktrees
            .iter()
            .flat_map(|(k, wt)| wt.finished_cards.iter().map(move |c| (k, c)))
            .filter(|(_, c)| c.record.request.agent_session_id == session_id)
            .max_by_key(|(_, c)| c.finished_at_ms)
    }

    /// The ⚠ count of a worktree: its pending approvals, unless it is active (the status bar's
    /// approvals count and the Agents section already show them).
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

/// Risk profile of a pending write approval, shared by the docked sheet, right-dock cards,
/// and off-tab floating toast.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovalRisk {
    pub high_risk: bool,
    pub is_prod: bool,
    pub destructive: bool,
    pub verb: String,
}

impl ApprovalRisk {
    pub fn title(&self) -> &'static str {
        match (self.is_prod, self.destructive) {
            (true, true) => tr("Destructive write on Production"),
            (true, false) => tr("Write approval on Production"),
            (false, true) => tr("Destructive write approval"),
            (false, false) => tr("Approval required"),
        }
    }

    pub fn approve_label(&self) -> &'static str {
        if self.is_prod {
            tr("Approve & Run on PROD")
        } else {
            tr("Approve & Run")
        }
    }
}

/// Strips leading whitespace, `--` line comments, and `/* ... */` block comments.
fn strip_leading_sql_comments(mut s: &str) -> &str {
    loop {
        s = s.trim_start();
        if let Some(rest) = s.strip_prefix("--") {
            match rest.find('\n') {
                Some(nl) => s = &rest[nl + 1..],
                None => return "",
            }
        } else if let Some(rest) = s.strip_prefix("/*") {
            match rest.find("*/") {
                Some(end) => s = &rest[end + 2..],
                None => return "",
            }
        } else {
            return s;
        }
    }
}

/// Extracts the operation verb from a MongoDB shell call (`db.<coll>.<method>(...)` or `db.<method>(...)`).
fn mongo_verb(s: &str) -> Option<&'static str> {
    let rest = s.strip_prefix("db.")?;
    // Scan at paren depth 0 to find the final `.method(` or leading `method(`.
    let bytes = rest.as_bytes();
    let mut i = 0;
    let mut depth = 0usize;
    let mut in_quote: Option<u8> = None;
    let mut last_method: Option<&str> = None;
    let mut seg_start = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = in_quote {
            if b == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if b == q {
                in_quote = None;
            }
            i += 1;
            continue;
        }
        match b {
            b'\'' | b'"' => in_quote = Some(b),
            b'(' => {
                if depth == 0 {
                    let candidate = rest[seg_start..i].trim();
                    if !candidate.is_empty() && candidate.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_') {
                        last_method = Some(candidate);
                    }
                }
                depth += 1;
            }
            b')' => depth = depth.saturating_sub(1),
            b'.' if depth == 0 => seg_start = i + 1,
            b';' if depth == 0 => break,
            _ => {}
        }
        i += 1;
    }
    let method = last_method?.to_ascii_lowercase();
    match method.as_str() {
        "deleteone" | "deletemany" | "findoneanddelete" | "remove" => Some("DELETE"),
        "drop" | "dropdatabase" | "dropindex" | "dropindexes" => Some("DROP"),
        m if m.starts_with("insert") => Some("INSERT"),
        m if m.starts_with("update")
            || m.starts_with("replace")
            || m == "findoneandupdate"
            || m == "findoneandreplace" =>
        {
            Some("UPDATE")
        }
        _ => None,
    }
}

/// Scans a `WITH ...` CTE statement for its DML verb, checking both the outer query (`depth == 0`)
/// and writable CTE bodies (`depth == 1`). Any `DELETE` anywhere in the CTE wins so destructive
/// data-modifying CTEs (`WITH d AS (DELETE ... RETURNING *) SELECT ...`) stay high-risk.
fn cte_main_verb(s: &str) -> Option<&'static str> {
    let bytes = s.as_bytes();
    let mut i = 0;
    let mut depth = 0usize;
    let mut outer_dml: Option<&'static str> = None;
    let mut nested_dml: Option<&'static str> = None;
    while i < bytes.len() {
        match bytes[i] {
            b'-' if bytes.get(i + 1) == Some(&b'-') => {
                i += 2;
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
            }
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                i += 2;
                while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                    i += 1;
                }
                i = (i + 2).min(bytes.len());
            }
            q @ (b'\'' | b'"') => {
                i += 1;
                while i < bytes.len() {
                    if bytes[i] == q {
                        if bytes.get(i + 1) == Some(&q) {
                            i += 2;
                            continue;
                        }
                        i += 1;
                        break;
                    }
                    i += 1;
                }
            }
            b'(' => {
                depth += 1;
                i += 1;
            }
            b')' => {
                depth = depth.saturating_sub(1);
                i += 1;
            }
            b';' if depth == 0 => break,
            b if depth <= 1 && (b.is_ascii_alphabetic() || b == b'_') => {
                let start = i;
                while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                    i += 1;
                }
                let word = &s[start..i];
                let dml = if word.eq_ignore_ascii_case("DELETE") {
                    return Some("DELETE");
                } else if word.eq_ignore_ascii_case("UPDATE") {
                    Some("UPDATE")
                } else if word.eq_ignore_ascii_case("INSERT") {
                    Some("INSERT")
                } else if word.eq_ignore_ascii_case("MERGE") {
                    Some("MERGE")
                } else if word.eq_ignore_ascii_case("REPLACE") {
                    Some("REPLACE")
                } else {
                    None
                };
                if let Some(verb) = dml {
                    if depth == 0 && outer_dml.is_none() {
                        outer_dml = Some(verb);
                    } else if depth == 1 && nested_dml.is_none() {
                        nested_dml = Some(verb);
                    }
                }
            }
            _ => i += 1,
        }
    }
    outer_dml.or(nested_dml)
}

fn extract_approval_verb(request: &ApprovalRequest) -> String {
    let stripped = strip_leading_sql_comments(&request.statement);
    if let Some(verb) = mongo_verb(stripped) {
        return verb.to_string();
    }
    let token_end = stripped
        .bytes()
        .take_while(|b| b.is_ascii_alphanumeric() || *b == b'_')
        .count();
    if token_end > 0 {
        let first = stripped[..token_end].to_ascii_uppercase();
        if first == "WITH" {
            if let Some(verb) = cte_main_verb(&stripped[token_end..]) {
                return verb.to_string();
            }
        }
        if matches!(
            first.as_str(),
            "INSERT"
                | "UPDATE"
                | "DELETE"
                | "MERGE"
                | "REPLACE"
                | "CREATE"
                | "ALTER"
                | "DROP"
                | "TRUNCATE"
                | "GRANT"
                | "REVOKE"
                | "SET"
                | "HSET"
                | "MSET"
                | "RPUSH"
                | "LPUSH"
                | "SADD"
                | "ZADD"
                | "INCR"
                | "DECR"
                | "EXPIRE"
                | "RENAME"
                | "DEL"
                | "UNLINK"
                | "FLUSHDB"
                | "FLUSHALL"
                | "UPSERT"
                | "CALL"
                | "EXEC"
                | "EXECUTE"
                | "COPY"
                | "VACUUM"
                | "REINDEX"
                | "COMMENT"
        ) {
            return first;
        }
    }
    statement_kind_label(request.statement_kind).to_ascii_uppercase()
}

/// Classifies an approval's risk level and display verb from its statement, kind, and environment.
pub fn classify_approval_risk(request: &ApprovalRequest, env_tag: EnvTag) -> ApprovalRisk {
    let verb = extract_approval_verb(request);
    let destructive = request.statement_kind == StatementKind::Ddl
        || matches!(
            verb.as_str(),
            "DELETE" | "DROP" | "TRUNCATE" | "DEL" | "UNLINK" | "FLUSHDB" | "FLUSHALL"
        );
    let is_prod = env_tag == EnvTag::Prod;
    ApprovalRisk {
        high_risk: is_prod || destructive,
        is_prod,
        destructive,
        verb,
    }
}

/// The card's single priority status line: agent wait countdown while an agent is actively
/// waiting, paused + expiry countdown otherwise, or its terminal outcome.
pub fn card_status(record: &ApprovalRecord, now_ms: u64) -> String {
    match &record.state {
        ApprovalState::Pending if record.active_waiters > 0 => {
            let since = record
                .waiting_since_ms
                .unwrap_or(record.request.created_at_ms);
            let waited = now_ms.saturating_sub(since) / 1000;
            trf!("Agent waiting · {secs}s", secs = u64::from(record.request.wait_secs).saturating_sub(waited))
        }
        ApprovalState::Pending => trf!("Agent paused · {expiry}", expiry = expiry_text(record, now_ms)),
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

/// What the Approvals panel says when it holds no card.
pub const APPROVALS_EMPTY_TEXT: &str = mark("No approvals waiting");

/// One-line summary of an approval for the strip: the statement's first non-empty line
/// (whitespace collapsed, at most 72 chars), plus the preview's row count when present.
pub fn approval_strip_text(request: &ApprovalRequest) -> String {
    let line = request
        .statement
        .lines()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("");
    let line = line.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out = if line.chars().count() > 72 {
        let mut t: String = line.chars().take(71).collect();
        t.push('…');
        t
    } else {
        line
    };
    if let Some(p) = &request.preview {
        let rows = match p.result.rows.len() {
            1 => tr("1 row").to_string(),
            n => trf!("{n} rows", n = n),
        };
        out.push_str(&format!(" · {rows}"));
    }
    out
}

/// Pure UI state for docked approval sheets (per-session pager & collapse) and off-tab toast
/// dismissals.
#[derive(Debug, Default, Clone)]
pub struct ApprovalSheetUiState {
    collapsed_sessions: HashSet<String>,
    selected_by_session: HashMap<String, String>,
    dismissed_toast_ids: HashSet<String>,
}

impl ApprovalSheetUiState {
    /// Automatically expands a session's docked sheet whenever a new pending approval arrives.
    pub fn on_new_pending(&mut self, session_id: &str) {
        self.collapsed_sessions.remove(session_id);
    }

    pub fn is_collapsed(&self, session_id: &str) -> bool {
        self.collapsed_sessions.contains(session_id)
    }

    pub fn set_collapsed(&mut self, session_id: &str, collapsed: bool) {
        if collapsed {
            self.collapsed_sessions.insert(session_id.to_string());
        } else {
            self.collapsed_sessions.remove(session_id);
        }
    }

    pub fn toggle_collapsed(&mut self, session_id: &str) {
        if !self.collapsed_sessions.remove(session_id) {
            self.collapsed_sessions.insert(session_id.to_string());
        }
    }

    /// Expands `session_id`'s docked sheet and selects `approval_id` in its pager.
    pub fn select_approval(&mut self, session_id: &str, approval_id: String) {
        self.collapsed_sessions.remove(session_id);
        self.selected_by_session
            .insert(session_id.to_string(), approval_id);
    }

    /// The currently active (Pending or Executing) approval for `session_id`, with its 0-based
    /// index and total active count. Falls back to index 0 if the saved selection disappeared.
    pub fn active_for_session<'a>(
        &self,
        session_id: &str,
        records: &'a [&'a ApprovalRecord],
    ) -> Option<(&'a ApprovalRecord, usize, usize)> {
        let active: Vec<&'a ApprovalRecord> = records
            .iter()
            .copied()
            .filter(|r| {
                r.request.agent_session_id == session_id
                    && matches!(
                        r.state,
                        ApprovalState::Pending | ApprovalState::Executing { .. }
                    )
            })
            .collect();
        if active.is_empty() {
            return None;
        }
        let idx = self
            .selected_by_session
            .get(session_id)
            .and_then(|id| active.iter().position(|r| r.request.id == *id))
            .unwrap_or(0);
        Some((active[idx], idx, active.len()))
    }

    /// Steps `session_id`'s pager by `delta` (wrapping around).
    pub fn step_session(&mut self, session_id: &str, records: &[&ApprovalRecord], delta: isize) {
        let active: Vec<&ApprovalRecord> = records
            .iter()
            .copied()
            .filter(|r| {
                r.request.agent_session_id == session_id
                    && matches!(
                        r.state,
                        ApprovalState::Pending | ApprovalState::Executing { .. }
                    )
            })
            .collect();
        if active.len() <= 1 {
            return;
        }
        let cur = self
            .selected_by_session
            .get(session_id)
            .and_then(|id| active.iter().position(|r| r.request.id == *id))
            .unwrap_or(0);
        let next = (cur as isize + delta).rem_euclid(active.len() as isize) as usize;
        self.selected_by_session
            .insert(session_id.to_string(), active[next].request.id.clone());
    }

    /// Records the currently shown off-screen approval IDs as dismissed from the floating toast.
    pub fn dismiss_toast(&mut self, pending_ids: impl IntoIterator<Item = String>) {
        self.dismissed_toast_ids.extend(pending_ids);
    }

    /// Drops state for approvals and sessions that are no longer live.
    pub fn prune(&mut self, live_approval_ids: &HashSet<&str>, live_sessions: &HashSet<&str>) {
        self.collapsed_sessions
            .retain(|s| live_sessions.contains(s.as_str()));
        self.selected_by_session.retain(|s, id| {
            live_sessions.contains(s.as_str()) && live_approval_ids.contains(id.as_str())
        });
        self.dismissed_toast_ids
            .retain(|id| live_approval_ids.contains(id.as_str()));
    }
}

/// Summary of off-screen (other-tab / external-MCP) pending approvals for the floating toast.
pub struct OffScreenToastSummary<'a> {
    pub primary: &'a ApprovalRecord,
    pub extra_count: usize,
    pub any_high_risk: bool,
    pub all_ids: Vec<String>,
}

/// Exact `Entity<ApprovalCard>` IDs painted inside expanded docked sheets (at most one per
/// docked session).
pub fn active_docked_card_ids(
    ordered: &[&ApprovalRecord],
    docked_sessions: &HashSet<String>,
    ui: &ApprovalSheetUiState,
) -> HashSet<String> {
    let mut ids = HashSet::new();
    for session_id in docked_sessions {
        if ui.is_collapsed(session_id) {
            continue;
        }
        if let Some((active, _, _)) = ui.active_for_session(session_id, ordered) {
            ids.insert(active.request.id.clone());
        }
    }
    ids
}

/// Whether `session_id` is currently docked on screen (visible agent pane or peek overlay).
pub fn is_docked_session(session_id: &str, docked_sessions: &HashSet<String>) -> bool {
    docked_sessions.contains(session_id)
}

/// Selects the floating workspace toast payload when at least one undismissed off-screen
/// pending approval exists and `RightDock::Approvals` is not open.
pub fn select_offscreen_toast<'a, F>(
    ordered: &'a [&'a ApprovalRecord],
    docked_sessions: &HashSet<String>,
    right_dock_approvals_open: bool,
    ui: &ApprovalSheetUiState,
    env_of: F,
) -> Option<OffScreenToastSummary<'a>>
where
    F: Fn(&str) -> EnvTag,
{
    if right_dock_approvals_open {
        return None;
    }
    let offscreen: Vec<&'a ApprovalRecord> = ordered
        .iter()
        .copied()
        .filter(|r| {
            r.state == ApprovalState::Pending
                && !is_docked_session(&r.request.agent_session_id, docked_sessions)
        })
        .collect();
    let primary = offscreen
        .iter()
        .copied()
        .find(|r| !ui.dismissed_toast_ids.contains(&r.request.id))?;
    let any_high_risk = offscreen.iter().any(|r| {
        classify_approval_risk(&r.request, env_of(&r.request.worktree.connection_id)).high_risk
    });
    let all_ids = offscreen.iter().map(|r| r.request.id.clone()).collect();
    Some(OffScreenToastSummary {
        primary,
        extra_count: offscreen.len() - 1,
        any_high_risk,
        all_ids,
    })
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

/// Shortest a docked approval sheet's read-only SQL block gets (fits a 1-line query).
pub const DOCKED_SQL_MIN_H: f32 = 36.;
/// Tallest a docked approval sheet's read-only SQL block grows before scrolling internally.
pub const DOCKED_SQL_MAX_H: f32 = 120.;
const DOCKED_SQL_TEXT_W: f32 = 540.;
const DOCKED_SQL_PAD_Y: f32 = 12.;

/// Height of a docked approval sheet's read-only SQL block at `mono_font_size`.
pub fn docked_sql_height(sql: &str, mono_font_size: f32) -> f32 {
    let cols = ((DOCKED_SQL_TEXT_W / (mono_font_size * MONO_ADVANCE)) as usize).max(1);
    let rows: usize = sql
        .lines()
        .map(|line| line.chars().count().div_ceil(cols).max(1))
        .sum();
    let line_h = mono_font_size * EDITOR_LINE_HEIGHT;
    (rows.max(1) as f32 * line_h + DOCKED_SQL_PAD_Y).clamp(DOCKED_SQL_MIN_H, DOCKED_SQL_MAX_H)
}

/// Tallest a docked approval sheet's preview grid grows before scrolling internally.
pub const DOCKED_PREVIEW_MAX_H: f32 = 140.;
/// The compact grid's always-drawn horizontal scrollbar row (16px) plus the box's 1px borders.
const DOCKED_PREVIEW_SCROLLBAR_H: f32 = 18.;

/// Height of a docked approval sheet's preview grid that fits `rows` rows (at least one).
pub fn docked_preview_height(rows: usize, header_h: f32, row_h: f32) -> f32 {
    (header_h + rows.max(1) as f32 * row_h + DOCKED_PREVIEW_SCROLLBAR_H).min(DOCKED_PREVIEW_MAX_H)
}

/// Label over a docked approval sheet's preview grid; `truncated` marks a capped preview.
pub fn docked_preview_label(rows: usize, truncated: bool) -> String {
    if rows == 1 && !truncated {
        return tr("Preview · 1 row").to_string();
    }
    let plus = if truncated { "+" } else { "" };
    trf!("Preview · {n} rows", n = format!("{rows}{plus}"))
}

/// Maximum height of a docked approval sheet inside a pane of `pane_height_px`: takes at most
/// 55% of the pane so the terminal above stays usable and footer buttons never clip, capped at
/// 300px and floored at 140px.
pub fn docked_sheet_max_height(pane_height_px: f32) -> f32 {
    (pane_height_px * 0.55).clamp(140.0, 300.0)
}

/// Time left before a pending card expires, e.g. `Expires in 29:41`.
pub fn expiry_text(record: &ApprovalRecord, now_ms: u64) -> String {
    let secs = record.expires_at_ms.saturating_sub(now_ms).div_ceil(1000);
    trf!("Expires in {time}", time = format!("{}:{:02}", secs / 60, secs % 60))
}

/// Short outcome of an approval, for finished cards and the session history.
pub fn outcome_text(state: &ApprovalState) -> String {
    match state {
        ApprovalState::Pending => tr("Awaiting approval").into(),
        ApprovalState::Executing { .. } => tr("Running…").into(),
        ApprovalState::Executed { result } => {
            match result.rows_affected {
                1 => tr("✓ 1 row affected").to_string(),
                n => trf!("✓ {n} rows affected", n = n),
            }
        }
        ApprovalState::Failed { error } => format!("✗ {error}"),
        ApprovalState::Rejected { note: Some(note) } => trf!("Rejected: {note}", note = note),
        ApprovalState::Rejected { note: None } => tr("Rejected").into(),
        ApprovalState::Expired => tr("Expired").into(),
        ApprovalState::Cancelled => tr("Cancelled").into(),
    }
}

/// Human name of a statement kind.
pub fn statement_kind_label(kind: StatementKind) -> &'static str {
    match kind {
        StatementKind::Read => tr("read"),
        StatementKind::Write => tr("write"),
        StatementKind::Ddl => "DDL",
        StatementKind::SessionSwitch => tr("session switch"),
        StatementKind::Unknown => tr("unrecognized statement"),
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
                unset_columns: Vec::new(),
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
    /// reference (`schema.table` on schema-namespaced engines). Display only: never executed.
    pub fn preview_sql(&self, engine: EngineKind, table: &str) -> Vec<String> {
        self.edits
            .iter()
            .map(|edit| {
                let sql = match crate::grid::split_object_ref(engine, table) {
                    (Some(schema), name) => build_edit_sql_in(engine, Some(schema), name, edit),
                    (None, _) => build_edit_sql(engine, table, edit),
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

impl WorkspaceState {
    /// Saved form of every worktree. `agent_record(key, tab, session_id)` gives a live agent
    /// tab's record; `None` drops the tab (exited or unknown). Tabs still asleep in `asleep`
    /// keep their record. Result and New Table tabs are dropped, closing panes as a user would.
    pub fn capture(
        &self,
        agent_record: impl Fn(&WorktreeKey, TabId, &str) -> Option<AgentSessionRecord>,
        asleep: &HashMap<(WorktreeKey, TabId), Wake>,
    ) -> SavedWorkspace {
        let mut keys: Vec<_> = self.worktrees.keys().collect();
        keys.sort_by_key(|k| (&k.connection_id, &k.database));
        let worktrees = keys
            .into_iter()
            .map(|key| {
                let mut wt = self.worktrees[key].clone();
                let mut saved = Vec::new();
                for tab in wt.tabs.clone() {
                    let kind = match &tab.kind {
                        TabKind::Result { .. } | TabKind::NewTable { .. } => None,
                        TabKind::Cli { label } => Some(SavedTabKind::Cli {
                            label: label.clone(),
                        }),
                        TabKind::Agent { agent_session_id } => {
                            match asleep.get(&(key.clone(), tab.id)) {
                                Some(Wake::Agent(rec)) => Some(rec.clone()),
                                _ => agent_record(key, tab.id, agent_session_id),
                            }
                            .map(SavedTabKind::Agent)
                        }
                        other => Some(SavedTabKind::Plain(other.clone())),
                    };
                    match kind {
                        Some(kind) => saved.push(SavedTab {
                            id: tab.id,
                            title: tab.title,
                            kind,
                        }),
                        None => {
                            wt.close_tab(tab.id);
                        }
                    }
                }
                SavedWorktree {
                    key: key.clone(),
                    tabs: saved,
                    layouts: wt.layouts,
                    next_tab_id: wt.next_tab_id,
                }
            })
            .collect();
        SavedWorkspace {
            version: 1,
            last_database_for_connection: self.last_database_for_connection.clone(),
            worktrees,
        }
    }

    /// Rebuilds the workspace without selecting a worktree. Agent tabs get a placeholder
    /// session id (uuid v4); each Agent and Cli tab gets a [`Wake`].
    pub fn restore(saved: SavedWorkspace) -> (WorkspaceState, HashMap<(WorktreeKey, TabId), Wake>) {
        let mut ws = WorkspaceState {
            last_database_for_connection: saved.last_database_for_connection,
            ..Default::default()
        };
        let mut wakes = HashMap::new();
        for sw in saved.worktrees {
            let mut wt = WorktreeState {
                layouts: sw.layouts,
                next_tab_id: sw.next_tab_id,
                ..Default::default()
            };
            let mut seen = HashSet::new();
            for tab in sw.tabs {
                if !seen.insert(tab.id) {
                    continue;
                }
                let kind = match tab.kind {
                    SavedTabKind::Plain(
                        TabKind::Agent { .. }
                        | TabKind::Cli { .. }
                        | TabKind::Result { .. }
                        | TabKind::NewTable { .. },
                    ) => continue,
                    SavedTabKind::Plain(mut kind) => {
                        // A `.sql` file gone since the save: keep the draft, drop the link.
                        if let TabKind::Query { file, .. } = &mut kind {
                            file.take_if(|p| !p.is_file());
                        }
                        kind
                    }
                    SavedTabKind::Cli { label } => {
                        wakes.insert((sw.key.clone(), tab.id), Wake::Cli);
                        TabKind::Cli { label }
                    }
                    SavedTabKind::Agent(rec) => {
                        let id = uuid::Uuid::new_v4().to_string();
                        wt.live_agents.push(id.clone());
                        wakes.insert((sw.key.clone(), tab.id), Wake::Agent(rec));
                        TabKind::Agent {
                            agent_session_id: id,
                        }
                    }
                };
                wt.tabs.push(TabState {
                    id: tab.id,
                    kind,
                    title: tab.title,
                });
            }
            wt.next_tab_id = wt
                .next_tab_id
                .max(seen.iter().map(|t| t.0).max().unwrap_or(0));
            let ids: HashSet<_> = wt.tabs.iter().map(|t| t.id).collect();
            if !wt.layouts.is_consistent(&ids) {
                // A hand-edited or corrupt file: one layout per tab keeps every draft.
                wt.layouts = Layouts::default();
                for tab in &wt.tabs {
                    wt.layouts.push(tab.id, false);
                }
            }
            ws.worktrees.insert(sw.key, wt);
        }
        (ws, wakes)
    }

    /// Turns the Table tabs of key-value connections (`is_kv` by connection id) into KeyValue
    /// tabs in place: ids, layouts and the active tab stay, a jump filter goes.
    pub fn migrate_keyvalue_tabs(&mut self, is_kv: impl Fn(&str) -> bool) {
        for (key, wt) in &mut self.worktrees {
            if !is_kv(&key.connection_id) {
                continue;
            }
            for tab in &mut wt.tabs {
                if let TabKind::Table { object, .. } = &mut tab.kind {
                    let pattern = std::mem::take(object);
                    tab.kind = TabKind::for_object(DataModel::KeyValue, pattern);
                    tab.title = tab.kind.default_title();
                }
            }
        }
    }

    /// Drops worktrees whose connection id is not in `keep`; returns their keys.
    pub fn retain_connections(&mut self, keep: &HashSet<String>) -> Vec<WorktreeKey> {
        let dropped: Vec<_> = self
            .worktrees
            .keys()
            .filter(|k| !keep.contains(&k.connection_id))
            .cloned()
            .collect();
        for k in &dropped {
            self.worktrees.remove(k);
        }
        dropped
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
        assert_eq!(wt.active_tab(), Some(t2));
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
        assert_eq!(wt.active_tab(), Some(plain_id));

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

    fn rec() -> AgentSessionRecord {
        AgentSessionRecord {
            agent: manta_core::agent::AgentId::AdHocCustom,
            custom_command: Some(vec!["sh".into()]),
            account: None,
            provider_session: None,
            cwd: "/tmp".into(),
        }
    }

    fn key(c: &str) -> WorktreeKey {
        WorktreeKey::new(c, "db")
    }

    fn no_agents(_: &WorktreeKey, _: TabId, _: &str) -> Option<AgentSessionRecord> {
        None
    }

    fn query(draft: &str, saved: Option<&str>) -> TabKind {
        TabKind::Query {
            draft: draft.into(),
            saved: saved.map(Into::into),
            file: None,
        }
    }

    fn workspace_with(k: &WorktreeKey, f: impl FnOnce(&mut WorktreeState)) -> WorkspaceState {
        let mut ws = WorkspaceState::default();
        f(ws.worktree_mut(k));
        ws
    }

    fn round_trip(ws: &WorkspaceState) -> (WorkspaceState, HashMap<(WorktreeKey, TabId), Wake>) {
        let saved = ws.capture(no_agents, &HashMap::new());
        let json = serde_json::to_string(&saved).unwrap();
        WorkspaceState::restore(serde_json::from_str(&json).unwrap())
    }

    #[test]
    fn capture_restore_round_trip() {
        let k = key("c1");
        let ws = workspace_with(&k, |wt| {
            let t = wt.open_tab(TabKind::Table {
                object: "users".into(),
                jump: None,
            });
            let q = wt.open_tab(query("select 1", Some("q1")));
            let s = wt.open_tab(TabKind::Schema {
                object: "users".into(),
            });
            wt.open_tab_beside(t, TabKind::ServerDashboard, SplitSide::Right);
            assert!(wt.split_tab(s, q, SplitSide::Down));
            let l = wt.layouts().active().unwrap();
            wt.rename_layout(l, Some("work".into()));
        });
        let (back, _) = round_trip(&ws);
        let (a, b) = (ws.worktree(&k).unwrap(), back.worktree(&k).unwrap());
        assert_eq!(a.tabs, b.tabs);
        assert_eq!(a.layouts(), b.layouts());
        assert_eq!(a.active_tab(), b.active_tab());
        assert_eq!(a.layouts().active(), b.layouts().active());
        assert!(a.layouts().tabs().iter().any(|l| l.name.is_some()));
    }

    #[test]
    fn round_trip_keeps_newest_layout() {
        let k = key("c1");
        let ws = workspace_with(&k, |wt| {
            wt.open_tab(query("select 1", None));
            let l = wt.layouts().active().unwrap();
            wt.rename_layout(l, Some("work".into()));
        });
        let (back, _) = round_trip(&ws);
        assert_eq!(
            ws.worktree(&k).unwrap().layouts(),
            back.worktree(&k).unwrap().layouts()
        );
    }

    #[test]
    fn capture_drops_result_and_new_table() {
        let k = key("c1");
        let mut dropped = vec![];
        let ws = workspace_with(&k, |wt| {
            wt.open_tab(TabKind::ServerDashboard);
            dropped.push(wt.open_tab(TabKind::Result { title: "r".into() }));
            dropped.push(wt.open_tab(TabKind::NewTable { schema: None }));
        });
        let (back, _) = round_trip(&ws);
        let wt = back.worktree(&k).unwrap();
        assert_eq!(wt.tabs.len(), 1);
        for id in dropped {
            assert!(wt.layouts().layout_of(id).is_none());
        }
        assert_eq!(wt.layouts().tabs().len(), 1);
    }

    #[test]
    fn capture_drops_exited_agent_tabs() {
        let k = key("c1");
        let (mut live, mut gone) = (None, None);
        let ws = workspace_with(&k, |wt| {
            live = Some(wt.open_tab(TabKind::Agent {
                agent_session_id: "live".into(),
            }));
            gone = Some(wt.open_tab(TabKind::Agent {
                agent_session_id: "gone".into(),
            }));
        });
        let saved = ws.capture(|_, _, s| (s == "live").then(rec), &HashMap::new());
        let tabs = &saved.worktrees[0].tabs;
        assert_eq!(tabs.len(), 1);
        assert_eq!(tabs[0].id, live.unwrap());
        assert_eq!(tabs[0].kind, SavedTabKind::Agent(rec()));
        assert_ne!(tabs[0].id, gone.unwrap());
    }

    #[test]
    fn set_agent_session_rebinds_tab() {
        let k = key("c1");
        let ws = workspace_with(&k, |wt| {
            wt.open_tab(query("select 1", None));
            wt.open_tab(TabKind::Agent {
                agent_session_id: "a".into(),
            });
        });
        let (mut back, _) =
            WorkspaceState::restore(ws.capture(|_, _, _| Some(rec()), &HashMap::new()));
        let wt = back.worktree_mut(&k);
        let (q, a) = (wt.tabs[0].id, wt.tabs[1].id);
        let layouts = wt.layouts().clone();
        assert!(wt.set_agent_session(a, "s2".into()));
        assert_eq!(wt.tabs[1].id, a);
        assert_eq!(
            wt.tabs[1].kind,
            TabKind::Agent {
                agent_session_id: "s2".into()
            }
        );
        assert_eq!(wt.live_agents, vec!["s2".to_string()]);
        assert_eq!(wt.layouts(), &layouts);
        assert!(!wt.set_agent_session(q, "s3".into()));
        assert!(!wt.set_agent_session(TabId(99), "s3".into()));
    }

    #[test]
    fn restore_creates_wakes() {
        let k = key("c1");
        let ws = workspace_with(&k, |wt| {
            wt.open_tab(TabKind::Agent {
                agent_session_id: "a".into(),
            });
            wt.open_tab(TabKind::Cli {
                label: "psql".into(),
            });
        });
        let saved = ws.capture(|_, _, _| Some(rec()), &HashMap::new());
        let (back, wakes) = WorkspaceState::restore(saved);
        let wt = back.worktree(&k).unwrap();
        let (a, c) = (wt.tabs[0].id, wt.tabs[1].id);
        let TabKind::Agent { agent_session_id } = &wt.tabs[0].kind else {
            panic!("not agent")
        };
        assert!(uuid::Uuid::parse_str(agent_session_id).is_ok());
        assert_eq!(wt.live_agents, vec![agent_session_id.clone()]);
        assert_eq!(
            wt.tabs[1].kind,
            TabKind::Cli {
                label: "psql".into()
            }
        );
        assert_eq!(wakes.get(&(k.clone(), a)), Some(&Wake::Agent(rec())));
        assert_eq!(wakes.get(&(k, c)), Some(&Wake::Cli));
    }

    #[test]
    fn capture_keeps_asleep_tabs() {
        let k = key("c1");
        let ws = workspace_with(&k, |wt| {
            wt.open_tab(TabKind::Agent {
                agent_session_id: "a".into(),
            });
        });
        let (back, wakes) =
            WorkspaceState::restore(ws.capture(|_, _, _| Some(rec()), &HashMap::new()));
        let saved = back.capture(no_agents, &wakes);
        assert_eq!(saved.worktrees[0].tabs.len(), 1);
        assert_eq!(saved.worktrees[0].tabs[0].kind, SavedTabKind::Agent(rec()));
    }

    #[test]
    fn restore_keeps_draft_when_saved_query_missing() {
        let k = key("c1");
        let ws = workspace_with(&k, |wt| {
            wt.open_tab(query("select 1", Some("q1")));
        });
        let (mut back, _) = round_trip(&ws);
        let wt = back.worktree_mut(&k);
        wt.unlink_saved("q1");
        assert_eq!(wt.tabs[0].kind, query("select 1", None));
    }

    #[test]
    fn restore_keeps_sql_file_link_only_while_file_exists() {
        let t = tempfile::tempdir().unwrap();
        let (kept, gone) = (t.path().join("a.sql"), t.path().join("gone.sql"));
        std::fs::write(&kept, "select 1").unwrap();
        let file_query = |draft: &str, file: &PathBuf| TabKind::Query {
            draft: draft.into(),
            saved: None,
            file: Some(file.clone()),
        };
        let k = key("c1");
        let ws = workspace_with(&k, |wt| {
            wt.open_tab(file_query("select 1", &kept));
            let q = wt.open_tab(query("select 2", None));
            wt.set_query_file(q, gone.clone());
        });
        let (back, _) = round_trip(&ws);
        let tabs = &back.worktree(&k).unwrap().tabs;
        assert_eq!(tabs[0].kind, file_query("select 1", &kept));
        assert_eq!(tabs[1].kind, query("select 2", None));
    }

    #[test]
    fn retain_connections_drops_others() {
        let (a, b) = (key("a"), key("b"));
        let mut ws = workspace_with(&a, |wt| {
            wt.open_tab(TabKind::ServerDashboard);
        });
        ws.worktree_mut(&b);
        let dropped = ws.retain_connections(&HashSet::from(["a".to_string()]));
        assert_eq!(dropped, vec![b.clone()]);
        assert!(ws.worktree(&a).is_some());
        assert!(ws.worktree(&b).is_none());
    }

    #[test]
    fn selected_and_active_not_restored() {
        let k = key("c1");
        let mut ws = WorkspaceState::default();
        ws.select_worktree(k.clone());
        ws.worktree_mut(&k).open_tab(TabKind::ServerDashboard);
        let (back, _) = round_trip(&ws);
        assert_eq!(back.active_worktree_key(), None);
        assert_eq!(back.selected_connection(), None);
        assert_eq!(
            back.resolve_initial_worktree("c1", None, &["other".into(), "db".into()]),
            Some(k)
        );
    }

    #[test]
    fn restored_new_tab_ids_do_not_collide() {
        let k = key("c1");
        let ws = workspace_with(&k, |wt| {
            wt.open_tab(TabKind::ServerDashboard);
            let r = wt.open_tab(TabKind::Result { title: "r".into() });
            wt.open_tab(TabKind::CompareSync);
            wt.close_tab(r);
        });
        let max = ws
            .worktree(&k)
            .unwrap()
            .tabs
            .iter()
            .map(|t| t.id.0)
            .max()
            .unwrap();
        let (mut back, _) = round_trip(&ws);
        let id = back.worktree_mut(&k).open_tab(query("", None));
        assert!(id.0 > max);
    }

    fn bad_saved(
        next_tab_id: u64,
        tabs: Vec<(u64, SavedTabKind)>,
        layouts: serde_json::Value,
    ) -> SavedWorkspace {
        SavedWorkspace {
            version: 1,
            last_database_for_connection: HashMap::new(),
            worktrees: vec![SavedWorktree {
                key: key("c1"),
                tabs: tabs
                    .into_iter()
                    .map(|(id, kind)| SavedTab {
                        id: TabId(id),
                        title: "t".into(),
                        kind,
                    })
                    .collect(),
                layouts: serde_json::from_value(layouts).unwrap(),
                next_tab_id,
            }],
        }
    }

    fn layout_json(id: u64, root: serde_json::Value, focused: u64) -> serde_json::Value {
        serde_json::json!({"id": id, "root": root, "focused": focused, "name": null,
            "zoomed": null, "before": [], "settled": null})
    }

    fn plain(kind: TabKind) -> SavedTabKind {
        SavedTabKind::Plain(kind)
    }

    fn assert_every_tab_in_one_layout(wt: &WorktreeState) {
        let mut leaves: Vec<_> = wt
            .layouts()
            .tabs()
            .iter()
            .flat_map(|l| wt.layouts().panes(l.id))
            .collect();
        let mut tabs: Vec<_> = wt.tabs.iter().map(|t| t.id).collect();
        leaves.sort_by_key(|t| t.0);
        tabs.sort_by_key(|t| t.0);
        assert_eq!(leaves, tabs);
    }

    #[test]
    fn restore_repairs_single_child_split() {
        let layouts = serde_json::json!({"tabs": [layout_json(1,
            serde_json::json!({"Split": {"axis": "Horizontal", "sizes": [1.0],
                "children": [{"Leaf": 1}]}}), 1)],
            "active": 1, "next_id": 2});
        let saved = bad_saved(1, vec![(1, plain(query("select 1", None)))], layouts);
        let (mut ws, _) = WorkspaceState::restore(saved);
        let wt = ws.worktree_mut(&key("c1"));
        assert_eq!(wt.tabs[0].kind, query("select 1", None));
        wt.close_tab(TabId(1));
        assert!(wt.layouts().tabs().is_empty());
    }

    #[test]
    fn restore_repairs_dangling_leaf_and_orphan_tab() {
        let layouts = serde_json::json!({"tabs": [layout_json(1,
            serde_json::json!({"Split": {"axis": "Horizontal", "sizes": [0.5, 0.5],
                "children": [{"Leaf": 1}, {"Leaf": 9}]}}), 1)],
            "active": 1, "next_id": 2});
        let saved = bad_saved(
            2,
            vec![(1, plain(query("a", None))), (2, plain(query("b", None)))],
            layouts,
        );
        let (ws, _) = WorkspaceState::restore(saved);
        let wt = ws.worktree(&key("c1")).unwrap();
        assert_eq!(wt.tabs.len(), 2);
        assert_every_tab_in_one_layout(wt);
        assert_eq!(wt.active_tab(), Some(TabId(1)));
    }

    #[test]
    fn restore_bumps_next_tab_id() {
        let layouts = serde_json::json!({"tabs": [], "active": null, "next_id": 0});
        let saved = bad_saved(0, vec![(5, plain(TabKind::CompareSync))], layouts);
        let (mut ws, _) = WorkspaceState::restore(saved);
        let id = ws.worktree_mut(&key("c1")).open_tab(query("", None));
        assert!(id.0 > 5);
    }

    #[test]
    fn restore_drops_plain_live_kinds() {
        let layouts = serde_json::json!({"tabs": [], "active": null, "next_id": 0});
        let saved = bad_saved(
            4,
            vec![
                (1, plain(TabKind::Result { title: "r".into() })),
                (
                    2,
                    plain(TabKind::Agent {
                        agent_session_id: "x".into(),
                    }),
                ),
                (
                    3,
                    plain(TabKind::Cli {
                        label: "psql".into(),
                    }),
                ),
                (4, plain(query("keep", None))),
            ],
            layouts,
        );
        let (ws, wakes) = WorkspaceState::restore(saved);
        let wt = ws.worktree(&key("c1")).unwrap();
        assert_eq!(wt.tabs.len(), 1);
        assert_eq!(wt.tabs[0].kind, query("keep", None));
        assert!(wt.live_agents.is_empty() && wakes.is_empty());
        assert_every_tab_in_one_layout(wt);
    }

    #[test]
    fn staged_edit_preview_sql_qualifies_mssql_dbo_schema() {
        let mut set = StagedEdits::default();
        set.stage(
            vec![("id".into(), Value::Int(7))],
            "status",
            Value::Text("paid".into()),
        );
        let sql = set.preview_sql(EngineKind::MsSql, "dbo.orders");
        assert_eq!(sql.len(), 1);
        assert!(sql[0].contains("UPDATE [dbo].[orders]"), "{}", sql[0]);
    }

    #[test]
    fn document_tab_opens_dedupes_renames_closes_and_round_trips() {
        let k = key("mongo-1");
        let ws = workspace_with(&k, |wt| {
            let d1 = wt.open_document("orders".into(), None);
            assert_eq!(wt.open_document("orders".into(), None), d1);
            let d2 = wt.open_document("orders".into(), Some(r#"{"status":"open"}"#.into()));
            assert_ne!(d1, d2);
            assert_eq!(wt.tabs.len(), 2);
        });

        let (mut back, _) = round_trip(&ws);
        let wt = back.worktree_mut(&k);
        assert_eq!(wt.tabs.len(), 2);
        assert_eq!(
            wt.tabs[0].kind,
            TabKind::Document {
                object: "orders".into(),
                initial_filter: None,
            }
        );
        assert_eq!(
            wt.tabs[1].kind,
            TabKind::Document {
                object: "orders".into(),
                initial_filter: Some(r#"{"status":"open"}"#.into()),
            }
        );

        let renamed = wt.rename_object_tabs("orders", "orders_v2");
        assert_eq!(renamed.len(), 2);
        assert_eq!(wt.tabs[0].title, "orders_v2");

        let closed = wt.close_object_tabs("orders_v2");
        assert_eq!(closed.len(), 2);
        assert!(wt.tabs.is_empty());
    }
}
