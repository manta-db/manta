//! Pure-Rust workspace state: one [`WorktreeState`] per (connection, database) pair.
//!
//! No GPUI types live here so the model can be unit-tested. Switching worktrees only changes
//! which entry is active; nothing is dropped, so tabs, drafts, splits and live agent sessions
//! survive (Review Focus #5).
//!
//! Layout model: `tabs` is the worktree's tab strip; `split_root` lays out the panes and each
//! leaf is the tab a pane currently shows. Tabs not referenced by a leaf stay open but hidden.
//! Whenever a worktree has tabs, `active_tab` is one of the visible leaves.

use std::collections::HashMap;

use manta_core::approval::ApprovalRecord;
use manta_core::connection::{EngineKind, WorktreeKey};
use manta_core::driver::{CellEdit, Value};
use manta_drivers::sql_util::{build_edit_sql, build_edit_sql_in};

/// Identifier of a tab, unique within its worktree.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TabId(pub u64);

/// What a tab shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TabKind {
    Table { object: String },
    Query { draft: String },
    Schema { object: String },
    Agent { agent_session_id: String },
    Result { title: String },
}

impl TabKind {
    fn default_title(&self) -> String {
        match self {
            Self::Table { object } | Self::Schema { object } => object.clone(),
            Self::Query { .. } => "Query".into(),
            Self::Agent { .. } => "Agent".into(),
            Self::Result { title } => title.clone(),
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

/// Pane layout. A worktree without tabs has an empty root `Split` (no children); after any
/// change, non-root splits always have at least two children.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SplitNode {
    Leaf(TabId),
    Split {
        axis: SplitAxis,
        children: Vec<SplitNode>,
    },
}

impl Default for SplitNode {
    fn default() -> Self {
        Self::Split {
            axis: SplitAxis::Horizontal,
            children: Vec::new(),
        }
    }
}

impl SplitNode {
    /// Visible tabs in layout order.
    pub fn leaves(&self) -> Vec<TabId> {
        let mut out = Vec::new();
        self.collect_leaves(&mut out);
        out
    }

    fn collect_leaves(&self, out: &mut Vec<TabId>) {
        match self {
            Self::Leaf(id) => out.push(*id),
            Self::Split { children, .. } => children.iter().for_each(|c| c.collect_leaves(out)),
        }
    }

    fn is_empty(&self) -> bool {
        matches!(self, Self::Split { children, .. } if children.is_empty())
    }

    /// Replaces the leaf showing `old` with `new`. Returns false when `old` is not visible.
    fn replace_leaf(&mut self, old: TabId, new: TabId) -> bool {
        match self {
            Self::Leaf(id) if *id == old => {
                *id = new;
                true
            }
            Self::Leaf(_) => false,
            Self::Split { children, .. } => children.iter_mut().any(|c| c.replace_leaf(old, new)),
        }
    }

    /// Puts `new` next to (after) `target`. When `target`'s parent split already runs along
    /// `axis` the new leaf becomes a sibling; otherwise `target`'s leaf is replaced by a nested
    /// `Split { axis, [target, new] }`. Returns false when `target` is not visible.
    fn insert_after(&mut self, target: TabId, axis: SplitAxis, new: TabId) -> bool {
        match self {
            Self::Leaf(id) if *id == target => {
                *self = Self::Split {
                    axis,
                    children: vec![Self::Leaf(target), Self::Leaf(new)],
                };
                true
            }
            Self::Leaf(_) => false,
            Self::Split {
                axis: own_axis,
                children,
            } => {
                if *own_axis == axis
                    && let Some(i) = children.iter().position(|c| *c == Self::Leaf(target))
                {
                    children.insert(i + 1, Self::Leaf(new));
                    return true;
                }
                children
                    .iter_mut()
                    .any(|c| c.insert_after(target, axis, new))
            }
        }
    }

    /// Removes the leaf showing `id`, collapsing splits left with a single child.
    fn remove_leaf(&mut self, id: TabId) {
        let Self::Split { children, .. } = self else {
            if *self == Self::Leaf(id) {
                *self = Self::default();
            }
            return;
        };
        children.retain(|c| *c != Self::Leaf(id));
        for child in children.iter_mut() {
            child.remove_leaf(id);
        }
        children.retain(|c| !c.is_empty());
        match children.len() {
            0 => *self = Self::default(),
            1 => *self = children.pop().expect("one child"),
            _ => {}
        }
    }
}

/// Everything open for one database of one connection.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct WorktreeState {
    pub tabs: Vec<TabState>,
    pub split_root: SplitNode,
    pub active_tab: Option<TabId>,
    /// Agent sessions with an open tab in this worktree, in launch order, without duplicates.
    pub live_agents: Vec<String>,
    pub pending_approvals: Vec<ApprovalRecord>,
    next_tab_id: u64,
}

impl WorktreeState {
    /// Opens `kind` as the active tab, shown in the active pane (the previously shown tab stays
    /// open in the strip). In an empty worktree it becomes the single root pane.
    pub fn open_tab(&mut self, kind: TabKind) -> TabId {
        let id = self.push_tab(kind);
        let shown = self
            .active_tab
            .is_some_and(|active| self.split_root.replace_leaf(active, id));
        if !shown {
            self.split_root = SplitNode::Leaf(id);
        }
        self.active_tab = Some(id);
        id
    }

