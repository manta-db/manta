//! Root view: connections | worktrees | workspace, in resizable panes.

mod connections_pane;
mod workspace_pane;
mod worktree_pane;

use std::collections::{HashMap, HashSet};

use gpui_kit::component::input::InputState;
use gpui_kit::component::resizable::{h_resizable, resizable_panel};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use manta_app::agent::{AgentLaunchRequest, launch_agent, manta_cli_present};
use manta_app::explorer::{LoadError, Loadable, SchemaGroup, group_objects};
use manta_app::query::completion_names;
use manta_app::state::{SplitAxis, TabId, TabKind, WorkspaceState};
use manta_core::agent::{AgentKind, AgentLaunchSpec};
use manta_core::connection::{ConnectionConfig, WorktreeKey};
use manta_core::driver::DriverProvider as _;
use manta_terminal::pty::PtySession;
use manta_terminal::view::TerminalView;
use tokio::task::JoinHandle;

use crate::Services;
use crate::theme::{BORDER, CANVAS, ERROR, TEXT};
use crate::views::agent_tab::{AgentStatus, AgentTab};
use crate::views::connection_form::{ConnectionFormView, FormEvent};
use crate::views::query_editor::{DraftChanged, QueryView};
use crate::views::tabular_grid::TableView;

/// Size of a new agent PTY until the terminal view lays out and resizes it.
const INITIAL_GRID: (u16, u16) = (80, 24);

/// State of the `+ AI Agent` dropdown.
struct AgentMenu {
    open: bool,
    /// Open the agent in a pane right of the active tab instead of a new tab.
    split: bool,
    /// "Custom command…" text, split on whitespace (no quoting).
    custom: Entity<InputState>,
    /// Built-in agents and whether their binary is on `PATH`, refreshed on every open.
    detected: Vec<(AgentKind, &'static str, bool)>,
}

pub struct Shell {
    state: WorkspaceState,
    /// Saved connections, read from the store off the UI thread.
    connections: Loadable<Vec<ConnectionConfig>>,
    /// Databases (worktrees) per connection id, loaded when the connection is selected.
    databases: HashMap<String, Loadable<Vec<String>>>,
    /// Object tree per database, loaded when the database is selected.
    objects: HashMap<WorktreeKey, Loadable<Vec<SchemaGroup>>>,
    /// Table and column names per database, from the same load, for Query-tab completion.
    completion_names: HashMap<WorktreeKey, Vec<String>>,
    /// Databases whose object tree the user folded.
    collapsed: HashSet<WorktreeKey>,
    /// The open "new connection" form, shown in place of the workspace.
    form: Option<(Entity<ConnectionFormView>, Subscription)>,
    /// Every agent tab, keyed by `agent_session_id` and kept outside the per-worktree views so
    /// switching databases never drops a PTY.
    agents: HashMap<String, AgentTab>,
    /// Views of Table and Schema tabs. Tab ids are only unique per worktree.
    tables: HashMap<(WorktreeKey, TabId), Entity<TableView>>,
    /// Views of Query tabs, with the subscription that stores their drafts.
    queries: HashMap<(WorktreeKey, TabId), (Entity<QueryView>, Subscription)>,
    agent_menu: AgentMenu,
    /// Why the last agent launch failed, shown above the workspace.
    agent_error: Option<String>,
    services: Services,
}

impl Shell {
    pub fn new(services: Services, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let custom = cx.new(|cx| InputState::new(window, cx).placeholder("aider --model sonnet"));
        let mut shell = Self {
            state: WorkspaceState::default(),
            connections: Loadable::Loading,
            databases: HashMap::new(),
            objects: HashMap::new(),
            completion_names: HashMap::new(),
            collapsed: HashSet::new(),
            form: None,
            agents: HashMap::new(),
            tables: HashMap::new(),
            queries: HashMap::new(),
            agent_menu: AgentMenu {
                open: false,
                split: false,
                custom,
                detected: Vec::new(),
            },
            agent_error: None,
            services,
        };
        shell.reload_connections(cx);
        shell
    }

    fn connection(&self, id: &str) -> Option<&ConnectionConfig> {
        match &self.connections {
            Loadable::Ready(list) => list.iter().find(|c| c.id == id),
            _ => None,
        }
    }

