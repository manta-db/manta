//! Root view: connections | worktrees | workspace, in resizable panes.

mod connections_pane;
mod workspace_pane;
mod worktree_pane;

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::component::input::InputEvent;
use gpui_kit::component::resizable::{h_resizable, resizable_panel};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use manta_app::agent::{
    AgentLaunchRequest, launch_agent, manta_cli_present, numbered_agent_labels,
};
use manta_app::explorer::{LoadError, Loadable, SchemaGroup, group_objects};
use manta_app::plus_menu::PlusAction;
use manta_app::query::completion_names;
use manta_app::state::{SplitAxis, TabId, TabKind, WorkspaceState, notification_body, now_ms};
use manta_app::ui::brand::agent_icon;
use manta_app::ui::prefs::UiPrefs;
use manta_app::ui::theme_runtime::{palette, save_ui_prefs};
use manta_core::agent::{AgentKind, AgentLaunchSpec};
use manta_core::approval::{ApprovalEvent, ApprovalRecord, ApprovalState};
use manta_core::connection::{AccessMode, ConnectionConfig, WorktreeKey};
use manta_core::driver::DriverProvider as _;
use manta_core::ipc::UiEvent;
use manta_terminal::pty::PtySession;
use manta_terminal::view::TerminalView;
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::mpsc::UnboundedReceiver;
use tokio::task::JoinHandle;

use crate::Services;
use crate::views::agent_tab::{AgentStatus, AgentTab};
use crate::views::approval_drawer::{ApprovalCard, CardMeta, DismissCard};
use crate::views::connection_form::{ConnectionFormView, FormEvent};
use crate::views::plus_menu::PlusMenuState;
use crate::views::query_editor::{DraftChanged, QueryView};
use crate::views::result_grid::ResultGrid;
use crate::views::tabular_grid::TableView;
use crate::views::title_bar;

/// Size of a new agent PTY until the terminal view lays out and resizes it.
const INITIAL_GRID: (u16, u16) = (80, 24);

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
    /// Views of Result tabs (`manta query --open-tab`).
    results: HashMap<(WorktreeKey, TabId), Entity<ResultGrid>>,
    /// Approval card views by approval id, with the subscription that dismisses them.
    cards: HashMap<String, (Entity<ApprovalCard>, Subscription)>,
    /// The approval drawer was opened by hand (it also opens by itself for undocked cards).
    drawer_open: bool,
    /// The session history in the drawer is unfolded.
    history_open: bool,
    /// The tab strip's "+" menu.
    plus_menu: PlusMenuState,
    /// Why the last agent launch failed, shown above the workspace.
    agent_error: Option<String>,
    /// Column collapse flags as loaded at startup and toggled since (the theme lives in
    /// `ActiveTheme`). Never part of the workspace state: collapsing a column only hides it.
    ui_prefs: UiPrefs,
    services: Services,
    /// Bridge event forwarding and the once-a-second card refresh.
    _tasks: Vec<Task<()>>,
    _search_watch: Subscription,
}