    /// Opens `kind` in a new pane right after `target`'s pane along `axis` (see
    /// [`SplitNode`] layout rules) and makes it active. If `target` is not visible, this
    /// behaves like [`Self::open_tab`].
    pub fn split(&mut self, target: TabId, axis: SplitAxis, kind: TabKind) -> TabId {
        if !self.split_root.leaves().contains(&target) {
            return self.open_tab(kind);
        }
        let id = self.push_tab(kind);
        self.split_root.insert_after(target, axis, id);
        self.active_tab = Some(id);
        id
    }

    /// Makes `id` the active tab. A visible tab just gains focus; a hidden one is shown in the
    /// active pane in place of the tab shown there. Returns false (and changes nothing) when
    /// `id` is not open.
    pub fn activate_tab(&mut self, id: TabId) -> bool {
        if !self.tabs.iter().any(|t| t.id == id) {
            return false;
        }
        if !self.split_root.leaves().contains(&id) {
            let shown = self
                .active_tab
                .is_some_and(|active| self.split_root.replace_leaf(active, id));
            if !shown {
                self.split_root = SplitNode::Leaf(id);
            }
        }
        self.active_tab = Some(id);
        true
    }

    /// Closes `id` and returns its agent session id when it was an Agent tab and no other
    /// open tab uses that session, so the caller can revoke the session token. Its pane is
    /// removed (single-child splits collapse); if it was active, the first visible tab
    /// becomes active, or — when no pane is left — the last remaining tab is shown as the
    /// root pane.
    pub fn close_tab(&mut self, id: TabId) -> Option<String> {
        let idx = self.tabs.iter().position(|t| t.id == id)?;
        let tab = self.tabs.remove(idx);
        self.split_root.remove_leaf(id);
        if self.active_tab == Some(id) {
            self.active_tab = self.split_root.leaves().first().copied();
            if self.active_tab.is_none()
                && let Some(last) = self.tabs.last()
            {
                self.split_root = SplitNode::Leaf(last.id);
                self.active_tab = Some(last.id);
            }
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
            kind: TabKind::Query { draft },
            ..
        }) = self.tabs.iter_mut().find(|t| t.id == id)
        {
            *draft = text;
        }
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

/// All worktrees plus the current selection in the connections and worktree panes.
#[derive(Debug, Default)]
pub struct WorkspaceState {
    selected_connection: Option<String>,
    active_worktree: Option<WorktreeKey>,
    worktrees: HashMap<WorktreeKey, WorktreeState>,
}

impl WorkspaceState {
    /// Selects a connection in the left pane. The active worktree is unchanged until a
    /// worktree is picked.
    pub fn select_connection(&mut self, connection_id: impl Into<String>) {
        self.selected_connection = Some(connection_id.into());
    }

    /// Makes `key` the active worktree (creating its empty state on first use) and selects
    /// its connection.
    pub fn select_worktree(&mut self, key: WorktreeKey) {
        self.selected_connection = Some(key.connection_id.clone());
        self.worktrees.entry(key.clone()).or_default();
        self.active_worktree = Some(key);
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

    /// State of `key`, created empty on first use.
    pub fn worktree_mut(&mut self, key: &WorktreeKey) -> &mut WorktreeState {
        self.worktrees.entry(key.clone()).or_default()
    }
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