    /// Hands the result of a background job to `done` on the UI thread, then re-renders.
    fn on_done<T: Send + 'static>(
        cx: &mut Context<Self>,
        job: JoinHandle<Result<T, LoadError>>,
        done: impl FnOnce(&mut Self, Result<T, LoadError>, &mut Context<Self>) + 'static,
    ) {
        cx.spawn(async move |this, cx| {
            let result = job
                .await
                .unwrap_or_else(|e| Err(LoadError::Other(format!("background task failed: {e}"))));
            this.update(cx, |shell, cx| {
                done(shell, result, cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn reload_connections(&mut self, cx: &mut Context<Self>) {
        let store = self.services.store.clone();
        let job = self
            .services
            .runtime
            .spawn_blocking(move || store.list().map_err(LoadError::from));
        Self::on_done(cx, job, |shell, result, _| {
            shell.connections = result.into();
        });
    }

    fn select_connection(&mut self, id: String, cx: &mut Context<Self>) {
        self.state.select_connection(id.clone());
        if !matches!(
            self.databases.get(&id),
            Some(Loadable::Loading | Loadable::Ready(_))
        ) {
            self.load_databases(id, cx);
        }
        cx.notify();
    }

    fn load_databases(&mut self, id: String, cx: &mut Context<Self>) {
        self.databases.insert(id.clone(), Loadable::Loading);
        let manager = self.services.manager.clone();
        let conn = id.clone();
        let job = self.services.runtime.spawn(async move {
            let driver = manager.driver(&conn).await?;
            Ok::<_, LoadError>(driver.list_databases().await?)
        });
        Self::on_done(cx, job, move |shell, result, _| {
            shell.databases.insert(id, result.into());
        });
    }

    /// Selects a database, or folds/unfolds its tree when it is already active.
    fn select_worktree(&mut self, key: WorktreeKey, cx: &mut Context<Self>) {
        if self.state.active_worktree_key() == Some(&key) {
            if !self.collapsed.remove(&key) {
                self.collapsed.insert(key.clone());
            }
        } else {
            self.collapsed.remove(&key);
            self.state.select_worktree(key.clone());
        }
        if !matches!(
            self.objects.get(&key),
            Some(Loadable::Loading | Loadable::Ready(_))
        ) {
            self.load_objects(key, cx);
        }
        cx.notify();
    }

    fn load_objects(&mut self, key: WorktreeKey, cx: &mut Context<Self>) {
        self.objects.insert(key.clone(), Loadable::Loading);
        let manager = self.services.manager.clone();
        let (conn, db) = (key.connection_id.clone(), key.database.clone());
        let job = self.services.runtime.spawn(async move {
            let driver = manager.driver(&conn).await?;
            let summary = driver.get_schema(&db, None).await?;
            Ok::<_, LoadError>((
                group_objects(&summary.objects),
                completion_names(&summary.objects),
            ))
        });
        Self::on_done(cx, job, move |shell, result, cx| {
            let result = result.map(|(groups, names)| {
                shell.set_completion_names(&key, names, cx);
                groups
            });
            shell.objects.insert(key, result.into());
        });
    }

    /// Caches `key`'s table and column names and hands them to its open Query tabs.
    fn set_completion_names(&mut self, key: &WorktreeKey, names: Vec<String>, cx: &mut App) {
        for ((k, _), (view, _)) in &self.queries {
            if k == key {
                let names = names.clone();
                view.update(cx, |view, _| view.set_names(names));
            }
        }
        self.completion_names.insert(key.clone(), names);
    }

    /// Records the presented SSH host key in Manta's trust store, then reconnects.
    fn trust_host_key(
        &mut self,
        id: String,
        host: String,
        port: u16,
        public_key_openssh: String,
        cx: &mut Context<Self>,
    ) {
        self.databases.insert(id.clone(), Loadable::Loading);
        let ssh = self.services.ssh.clone();
        let job = self.services.runtime.spawn_blocking(move || {
            ssh.trust_host_key(&host, port, &public_key_openssh)
                .map_err(LoadError::from)
        });
        Self::on_done(cx, job, move |shell, result, cx| match result {
            Ok(()) => shell.load_databases(id, cx),
            Err(err) => {
                shell.databases.insert(id, Loadable::Failed(err));
            }
        });
        cx.notify();
    }

    fn cancel_host_key(&mut self, id: String, cx: &mut Context<Self>) {
        self.databases.insert(
            id,
            Loadable::Failed(LoadError::Other(
                "Not connected: the SSH host key was not trusted.".into(),
            )),
        );
        cx.notify();
    }

    fn set_agent_menu_open(&mut self, open: bool, cx: &mut Context<Self>) {
        if open {
            self.agent_menu.detected = self
                .services
                .agents
                .all()
                .filter(|p| p.kind() != AgentKind::Custom)
                .map(|p| (p.kind(), p.display_name(), p.detect_binary().is_some()))
                .collect();
        }
        self.agent_menu.open = open;
        cx.notify();
    }

    /// Issues a scoped token and builds the launch spec on the tokio runtime, then spawns the
    /// PTY and opens the agent tab in the worktree that was active when the user asked.
    fn launch_agent(&mut self, kind: AgentKind, window: &mut Window, cx: &mut Context<Self>) {
        self.agent_menu.open = false;
        self.agent_error = None;
        cx.notify();
        let Some(key) = self.state.active_worktree_key().cloned() else {
            return;
        };
        let Some(conn) = self.connection(&key.connection_id).cloned() else {
            return;
        };
        let bridge = match &self.services.bridge {
            Ok(bridge) => bridge.handle.clone(),
            Err(err) => {
                self.agent_error = Some(format!("Agent bridge unavailable: {err}"));
                return;
            }
        };
        let mut request = AgentLaunchRequest::new(
            kind,
            conn,
            key.database.clone(),
            self.services.data_dir.clone(),
            self.services.cli_bin_dir.clone(),
        );
        if kind == AgentKind::Custom {
            let text = self.agent_menu.custom.read(cx).value().to_string();
            request.custom_command = Some(text.split_whitespace().map(String::from).collect());
        }
        let split = self.agent_menu.split;
        let registry = self.services.agents.clone();
        let job = self.services.runtime.spawn(async move {
            let launched = launch_agent(&bridge, &registry, &request).await;
            (request, launched)
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok((request, launched)) = job.await else {
                return;
            };
            this.update_in(cx, |shell, window, cx| {
                shell.open_agent_tab(key, request, launched, split, window, cx);
            })
            .ok();
        })
        .detach();
    }

    fn open_agent_tab(
        &mut self,
        key: WorktreeKey,
        request: AgentLaunchRequest,
        launched: manta_core::Result<(AgentLaunchSpec, String)>,
        split: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let agent_name = self
            .services
            .agents
            .get(request.kind)
            .map_or("Agent", |p| p.display_name());
        let (spec, token) = match launched {
            Ok(launched) => launched,
            Err(err) => {
                self.agent_error = Some(format!("Could not launch {agent_name}: {err}"));
                cx.notify();
                return;
            }
        };
        let session = match PtySession::spawn(&spec, INITIAL_GRID.0, INITIAL_GRID.1) {
            Ok(session) => session,
            Err(err) => {
                self.revoke(token);
                self.agent_error = Some(format!("Could not start {agent_name}: {err}"));
                cx.notify();
                return;
            }
        };
        let terminal = cx.new(|cx| TerminalView::new(session, cx));
        let session_id = request.agent_session_id.clone();
        let exit_watch = {
            let session_id = session_id.clone();
            cx.observe(&terminal, move |shell, terminal, cx| {
                let exit = terminal.read(cx).exit_status();
                shell.agent_exited(&session_id, exit, cx);
            })
        };
        let kind = TabKind::Agent {
            agent_session_id: session_id.clone(),
        };
        let worktree = self.state.worktree_mut(&key);
        let tab = match worktree.active_tab {
            Some(active) if split => worktree.split(active, SplitAxis::Horizontal, kind),
            _ => worktree.open_tab(kind),
        };
        if self.state.active_worktree_key() == Some(&key) {
            terminal.focus_handle(cx).focus(window, cx);
        }
        let conn = &request.connection;
        let status = AgentStatus {
            connection_name: conn.name.clone(),
            database: request.database.clone(),
            cwd: spec.cwd.clone(),
            in_repo: request.uses_repo(),
            access_mode: conn.access_mode,
            env_tag: conn.env_tag,
            cli_missing: !manta_cli_present(&request.cli_bin_dir),
        };
        self.agents.insert(
            session_id,
            AgentTab {
                worktree: key,
                tab,
                agent_name,
                token,
                terminal,
                status,
                exit: None,
                _exit_watch: exit_watch,
            },
        );
        cx.notify();
    }

    /// Called whenever an agent terminal changes: on the first exit, records it for the tab
    /// label and revokes the token (the tab stays open until the user closes it).
    fn agent_exited(
        &mut self,
        session_id: &str,
        exit: Option<Option<i32>>,
        cx: &mut Context<Self>,
    ) {
        let Some(agent) = self.agents.get_mut(session_id) else {
            return;
        };
        if agent.exit.is_some() || exit.is_none() {
            return;
        }
        agent.exit = exit;
        let token = agent.token.clone();
        self.revoke(token);
        cx.notify();
    }

    /// Revokes an agent token on the tokio runtime (cancelling its pending approvals).
    fn revoke(&self, token: String) {
        if let Ok(bridge) = &self.services.bridge {
            let handle = bridge.handle.clone();
            self.services
                .runtime
                .spawn(async move { handle.revoke_token(&token).await });
        }
    }

    /// Shows `object` (a driver object reference) of the active database in its Table tab,
    /// opening one unless it is already open.
    fn open_object(&mut self, key: &WorktreeKey, object: String, cx: &mut Context<Self>) {
        let worktree = self.state.worktree_mut(key);
        let open = worktree.tabs.iter().find_map(|t| match &t.kind {
            TabKind::Table { object: o } if *o == object => Some(t.id),
            _ => None,
        });
        match open {
            Some(id) => {
                worktree.activate_tab(id);
            }
            None => {
                worktree.open_tab(TabKind::Table { object });
            }
        }
        cx.notify();
    }

    /// Creates the views of the active worktree's Table and Schema tabs that have none yet.
    fn ensure_table_views(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(key) = self.state.active_worktree_key().cloned() else {
            return;
        };
        let (Some(conn), Some(worktree)) = (
            self.connection(&key.connection_id).cloned(),
            self.state.worktree(&key),
        ) else {
            return;
        };
        let missing: Vec<(TabId, String, bool)> = worktree
            .tabs
            .iter()
            .filter_map(|t| match &t.kind {
                TabKind::Table { object } => Some((t.id, object.clone(), false)),
                TabKind::Schema { object } => Some((t.id, object.clone(), true)),
                _ => None,
            })
            .filter(|(id, ..)| !self.tables.contains_key(&(key.clone(), *id)))
            .collect();
        for (id, object, inspector_only) in missing {
            let view = cx.new(|cx| {
                TableView::new(
                    key.clone(),
                    &conn,
                    object,
                    inspector_only,
                    &self.services,
                    window,
                    cx,
                )
            });
            self.tables.insert((key.clone(), id), view);
        }
    }

    /// Opens an empty Query tab in the active database.
    fn open_query(&mut self, cx: &mut Context<Self>) {
        let Some(key) = self.state.active_worktree_key().cloned() else {
            return;
        };
        self.state.worktree_mut(&key).open_tab(TabKind::Query {
            draft: String::new(),
        });
        cx.notify();
    }

    /// Creates the views of the active worktree's Query tabs that have none yet, seeded with
    /// the tab's draft. Every edit is written back as the draft.
    fn ensure_query_views(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(key) = self.state.active_worktree_key().cloned() else {
            return;
        };
        let (Some(conn), Some(worktree)) = (
            self.connection(&key.connection_id).cloned(),
            self.state.worktree(&key),
        ) else {
            return;
        };
        let missing: Vec<(TabId, String)> = worktree
            .tabs
            .iter()
            .filter_map(|t| match &t.kind {
                TabKind::Query { draft } => Some((t.id, draft.clone())),
                _ => None,
            })
            .filter(|(id, _)| !self.queries.contains_key(&(key.clone(), *id)))
            .collect();
        for (id, draft) in missing {
            let names = self.completion_names.get(&key).cloned().unwrap_or_default();
            let view = cx.new(|cx| {
                QueryView::new(
                    key.clone(),
                    &conn,
                    &draft,
                    names,
                    &self.services,
                    window,
                    cx,
                )
            });
            let target = key.clone();
            let drafts = cx.subscribe(&view, move |shell, _, event: &DraftChanged, _| {
                shell
                    .state
                    .worktree_mut(&target)
                    .set_draft(id, event.0.clone());
            });
            self.queries.insert((key.clone(), id), (view, drafts));
        }
    }

    /// Closes a tab of `key`. For an agent tab, revokes its token, then drops the PTY.
    fn close_tab(&mut self, key: &WorktreeKey, tab: TabId, cx: &mut Context<Self>) {
        // Dropping a table or query view cancels its running fetch or query.
        self.tables.remove(&(key.clone(), tab));
        self.queries.remove(&(key.clone(), tab));
        if let Some(session_id) = self.state.worktree_mut(key).close_tab(tab)
            && let Some(agent) = self.agents.remove(&session_id)
        {
            self.revoke(agent.token.clone());
            drop(agent); // Kills the PTY, after the revoke was queued.
        }
        cx.notify();
    }

    /// Makes `tab` of `key` active; an agent tab also gets keyboard focus.
    fn activate_tab(
        &mut self,
        key: &WorktreeKey,
        tab: TabId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let worktree = self.state.worktree_mut(key);
        worktree.activate_tab(tab);
        let session = worktree.tabs.iter().find_map(|t| match &t.kind {
            TabKind::Agent { agent_session_id } if t.id == tab => Some(agent_session_id.clone()),
            _ => None,
        });
        if let Some(agent) = session.and_then(|s| self.agents.get(&s)) {
            agent.terminal.focus_handle(cx).focus(window, cx);
        }
        cx.notify();
    }

    /// From the worktree pane's live-agent list: selects the agent's database, shows its tab
    /// and focuses its terminal.
    fn focus_agent(&mut self, session_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(agent) = self.agents.get(session_id) else {
            return;
        };
        let (key, tab) = (agent.worktree.clone(), agent.tab);
        if self.state.active_worktree_key() != Some(&key) {
            self.select_worktree(key.clone(), cx);
        }
        self.activate_tab(&key, tab, window, cx);
    }

    fn open_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.form.is_some() {
            return;
        }
        let store = self.services.store.clone();
        let runtime = self.services.runtime.clone();
        let form = cx.new(|cx| ConnectionFormView::new(store, runtime, window, cx));
        let subscription = cx.subscribe(&form, |shell, _, event: &FormEvent, cx| {
            shell.form = None;
            if let FormEvent::Saved(id) = event {
                shell.reload_connections(cx);
                shell.select_connection(id.clone(), cx);
            }
            cx.notify();
        });
        self.form = Some((form, subscription));
        cx.notify();
    }
}

impl Render for Shell {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.ensure_table_views(window, cx);
        self.ensure_query_views(window, cx);
        let bridge_error = self.services.bridge.as_ref().err().cloned();
        let center = match &self.form {
            Some((form, _)) => form.clone().into_any_element(),
            None => workspace_pane::render(self, cx).into_any_element(),
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(CANVAS))
            .text_color(rgb(TEXT))
            .when_some(bridge_error, |d, err| {
                d.child(
                    div()
                        .px_3()
                        .py_1()
                        .border_b_1()
                        .border_color(rgb(BORDER))
                        .text_xs()
                        .text_color(rgb(ERROR))
                        .child(format!("Agent bridge unavailable: {err}")),
                )
            })
            .child(
                div().flex_1().min_h_0().child(
                    h_resizable("manta-panes")
                        .child(
                            resizable_panel()
                                .size(px(220.))
                                .size_range(px(160.)..px(420.))
                                .child(connections_pane::render(self, cx)),
                        )
                        .child(
                            resizable_panel()
                                .size(px(240.))
                                .size_range(px(160.)..px(420.))
                                .child(worktree_pane::render(self, cx)),
                        )
                        .child(resizable_panel().child(center)),
                ),
            )
    }
}