impl Shell {
    pub fn new(
        mut services: Services,
        ui_prefs: UiPrefs,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let plus_menu = PlusMenuState::new(window, cx);
        // Re-filter the "+" menu as its search text changes.
        let search_watch = cx.subscribe(&plus_menu.search, |_, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        });
        let ui_events = services
            .bridge
            .as_mut()
            .ok()
            .and_then(|bridge| bridge.ui_events.take());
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
            results: HashMap::new(),
            cards: HashMap::new(),
            drawer_open: false,
            history_open: false,
            plus_menu,
            agent_error: None,
            ui_prefs,
            services,
            _tasks: Vec::new(),
            _search_watch: search_watch,
        };
        shell.reload_connections(cx);
        shell.start_bridge_wiring(ui_events, window, cx);
        shell
    }

    /// Forwards the bridge's UI events and the approval events into the workspace, seeds the
    /// cards from the approvals already pending, and refreshes the cards every second (wait
    /// and TTL countdowns, finished cards leaving).
    fn start_bridge_wiring(
        &mut self,
        ui_events: Option<UnboundedReceiver<UiEvent>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(mut rx) = ui_events {
            self._tasks.push(cx.spawn_in(window, async move |this, cx| {
                while let Some(event) = rx.recv().await {
                    if this
                        .update(cx, |shell, cx| {
                            shell.state.apply_ui_event(event);
                            cx.notify();
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            }));
        }

        let approvals = self.services.approvals.clone();
        let mut rx = approvals.subscribe();
        self._tasks.push(cx.spawn_in(window, async move |this, cx| {
            let seed = approvals.all_pending().await;
            if this
                .update(cx, |shell, cx| shell.resync_approvals(seed, cx))
                .is_err()
            {
                return;
            }
            loop {
                let applied = match rx.recv().await {
                    Ok(ApprovalEvent::Changed(record)) => this
                        .update_in(cx, |shell, window, cx| {
                            shell.on_approval_changed(record, window, cx)
                        }),
                    Err(RecvError::Lagged(_)) => {
                        let pending = approvals.all_pending().await;
                        this.update(cx, |shell, cx| shell.resync_approvals(pending, cx))
                    }
                    Err(RecvError::Closed) => break,
                };
                if applied.is_err() {
                    break;
                }
            }
        }));

        self._tasks.push(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                if this.update(cx, |shell, cx| shell.tick(cx)).is_err() {
                    break;
                }
            }
        }));
    }

    fn resync_approvals(&mut self, pending: Vec<ApprovalRecord>, cx: &mut Context<Self>) {
        for record in &pending {
            if let Some((card, _)) = self.cards.get(&record.request.id) {
                let record = record.clone();
                card.update(cx, |card, cx| card.set_record(record, cx));
            }
        }
        self.state.resync_approvals(pending);
        self.drop_stale_cards();
        cx.notify();
    }

    /// Applies one approval change; a new pending approval raises an OS notification while
    /// the window is in the background.
    fn on_approval_changed(
        &mut self,
        record: ApprovalRecord,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some((card, _)) = self.cards.get(&record.request.id) {
            let record = record.clone();
            card.update(cx, |card, cx| card.set_record(record, cx));
        }
        let new = self
            .state
            .apply_approval_event(ApprovalEvent::Changed(record.clone()), now_ms());
        if new && !window.is_window_active() {
            self.notify_os(&record);
        }
        self.drop_stale_cards();
        cx.notify();
    }

    /// Shows an OS notification without the SQL (see [`notification_body`]); failures are
    /// only logged.
    fn notify_os(&self, record: &ApprovalRecord) {
        let conn = &record.request.worktree.connection_id;
        let name = self
            .connection(conn)
            .map_or(conn.as_str(), |c| c.name.as_str());
        let body = notification_body(record, name);
        self.services.runtime.spawn_blocking(move || {
            if let Err(err) = notify_rust::Notification::new()
                .appname("Manta")
                .summary("Manta: write approval needed")
                .body(&body)
                .show()
            {
                log::debug!("approval notification failed: {err}");
            }
        });
    }

    /// Once a second while cards are on screen: lets finished cards go and redraws the
    /// countdowns.
    fn tick(&mut self, cx: &mut Context<Self>) {
        let pruned = self.state.prune_finished(now_ms());
        if pruned {
            self.drop_stale_cards();
        }
        if pruned || !self.cards.is_empty() {
            for (card, _) in self.cards.values() {
                card.update(cx, |_, cx| cx.notify());
            }
            cx.notify();
        }
    }

    /// Drops the views of cards no longer on screen in any worktree.
    fn drop_stale_cards(&mut self) {
        let live: HashSet<&str> = self
            .state
            .all_cards()
            .map(|r| r.request.id.as_str())
            .collect();
        self.cards.retain(|id, _| live.contains(id.as_str()));
    }

    /// Creates the views of the active worktree's cards that have none yet.
    fn ensure_cards(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(key) = self.state.active_worktree_key().cloned() else {
            return;
        };
        let conn = self.connection(&key.connection_id);
        let access = conn.map_or(AccessMode::ApprovalRequired, |c| c.access_mode);
        let location: SharedString = format!(
            "{}/{}",
            conn.map_or(key.connection_id.as_str(), |c| c.name.as_str()),
            key.database
        )
        .into();
        let missing: Vec<ApprovalRecord> = self
            .state
            .worktree(&key)
            .into_iter()
            .flat_map(|wt| wt.cards())
            .filter(|r| !self.cards.contains_key(&r.request.id))
            .cloned()
            .collect();
        for record in missing {
            let id = record.request.id.clone();
            let (approvals, runtime) = (
                self.services.approvals.clone(),
                self.services.runtime.clone(),
            );
            let meta = CardMeta {
                access,
                agent_icon: self
                    .agents
                    .get(&record.request.agent_session_id)
                    .map_or(IconName::Bot, |a| agent_icon(a.kind)),
                location: location.clone(),
            };
            let card = cx.new(|cx| ApprovalCard::new(record, meta, approvals, runtime, window, cx));
            let target = key.clone();
            let dismissed = {
                let id = id.clone();
                cx.subscribe(&card, move |shell, _, _: &DismissCard, cx| {
                    shell.state.worktree_mut(&target).dismiss_card(&id);
                    shell.drop_stale_cards();
                    cx.notify();
                })
            };
            self.cards.insert(id, (card, dismissed));
        }
    }

    /// Creates the views of the active worktree's Result tabs that have none yet.
    fn ensure_result_views(&mut self, cx: &mut Context<Self>) {
        let Some(key) = self.state.active_worktree_key().cloned() else {
            return;
        };
        let Some(worktree) = self.state.worktree(&key) else {
            return;
        };
        let missing: Vec<(TabId, manta_core::driver::QueryResult)> = worktree
            .results
            .iter()
            .filter(|(id, _)| !self.results.contains_key(&(key.clone(), **id)))
            .map(|(id, result)| (*id, result.clone()))
            .collect();
        for (id, result) in missing {
            let view = cx.new(|_| ResultGrid::new(result));
            self.results.insert((key.clone(), id), view);
        }
    }

    /// The agent's label, numbered among the same-kind agents of its worktree
    /// (`Claude Code 2`), with its exit status once it exited.
    fn agent_label(&self, session_id: &str) -> Option<String> {
        let name = self.agent_name(session_id)?;
        Some(self.agents.get(session_id)?.label(&name))
    }

    /// The agent's name, numbered among the same-kind agents of its worktree (`Claude Code 2`).
    fn agent_name(&self, session_id: &str) -> Option<String> {
        let agent = self.agents.get(session_id)?;
        let sessions = self
            .state
            .worktree(&agent.worktree)
            .map(|wt| wt.live_agents.as_slice())
            .unwrap_or_default();
        let named: Vec<(&str, &str)> = sessions
            .iter()
            .filter_map(|s| Some((s.as_str(), self.agents.get(s)?.agent_name)))
            .collect();
        let names: Vec<&str> = named.iter().map(|(_, name)| *name).collect();
        let name = named
            .iter()
            .zip(numbered_agent_labels(&names))
            .find_map(|((s, _), label)| (*s == session_id).then_some(label))
            .unwrap_or_else(|| agent.agent_name.to_string());
        Some(name)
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

    /// Drops the connection's cached driver (closing it and any SSH tunnel), then connects
    /// afresh: reloads its databases and, once they load, the object trees shown for it.
    fn reconnect(&mut self, id: String, cx: &mut Context<Self>) {
        self.databases.insert(id.clone(), Loadable::Loading);
        let manager = self.services.manager.clone();
        let conn = id.clone();
        let job = self.services.runtime.spawn(async move {
            // Closing a dead driver may fail; that must not stop the new connection.
            let _ = manager.disconnect(&conn).await;
            let driver = manager.driver(&conn).await?;
            Ok::<_, LoadError>(driver.list_databases().await?)
        });
        Self::on_done(cx, job, move |shell, result, cx| {
            let ok = result.is_ok();
            shell.databases.insert(id.clone(), result.into());
            if ok {
                let trees: Vec<WorktreeKey> = shell
                    .objects
                    .keys()
                    .filter(|k| k.connection_id == id)
                    .cloned()
                    .collect();
                for key in trees {
                    shell.load_objects(key, cx);
                }
            }
        });
        cx.notify();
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

    /// Opens or closes the "+" menu; opening re-detects the agents and clears the search.
    pub(crate) fn set_plus_menu_open(
        &mut self,
        open: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if open {
            self.plus_menu.detected = self
                .services
                .agents
                .all()
                .filter(|p| p.kind() != AgentKind::Custom)
                .map(|p| (p.kind(), p.detect_binary().is_some()))
                .collect();
            self.plus_menu
                .search
                .update(cx, |search, cx| search.set_value("", window, cx));
        }
        self.plus_menu.open = open;
        cx.notify();
    }

    /// Runs a "+" menu entry and closes the menu.
    pub(crate) fn run_plus_action(
        &mut self,
        action: PlusAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.plus_menu.open = false;
        match action {
            PlusAction::NewQuery => self.open_query(cx),
            // Disabled in the menu until the command palette lands.
            PlusAction::OpenTable => {}
            PlusAction::Approvals => self.toggle_approvals(cx),
            PlusAction::LaunchAgent { kind, split } => self.launch_agent(kind, split, window, cx),
            PlusAction::CustomCommand => self.launch_agent(AgentKind::Custom, false, window, cx),
        }
        cx.notify();
    }

    /// Issues a scoped token and builds the launch spec on the tokio runtime, then spawns the
    /// PTY and opens the agent tab in the worktree that was active when the user asked;
    /// `split` puts it right of the active tab instead of in a new tab.
    fn launch_agent(
        &mut self,
        kind: AgentKind,
        split: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.plus_menu.open = false;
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
            let text = self.plus_menu.custom.read(cx).value().to_string();
            request.custom_command = Some(text.split_whitespace().map(String::from).collect());
        }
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
            engine: conn.engine,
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
                kind: request.kind,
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
        self.state.worktree_mut(key).open_object(object);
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
        self.results.remove(&(key.clone(), tab));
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

    /// Collapses or reopens the Connections column; saved off the UI thread.
    pub(crate) fn toggle_connections(&mut self, cx: &mut Context<Self>) {
        self.ui_prefs.toggle_connections();
        let collapsed = self.ui_prefs.connections_collapsed;
        save_ui_prefs(cx, |prefs| prefs.connections_collapsed = collapsed);
        cx.notify();
    }

    /// Collapses or reopens the worktree (database tree) column; saved off the UI thread.
    pub(crate) fn toggle_worktree(&mut self, cx: &mut Context<Self>) {
        self.ui_prefs.toggle_worktree();
        let collapsed = self.ui_prefs.worktree_collapsed;
        save_ui_prefs(cx, |prefs| prefs.worktree_collapsed = collapsed);
        cx.notify();
    }

    /// Opens the command palette (Ctrl+K). The palette does not exist yet, so this does
    /// nothing for now.
    pub(crate) fn open_palette(&mut self, _cx: &mut Context<Self>) {}

    /// Shows or hides the approval drawer of the active worktree. When the active worktree
    /// has no pending approvals (or none is active) but another one has, that worktree is
    /// selected and its drawer opened instead.
    pub(crate) fn toggle_approvals(&mut self, cx: &mut Context<Self>) {
        match self.state.approvals_target() {
            Some(key) => {
                self.select_connection(key.connection_id.clone(), cx);
                self.select_worktree(key, cx);
                self.drawer_open = true;
            }
            None => self.drawer_open = !self.drawer_open,
        }
        cx.notify();
    }

    /// Approvals waiting for a decision, across every worktree.
    fn pending_approvals(&self) -> usize {
        self.state
            .all_cards()
            .filter(|r| r.state == ApprovalState::Pending)
            .count()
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
        let p = palette(cx);
        self.ensure_table_views(window, cx);
        self.ensure_query_views(window, cx);
        self.ensure_result_views(cx);
        self.ensure_cards(window, cx);
        let bridge_error = self.services.bridge.as_ref().err().cloned();
        let UiPrefs {
            connections_collapsed,
            worktree_collapsed,
            ..
        } = self.ui_prefs;
        let pending = self.pending_approvals();
        let chrome = title_bar::chrome(window);
        let corners = chrome.corners;
        // Surfaces that touch a window corner follow the frame's rounding (GPUI clips to
        // rectangles, so each one rounds its own corner).
        let first_column = if !connections_collapsed {
            0
        } else if !worktree_collapsed {
            1
        } else {
            2
        };
        let bottom_left = |column: usize| {
            px(if column == first_column {
                corners.bottom_left
            } else {
                0.
            })
        };
        let center = match &self.form {
            Some((form, _)) => form.clone().into_any_element(),
            None => workspace_pane::render(self, cx)
                .rounded_bl(bottom_left(2))
                .rounded_br(px(corners.bottom_right))
                .into_any_element(),
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(p.bg))
            .text_color(rgb(p.text))
            .rounded_tl(px(corners.top_left))
            .rounded_tr(px(corners.top_right))
            .rounded_bl(px(corners.bottom_left))
            .rounded_br(px(corners.bottom_right))
            .child(title_bar::render(
                connections_collapsed,
                worktree_collapsed,
                pending,
                chrome,
                window,
                cx,
            ))
            .when_some(bridge_error, |d, err| {
                d.child(
                    div()
                        .px_3()
                        .py_1()
                        .border_b_1()
                        .border_color(rgb(p.border))
                        .text_xs()
                        .text_color(rgb(p.danger))
                        .child(format!("Agent bridge unavailable: {err}")),
                )
            })
            .child(
                div().flex_1().min_h_0().child(
                    // A collapsed column renders nothing; the group keeps its width for when
                    // it reopens. `fixed` hands the freed space to the workspace only.
                    h_resizable("manta-panes")
                        .child(
                            resizable_panel()
                                .size(px(220.))
                                .size_range(px(160.)..px(420.))
                                .fixed()
                                .visible(!connections_collapsed)
                                .children((!connections_collapsed).then(|| {
                                    connections_pane::render(self, cx).rounded_bl(bottom_left(0))
                                })),
                        )
                        .child(
                            resizable_panel()
                                .size(px(240.))
                                .size_range(px(160.)..px(420.))
                                .fixed()
                                .visible(!worktree_collapsed)
                                .children((!worktree_collapsed).then(|| {
                                    worktree_pane::render(self, cx).rounded_bl(bottom_left(1))
                                })),
                        )
                        .child(resizable_panel().child(center)),
                ),
            )
    }
}
