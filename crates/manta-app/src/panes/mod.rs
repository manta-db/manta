//! Root view: connections | worktrees | workspace, in resizable panes.

mod connections_pane;
mod workspace_pane;
mod worktree_pane;

use std::collections::{HashMap, HashSet};

use gpui_kit::component::resizable::{h_resizable, resizable_panel};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use manta_app::explorer::{LoadError, Loadable, SchemaGroup, group_objects};
use manta_app::state::WorkspaceState;
use manta_core::connection::{ConnectionConfig, WorktreeKey};
use manta_core::driver::DriverProvider as _;
use tokio::task::JoinHandle;

use crate::Services;
use crate::theme::{BORDER, CANVAS, ERROR, TEXT};
use crate::views::connection_form::{ConnectionFormView, FormEvent};

pub struct Shell {
    state: WorkspaceState,
    /// Saved connections, read from the store off the UI thread.
    connections: Loadable<Vec<ConnectionConfig>>,
    /// Databases (worktrees) per connection id, loaded when the connection is selected.
    databases: HashMap<String, Loadable<Vec<String>>>,
    /// Object tree per database, loaded when the database is selected.
    objects: HashMap<WorktreeKey, Loadable<Vec<SchemaGroup>>>,
    /// Databases whose object tree the user folded.
    collapsed: HashSet<WorktreeKey>,
    /// The open "new connection" form, shown in place of the workspace.
    form: Option<(Entity<ConnectionFormView>, Subscription)>,
    services: Services,
}

impl Shell {
    pub fn new(services: Services, cx: &mut Context<Self>) -> Self {
        let mut shell = Self {
            state: WorkspaceState::default(),
            connections: Loadable::Loading,
            databases: HashMap::new(),
            objects: HashMap::new(),
            collapsed: HashSet::new(),
            form: None,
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
            Ok::<_, LoadError>(group_objects(&summary.objects))
        });
        Self::on_done(cx, job, move |shell, result, _| {
            shell.objects.insert(key, result.into());
        });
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
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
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
