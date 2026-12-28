//! Server Dashboard & Maintenance tab (`TabKind::ServerDashboard`):
//! - Sessions & Metrics (PostgreSQL, MySQL, MariaDB): live session table, server summary cards,
//!   active/search filtering, optional 5 s auto-refresh, inline Cancel/Terminate confirmation with
//!   exact SQL preview, and full-query inspector.
//! - Maintenance (PostgreSQL, MySQL, MariaDB, SQLite, DuckDB): engine-appropriate maintenance
//!   commands with database/table scope, live SQL preview, Read-Only safety gates, Open in Query,
//!   and inline output display.

use manta_app::i18n::tr;
use manta_app::trf;
use manta_app::ui::chrome::CornerExt as _;
use manta_app::ui::components::{InputSize, MantaInputExt as _};
use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::assets::IconName;
use manta_app::ui::button::{ButtonSize, MantaButton};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use manta_app::ui::menu::{DropdownMenuExt as _, MenuItem};
use manta_app::ui::switch::MantaSwitch;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use manta_app::explorer::{LoadError, Loadable};
use manta_app::grid::row_is_zebra;
use manta_app::server_dashboard::{
    DashboardSubTab, GrantAction, GrantScopeKind, MaintenanceOp, MaintenanceScope, OpScopeKind,
    Privilege, ServerMetrics, ServerRole, ServerSession, SessionAction, SessionSource,
    available_ops,
    available_privileges, background_reply, build_grant_sql, build_maintenance_sql,
    build_session_action_sql,
    check_grant_access, check_maintenance_access, check_session_action, connected_user_query,
    cut_sessions, default_sub_tab, fallback_roles_query, filter_sessions, format_duration,
    format_maintenance_output, format_uptime, grant_note, grant_warning, grants_change_roles,
    metrics_query, metrics_row_limit, missing_role_text, ops_of_server, optional_status_query,
    parse_connected_user, parse_metrics,
    parse_role_grants, parse_roles, parse_sessions, preview_sql, prune_privileges_for_scope,
    role_check_query, role_exists, role_grants_query, roles_query, session_action_problem,
    sessions_query, users_error,
};
use manta_app::ui::chrome::{
    TypeStyleExt, empty_state, partition_toolbar_actions, segmented_switch, sub_strip_frame,
};
use manta_app::ui::components::{
    COUNT_CHIP_ALPHA, composite, danger_button, error_state, ghost_button, icon_button, pill,
    primary_button,
};
use manta_app::ui::theme_runtime::{
    current_ui_prefs, mono_font, mono_font_size, palette, ui_scale_factor, with_alpha,
};
use manta_app::ui::tokens::{Palette, TypeRole};
use manta_core::connection::{AccessMode, ConnectionConfig, EngineKind, WorktreeKey};
use manta_core::driver::{DataModel, DriverProvider as _};
use manta_core::keyvalue::MAYBE_SAVED;
use manta_drivers::manager::ConnectionManager;
use tokio::runtime::Handle;

use crate::Services;
use crate::views::data_grid::width_probe;
use crate::views::schema_inspector::highlighted_sql;

const AUTO_REFRESH_INTERVAL: Duration = Duration::from_secs(5);
const MAX_PREVIEW_CHARS: usize = 90;
const MAX_OUTPUT_ROWS: usize = 100;

/// Events emitted by [`ServerDashboardView`] to its host pane (`Shell`).
pub enum ServerDashboardEvent {
    /// Opens a Query tab for this worktree prefilled with `sql`.
    OpenInQuery(String),
    /// Toggles `RightDock` on the `Inspector` tab.
    ToggleInspector,
    /// Notifies `Shell` that the selected session or its SQL changed so `RightDock` can refresh.
    InspectorChanged,
}

struct MaintenanceResult {
    sql: String,
    title: String,
    rows: Vec<String>,
}

pub struct ServerDashboardView {
    key: WorktreeKey,
    engine: EngineKind,
    access_mode: AccessMode,
    connection_name: String,
    /// What the server says about this connection. `None` if it is not known.
    connected_user: Option<String>,
    manager: Arc<ConnectionManager>,
    runtime: Handle,
    focus: FocusHandle,
    sub_tab: DashboardSubTab,
    inspector_open: bool,
    toolbar_width: Rc<Cell<Pixels>>,
    /// The find strip is open (it also shows while a filter is typed).
    search_open: bool,

    // Sessions & metrics state.
    sessions: Loadable<(Vec<ServerSession>, ServerMetrics)>,
    /// The server that gave `sessions`.
    session_source: Option<SessionSource>,
    active_only: bool,
    auto_refresh: bool,
    search_input: Entity<InputState>,
    selected_session: Option<String>,
    /// With the server that gave the list when the user asked: a newer list can be of another one.
    pending_action: Option<(String, SessionAction, String, SessionSource)>,
    action_busy: bool,
    action_status: Option<(bool, String)>,
    load_task: Task<()>,
    action_task: Task<()>,
    refresh_timer: Task<()>,

    // Maintenance state.
    tables: Vec<String>,
    ops: Vec<MaintenanceOp>,
    ops_task: Task<()>,
    selected_op: Option<MaintenanceOp>,
    scope_table: Option<String>,
    confirm_maintenance: bool,
    maint_busy: bool,
    maint_output: Option<Result<MaintenanceResult, String>>,
    maint_task: Task<()>,
    tables_task: Task<()>,

    // Users & Roles state.
    roles: Loadable<Vec<ServerRole>>,
    roles_loaded_once: bool,
    role_search: Entity<InputState>,
    selected_role: Option<String>,
    role_grants: Loadable<Vec<String>>,
    grant_action: GrantAction,
    grant_scope: GrantScopeKind,
    grant_table: Option<String>,
    grant_columns_input: Entity<InputState>,
    grant_privileges: Vec<Privilege>,
    confirm_grant: bool,
    grant_busy: bool,
    grant_status: Option<(bool, String)>,
    roles_task: Task<()>,
    grants_task: Task<()>,
    grant_exec_task: Task<()>,

    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<ServerDashboardEvent> for ServerDashboardView {}

impl Focusable for ServerDashboardView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl ServerDashboardView {
    pub fn new(
        key: WorktreeKey,
        conn: &ConnectionConfig,
        initial_tables: Vec<String>,
        services: &Services,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let engine = conn.engine;
        let access_mode = conn.access_mode;
        let connection_name = conn.name.clone();
        let search_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(if engine.data_model() == DataModel::KeyValue {
                tr("Filter by name, address, user…")
            } else {
                tr("Filter by user, db, state, host or SQL…")
            })
        });
        let search_sub = cx.subscribe_in(&search_input, window, |_, _, event, _, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        });
        let role_search =
            cx.new(|cx| InputState::new(window, cx).placeholder(tr("Filter users & roles…")));
        let role_search_sub = cx.subscribe_in(&role_search, window, |_, _, event, _, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        });
        let grant_columns_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr("col1, col2 (comma-separated)"))
        });
        let grant_cols_sub =
            cx.subscribe_in(&grant_columns_input, window, |this, _, event, _, cx| {
                if matches!(event, InputEvent::Change) {
                    this.confirm_grant = false;
                    cx.notify();
                }
            });
        let initial_grant_table = initial_tables.first().cloned();
        let sub_tab = default_sub_tab(engine);
        let selected_op = available_ops(engine).first().copied();
        let initial_scope_table = selected_op
            .filter(|op| op.scope_kind(engine) == OpScopeKind::TableOnly)
            .and_then(|_| initial_tables.first().cloned());
        // Keyspaces are no targets here, and listing them scans the database.
        let needs_tables =
            initial_tables.is_empty() && engine.data_model() != DataModel::KeyValue;

        let initial_grant_scope = if !available_privileges(engine, GrantScopeKind::Table).is_empty()
        {
            GrantScopeKind::Table
        } else {
            GrantScopeKind::Database
        };
        let initial_grant_privileges =
            prune_privileges_for_scope(engine, initial_grant_scope, &[Privilege::Select]);
        let features = engine.spec().features;
        let has_sessions = features.supports_sessions;
        let mut view = Self {
            key,
            engine,
            access_mode,
            connection_name,
            connected_user: None,
            manager: services.manager.clone(),
            runtime: services.runtime.clone(),
            focus: cx.focus_handle(),
            sub_tab,
            inspector_open: false,
            toolbar_width: Rc::default(),
            search_open: false,
            sessions: if has_sessions {
                Loadable::Loading
            } else {
                Loadable::Ready((Vec::new(), ServerMetrics::default()))
            },
            session_source: None,
            active_only: false,
            auto_refresh: false,
            search_input,
            selected_session: None,
            pending_action: None,
            action_busy: false,
            action_status: None,
            load_task: Task::ready(()),
            action_task: Task::ready(()),
            refresh_timer: Task::ready(()),
            tables: initial_tables,
            ops: available_ops(engine).to_vec(),
            ops_task: Task::ready(()),
            selected_op,
            scope_table: initial_scope_table,
            confirm_maintenance: false,
            maint_busy: false,
            maint_output: None,
            maint_task: Task::ready(()),
            tables_task: Task::ready(()),
            roles: Loadable::Ready(Vec::new()),
            roles_loaded_once: false,
            role_search,
            selected_role: None,
            role_grants: Loadable::Ready(Vec::new()),
            grant_action: GrantAction::Grant,
            grant_scope: initial_grant_scope,
            grant_table: initial_grant_table,
            grant_columns_input,
            grant_privileges: initial_grant_privileges,
            confirm_grant: false,
            grant_busy: false,
            grant_status: None,
            roles_task: Task::ready(()),
            grants_task: Task::ready(()),
            grant_exec_task: Task::ready(()),
            _subscriptions: vec![search_sub, role_search_sub, grant_cols_sub],
        };
        if has_sessions {
            view.refresh_sessions(cx);
        }
        if needs_tables {
            view.load_tables(cx);
        }
        view
    }

    /// Updates live connection metadata (e.g., if the connection becomes Read-Only).
    pub fn set_connection_meta(
        &mut self,
        name: String,
        access_mode: AccessMode,
        cx: &mut Context<Self>,
    ) {
        self.connection_name = name;
        self.access_mode = access_mode;
        if access_mode == AccessMode::ReadOnly {
            self.pending_action = None;
            self.confirm_maintenance = false;
            self.confirm_grant = false;
        }
        cx.notify();
    }

    /// The connection leads to another server or user: what the old one told is dropped, and so is
    /// each confirmation. [`Self::reconnected`] loads again.
    pub fn connection_changed(&mut self, cx: &mut Context<Self>) {
        self.load_task = Task::ready(());
        self.ops_task = Task::ready(());
        self.tables_task = Task::ready(());
        self.roles_task = Task::ready(());
        self.grants_task = Task::ready(());
        if sessions_query(self.engine).is_some() {
            self.sessions = Loadable::Loading;
        }
        self.session_source = None;
        self.selected_session = None;
        self.pending_action = None;
        self.action_status = None;
        self.confirm_maintenance = false;
        self.maint_output = None;
        self.connected_user = None;
        self.roles = Loadable::Loading;
        self.roles_loaded_once = false;
        self.selected_role = None;
        self.role_grants = Loadable::Ready(Vec::new());
        self.confirm_grant = false;
        self.grant_status = None;
        cx.emit(ServerDashboardEvent::InspectorChanged);
        cx.notify();
    }

    /// The connection has a new driver.
    pub fn reconnected(&mut self, cx: &mut Context<Self>) {
        self.refresh_sessions(cx);
        if self.sub_tab == DashboardSubTab::UsersRoles {
            self.refresh_roles(cx);
        }
    }

    /// Updates the cached table list used by the Maintenance scope picker.
    pub fn set_tables(&mut self, tables: Vec<String>, cx: &mut Context<Self>) {
        self.tables = tables;
        if let Some(op) = self.selected_op
            && op.scope_kind(self.engine) == OpScopeKind::TableOnly
            && self.scope_table.is_none()
        {
            self.scope_table = self.tables.first().cloned();
        }
        cx.notify();
    }

    pub fn is_inspector_open(&self) -> bool {
        self.inspector_open
    }

    pub fn set_inspector_open(&mut self, open: bool, cx: &mut Context<Self>) {
        if self.inspector_open != open {
            self.inspector_open = open;
            cx.notify();
        }
    }

    fn is_key_value(&self) -> bool {
        self.engine.data_model() == DataModel::KeyValue
    }

    /// `text` with SQL colors, or plain if the engine does not speak SQL.
    fn statement(&self, text: String, cx: &App) -> StyledText {
        if self.is_key_value() {
            StyledText::new(text)
        } else {
            highlighted_sql(text, cx)
        }
    }

    /// Returns the selected session's SQL inspector element for `RightDock`.
    pub fn inspector_element(&self, entity: &Entity<Self>, cx: &App) -> Option<AnyElement> {
        if self.sub_tab != DashboardSubTab::Sessions {
            return None;
        }
        let sid = self.selected_session.as_deref()?;
        let Loadable::Ready((all, _)) = &self.sessions else {
            return None;
        };
        let sel = all.iter().find(|s| s.key() == sid)?;
        let p = palette(cx);
        let mono = mono_font(cx);
        let full_sql = sel.query.clone();
        let copy_sql = full_sql.clone();
        let open_sql = full_sql.clone();
        let weak = entity.downgrade();

        let mut meta_bits = Vec::new();
        if !sel.user.is_empty() {
            meta_bits.push(sel.user.clone());
        }
        if !sel.database.is_empty() {
            meta_bits.push(sel.database.clone());
        }
        let state_text = if !sel.state.is_empty() {
            &sel.state
        } else {
            &sel.command
        };
        if !state_text.is_empty() {
            meta_bits.push(state_text.clone());
        }
        if let Some(addr) = &sel.client_addr {
            meta_bits.push(trf!("Client: {address}", address = addr));
        }
        if let Some(wait) = &sel.wait_event {
            meta_bits.push(trf!("Wait: {event}", event = wait));
        }

        let header = div()
            .flex()
            .flex_none()
            .items_center()
            .gap_2()
            .px_3()
            .py_2p5()
            .border_b_1()
            .border_color(rgb(p.border))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap_0p5()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .child(
                                div()
                                    .font_family(mono.clone())
                                    .type_role(TypeRole::SectionTitle)
                                    .text_color(rgb(p.text))
                                    .child(trf!("Session #{id}", id = sel.key())),
                            )
                            .when(sel.is_self, |d| {
                                d.child(pill(
                                    tr("self"),
                                    None,
                                    p.accent,
                                    with_alpha(p.accent, COUNT_CHIP_ALPHA),
                                ))
                            }),
                    )
                    .when(!meta_bits.is_empty(), |d| {
                        d.child(
                            div()
                                .truncate()
                                .type_role(TypeRole::Secondary)
                                .text_color(rgb(p.muted))
                                .child(meta_bits.join(" · ")),
                        )
                    }),
            )
            .child(
                div()
                    .font_family(mono.clone())
                    .type_role(TypeRole::Secondary)
                    .text_color(rgb(p.muted))
                    .flex_none()
                    .child(format_duration(sel.duration_secs)),
            );

        let body = div()
            .id("sd-inspector-sql")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .px_3()
            .py_2p5()
            .font_family(mono)
            .text_size(px(mono_font_size(cx)))
            .child(if full_sql.trim().is_empty() {
                div()
                    .text_color(rgb(p.muted))
                    .child(tr("(no active query text)"))
                    .into_any_element()
            } else {
                self.statement(full_sql, cx).into_any_element()
            });

        let has_sql = !open_sql.trim().is_empty();
        // A key-value session has details here, not a statement that could run.
        let is_statement = !self.is_key_value();
        let copy_label = if is_statement { tr("Copy SQL") } else { tr("Copy details") };
        let footer = div()
            .flex_none()
            .px_3()
            .py_2p5()
            .border_t_1()
            .border_color(rgb(p.border))
            .flex()
            .items_center()
            .gap_1p5()
            .child(
                ghost_button("sd-ins-copy-sql", copy_label, Some(IconName::Copy))
                    .flex_1()
                    .disabled(!has_sql)
                    .on_click(move |_, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(copy_sql.clone()));
                    }),
            )
            .when(is_statement, |d| {
                d.child(
                    primary_button("sd-ins-open-query", tr("Open in Query"), Some(IconName::SquareCode))
                        .flex_1()
                        .disabled(!has_sql)
                        .on_click(move |_, _, cx| {
                            let sql = open_sql.clone();
                            weak.update(cx, |_, cx| {
                                cx.emit(ServerDashboardEvent::OpenInQuery(sql));
                            })
                            .ok();
                        }),
                )
            });

        Some(
            div()
                .id("sd-inspector")
                .size_full()
                .flex()
                .flex_col()
                .type_role(TypeRole::Secondary)
                .child(header)
                .child(body)
                .child(footer)
                .into_any_element(),
        )
    }

    fn load_tables(&mut self, cx: &mut Context<Self>) {
        let manager = self.manager.clone();
        let (conn, db) = (self.key.connection_id.clone(), self.key.database.clone());
        let job = self.runtime.spawn(async move {
            let driver = manager.driver(&conn).await?;
            let schema = driver.get_schema(&db, None).await?;
            let tables: Vec<String> = schema
                .objects
                .into_iter()
                .filter(|o| {
                    o.kind.eq_ignore_ascii_case("table")
                        || o.kind.eq_ignore_ascii_case("base table")
                        || o.kind.eq_ignore_ascii_case("collection")
                })
                .map(|o| match o.schema {
                    Some(s) if !s.is_empty() => format!("{s}.{}", o.name),
                    _ => o.name,
                })
                .collect();
            Ok::<_, LoadError>(tables)
        });
        self.tables_task = cx.spawn(async move |this, cx| {
            if let Ok(Ok(tables)) = job.await {
                this.update(cx, |view, cx| view.set_tables(tables, cx)).ok();
            }
        });
    }

    /// Hides the operations that the server does not have.
    fn load_ops(&mut self, cx: &mut Context<Self>) {
        let (manager, conn) = (self.manager.clone(), self.key.connection_id.clone());
        let job = self.runtime.spawn(async move {
            let driver = manager.driver(&conn).await.ok()?;
            driver.kv_capabilities().await.ok()
        });
        self.ops_task = cx.spawn(async move |this, cx| {
            if let Ok(Some(server)) = job.await {
                this.update(cx, |view, cx| {
                    view.ops = ops_of_server(view.engine, &server);
                    if view.selected_op.is_some_and(|op| !view.ops.contains(&op))
                        && let Some(&first) = view.ops.first()
                    {
                        view.select_maintenance_op(first, cx);
                    }
                    cx.notify();
                })
                .ok();
            }
        });
    }

    /// Refreshes active sessions and summary metrics off the UI thread.
    pub fn refresh_sessions(&mut self, cx: &mut Context<Self>) {
        let Some(sess_sql) = sessions_query(self.engine) else {
            return;
        };
        if self.is_key_value() {
            self.load_ops(cx);
        }
        let metrics_sql = metrics_query(self.engine);
        let status_sql = optional_status_query(self.engine);
        let engine = self.engine;
        let manager = self.manager.clone();
        let (conn, db) = (self.key.connection_id.clone(), self.key.database.clone());
        if matches!(self.sessions, Loadable::Failed(_)) {
            self.sessions = Loadable::Loading;
            cx.notify();
        }
        let job = self.runtime.spawn(async move {
            let driver = manager.driver(&conn).await?;
            let source = SessionSource::new(&driver, &db);
            let sess_res = driver.execute_read(&db, sess_sql, Some(200)).await?;
            let sessions = parse_sessions(engine, &sess_res);
            let primary = match metrics_sql {
                Some(sql) => driver.execute_read(&db, sql, metrics_row_limit(engine)).await.ok(),
                None => None,
            };
            let status = match status_sql {
                Some(sql) => driver.execute_read(&db, sql, Some(16)).await.ok(),
                None => None,
            };
            let metrics = parse_metrics(engine, &sessions, primary.as_ref(), status.as_ref());
            Ok::<_, LoadError>(((sessions, metrics), source))
        });
        self.load_task = cx.spawn(async move |this, cx| {
            let result = job
                .await
                .unwrap_or_else(|e| Err(LoadError::Other(trf!("background task failed: {err}", err = e))));
            this.update(cx, |view, cx| {
                if result.is_err() && view.auto_refresh {
                    // Stop polling on error instead of hammering a failing server.
                    view.auto_refresh = false;
                    view.refresh_timer = Task::ready(());
                }
                let (listed, source) = result.map_or_else(
                    |error| (Err(error), None),
                    |(listed, source)| (Ok(listed), Some(source)),
                );
                view.sessions = listed.into();
                view.session_source = source;
                cx.emit(ServerDashboardEvent::InspectorChanged);
                cx.notify();
            })
            .ok();
        });
    }

    fn set_auto_refresh(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.auto_refresh = enabled;
        if !enabled {
            self.refresh_timer = Task::ready(());
            cx.notify();
            return;
        }
        self.refresh_sessions(cx);
        self.refresh_timer = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(AUTO_REFRESH_INTERVAL).await;
                let keep_going = this
                    .update(cx, |view, cx| {
                        if !view.auto_refresh {
                            return false;
                        }
                        if view.sub_tab == DashboardSubTab::Sessions && !view.action_busy {
                            view.refresh_sessions(cx);
                        }
                        true
                    })
                    .unwrap_or(false);
                if !keep_going {
                    break;
                }
            }
        });
        cx.notify();
    }

    fn request_session_action(
        &mut self,
        id: &str,
        is_self: bool,
        action: SessionAction,
        cx: &mut Context<Self>,
    ) {
        if let Err(msg) = check_session_action(self.access_mode, is_self) {
            self.action_status = Some((false, msg.into()));
            self.pending_action = None;
            cx.notify();
            return;
        }
        let Some(sql) = build_session_action_sql(self.engine, action, id) else {
            return;
        };
        let Some(source) = self.session_source.clone() else {
            return;
        };
        self.pending_action = Some((id.to_string(), action, sql, source));
        self.action_status = None;
        cx.notify();
    }

    fn execute_pending_session_action(&mut self, cx: &mut Context<Self>) {
        if self.action_busy {
            return;
        }
        let Some((id, action, sql, source)) = self.pending_action.take() else {
            return;
        };
        if let Err(msg) = check_session_action(self.access_mode, false) {
            self.action_status = Some((false, msg.into()));
            cx.notify();
            return;
        }
        self.action_busy = true;
        self.action_status = None;
        let manager = self.manager.clone();
        let (conn, db) = (self.key.connection_id.clone(), self.key.database.clone());
        let (engine, id_run) = (self.engine, id.clone());
        let job = self.runtime.spawn(async move {
            let driver = manager.driver(&conn).await?;
            source.check(&driver, &db).await?;
            let reply = driver.execute_write(&db, &sql).await?;
            Ok::<_, LoadError>(session_action_problem(engine, &id_run, &reply))
        });
        self.action_task = cx.spawn(async move |this, cx| {
            let result = job
                .await
                .unwrap_or_else(|e| Err(LoadError::Other(trf!("background task failed: {err}", err = e))));
            this.update(cx, |view, cx| {
                view.action_busy = false;
                match result {
                    Ok(problem) => {
                        view.action_status = Some(match problem {
                            None => (
                                true,
                                match action {
                                    SessionAction::CancelQuery => {
                                        trf!("Cancel query sent for session {id}.", id = id)
                                    }
                                    SessionAction::TerminateSession => {
                                        trf!("Terminate session sent for session {id}.", id = id)
                                    }
                                },
                            ),
                            Some(problem) => (false, problem),
                        });
                        view.refresh_sessions(cx);
                    }
                    Err(e) => {
                        view.action_status = Some((false, e.to_string()));
                        view.refresh_sessions(cx);
                    }
                }
                cx.notify();
            })
            .ok();
        });
        cx.notify();
    }

    fn current_maintenance_scope(&self) -> MaintenanceScope {
        let Some(op) = self.selected_op else {
            return MaintenanceScope::Database;
        };
        match op.scope_kind(self.engine) {
            OpScopeKind::DatabaseOnly => MaintenanceScope::Database,
            OpScopeKind::TableOnly | OpScopeKind::DatabaseOrTable => match &self.scope_table {
                Some(t) if !t.trim().is_empty() => MaintenanceScope::Table(t.clone()),
                _ => MaintenanceScope::Database,
            },
        }
    }

    fn current_maintenance_sql(&self) -> Result<String, String> {
        let Some(op) = self.selected_op else {
            return Err(tr("No maintenance operations available for this engine.").into());
        };
        build_maintenance_sql(
            self.engine,
            op,
            &self.current_maintenance_scope(),
            &self.key.database,
        )
    }

    fn select_maintenance_op(&mut self, op: MaintenanceOp, cx: &mut Context<Self>) {
        self.selected_op = Some(op);
        self.confirm_maintenance = false;
        self.maint_output = None;
        match op.scope_kind(self.engine) {
            OpScopeKind::DatabaseOnly => self.scope_table = None,
            OpScopeKind::TableOnly => {
                if self.scope_table.is_none() {
                    self.scope_table = self.tables.first().cloned();
                }
            }
            OpScopeKind::DatabaseOrTable => {}
        }
        cx.notify();
    }

    fn run_maintenance(&mut self, cx: &mut Context<Self>) {
        if self.maint_busy {
            return;
        }
        let Some(op) = self.selected_op else {
            return;
        };
        if let Err(msg) = check_maintenance_access(self.access_mode, op) {
            self.maint_output = Some(Err(msg.into()));
            self.confirm_maintenance = false;
            cx.notify();
            return;
        }
        let sql = match self.current_maintenance_sql() {
            Ok(s) => s,
            Err(e) => {
                self.maint_output = Some(Err(e));
                self.confirm_maintenance = false;
                cx.notify();
                return;
            }
        };
        self.confirm_maintenance = false;
        self.maint_busy = true;
        self.maint_output = None;
        let read_only = op.is_read_only();
        let manager = self.manager.clone();
        let (conn, db) = (self.key.connection_id.clone(), self.key.database.clone());
        let engine = self.engine;
        let job = self.runtime.spawn(async move {
            let started = Instant::now();
            let driver = manager.driver(&conn).await?;
            let mut rows = Vec::new();
            let mut reply = None;
            if read_only {
                let res = driver.execute_read(&db, &sql, Some(MAX_OUTPUT_ROWS)).await?;
                rows = format_maintenance_output(engine, op, &res);
            } else {
                let res = driver.execute_write(&db, &sql).await?;
                if op.runs_in_background() {
                    // The server's own words: it says whether the work started or has to wait.
                    let (title, lines) =
                        background_reply(format_maintenance_output(engine, op, &res));
                    (reply, rows) = (Some(title), lines);
                }
            }
            let title = reply
                .unwrap_or_else(|| trf!("Completed in {duration} ms", duration = started.elapsed().as_millis()));
            Ok::<_, LoadError>(MaintenanceResult { sql, title, rows })
        });
        self.maint_task = cx.spawn(async move |this, cx| {
            let result = job
                .await
                .unwrap_or_else(|e| Err(LoadError::Other(trf!("background task failed: {err}", err = e))));
            this.update(cx, |view, cx| {
                view.maint_busy = false;
                view.maint_output = Some(result.map_err(|e| e.to_string()));
                cx.notify();
            })
            .ok();
        });
        cx.notify();
    }

    // --------------------------------------------------------- users & roles

    fn refresh_roles(&mut self, cx: &mut Context<Self>) {
        self.load_roles(None, cx);
    }

    /// Reads the users again. `change` tells how a grant or revoke ended. It stays visible, and so
    /// does the old list until the new one is there.
    fn load_roles(&mut self, change: Option<(bool, String)>, cx: &mut Context<Self>) {
        let Some(sql) = roles_query(self.engine) else {
            return;
        };
        self.roles_loaded_once = true;
        if change.is_none() {
            self.roles = Loadable::Loading;
        }
        let manager = self.manager.clone();
        let (conn, db, engine) = (
            self.key.connection_id.clone(),
            self.key.database.clone(),
            self.engine,
        );
        let fallback_sql = fallback_roles_query(self.engine);
        let job = self.runtime.spawn(async move {
            let driver = manager.driver(&conn).await?;
            let res = match driver.execute_read(&db, sql, None).await {
                Ok(res) => res,
                Err(primary_err) => match fallback_sql {
                    Some(fb) => driver.execute_read(&db, fb, None).await?,
                    None => return Err(primary_err.into()),
                },
            };
            let connected = match connected_user_query(engine) {
                // The server may refuse to tell.
                Some(sql) => driver.execute_read(&db, sql, None).await.ok(),
                None => None,
            };
            let connected = connected.and_then(|res| parse_connected_user(engine, &res));
            Ok::<_, LoadError>((parse_roles(engine, &res), connected))
        });
        self.roles_task = cx.spawn(async move |this, cx| {
            let res = job
                .await
                .unwrap_or_else(|e| Err(LoadError::Other(trf!("background task failed: {err}", err = e))));
            this.update(cx, |view, cx| {
                match res {
                    Ok((list, connected)) => {
                        view.connected_user = connected;
                        let first_role = list.first().cloned();
                        let keep_selected = view
                            .selected_role
                            .as_ref()
                            .is_some_and(|k| list.iter().any(|r| r.key() == *k));
                        view.roles = Loadable::Ready(list);
                        if !keep_selected {
                            if let Some(first) = first_role {
                                view.select_role(first, cx);
                                view.grant_status = change;
                            } else {
                                view.selected_role = None;
                                view.role_grants = Loadable::Ready(Vec::new());
                            }
                        } else if let Some(role) = view.active_role() {
                            view.refresh_role_grants(&role, cx);
                        }
                    }
                    Err(e) => {
                        view.roles = Loadable::Failed(match (view.users_error(e), change) {
                            (LoadError::Other(e), Some((_, change))) => {
                                LoadError::Other(format!("{e} ({change})"))
                            }
                            (e, _) => e,
                        });
                    }
                }
                cx.notify();
            })
            .ok();
        });
        cx.notify();
    }

    fn users_error(&self, error: LoadError) -> LoadError {
        match error {
            LoadError::Other(text) => LoadError::Other(users_error(self.engine, text)),
            host_key => host_key,
        }
    }

    fn active_role(&self) -> Option<ServerRole> {
        let key = self.selected_role.as_deref()?;
        match &self.roles {
            Loadable::Ready(list) => list.iter().find(|r| r.key() == key).cloned(),
            _ => None,
        }
    }

    fn select_role(&mut self, role: ServerRole, cx: &mut Context<Self>) {
        self.selected_role = Some(role.key());
        self.confirm_grant = false;
        self.grant_status = None;
        self.refresh_role_grants(&role, cx);
        cx.notify();
    }

    fn refresh_role_grants(&mut self, role: &ServerRole, cx: &mut Context<Self>) {
        let Some(sql) = role_grants_query(self.engine, role, &self.key.database) else {
            self.role_grants = Loadable::Ready(Vec::new());
            return;
        };
        self.role_grants = Loadable::Loading;
        let manager = self.manager.clone();
        let (conn, db, engine) = (
            self.key.connection_id.clone(),
            self.key.database.clone(),
            self.engine,
        );
        let job = self.runtime.spawn(async move {
            let driver = manager.driver(&conn).await?;
            let res = driver.execute_read(&db, &sql, None).await?;
            Ok::<_, LoadError>(parse_role_grants(engine, &res))
        });
        self.grants_task = cx.spawn(async move |this, cx| {
            let res = job
                .await
                .unwrap_or_else(|e| Err(LoadError::Other(trf!("background task failed: {err}", err = e))));
            this.update(cx, |view, cx| {
                view.role_grants = match res {
                    Ok(lines) => Loadable::Ready(lines),
                    Err(e) => Loadable::Failed(view.users_error(e)),
                };
                cx.notify();
            })
            .ok();
        });
    }

    fn current_grant_sql(&self, cx: &App) -> Result<String, String> {
        let role = self
            .active_role()
            .ok_or_else(|| tr("Select a user or role first.").to_string())?;
        let table = self
            .grant_table
            .as_deref()
            .or_else(|| self.tables.first().map(String::as_str));
        let cols = self.grant_columns_input.read(cx).value();
        build_grant_sql(
            self.engine,
            self.grant_action,
            &role,
            self.grant_scope,
            &self.key.database,
            table,
            &cols,
            &self.grant_privileges,
        )
    }

    fn run_grant_sql(&mut self, cx: &mut Context<Self>) {
        if self.grant_busy {
            return;
        }
        if let Err(msg) = check_grant_access(self.access_mode) {
            self.grant_status = Some((false, msg.into()));
            self.confirm_grant = false;
            cx.notify();
            return;
        }
        let sql = match self.current_grant_sql(cx) {
            Ok(s) => s,
            Err(e) => {
                self.grant_status = Some((false, e));
                self.confirm_grant = false;
                cx.notify();
                return;
            }
        };
        self.confirm_grant = false;
        self.grant_busy = true;
        self.grant_status = None;
        let manager = self.manager.clone();
        let (conn, db) = (self.key.connection_id.clone(), self.key.database.clone());
        let engine = self.engine;
        let role_name = self.active_role().map(|role| role.name).unwrap_or_default();
        let check = self.active_role().and_then(|role| role_check_query(engine, &role));
        let sql_run = sql.clone();
        let job = self.runtime.spawn(async move {
            let driver = manager.driver(&conn).await?;
            if let Some(check) = check {
                let reply = driver.execute_read(&db, &check, None).await?;
                if !role_exists(engine, &reply) {
                    return Ok(Some(missing_role_text(engine, &role_name, &reply)));
                }
            }
            driver.execute_write(&db, &sql_run).await?;
            Ok::<_, LoadError>(None)
        });
        self.grant_exec_task = cx.spawn(async move |this, cx| {
            let res = job
                .await
                .unwrap_or_else(|e| Err(LoadError::Other(trf!("background task failed: {err}", err = e))));
            this.update(cx, |view, cx| {
                view.grant_busy = false;
                match res {
                    Ok(refused) => {
                        let changed = refused.is_none();
                        let status = (changed, refused.unwrap_or(trf!("Executed: {sql}", sql = sql)));
                        view.grant_status = Some(status.clone());
                        if !changed || grants_change_roles(engine) {
                            view.load_roles(Some(status), cx);
                        } else if let Some(role) = view.active_role() {
                            view.refresh_role_grants(&role, cx);
                        }
                    }
                    Err(e) => {
                        let status = (false, e.to_string());
                        view.grant_status = Some(status.clone());
                        // It worked on some nodes of a cluster, or nobody knows.
                        if status.1.contains(MAYBE_SAVED) && grants_change_roles(engine) {
                            view.load_roles(Some(status), cx);
                        }
                    }
                }
                cx.notify();
            })
            .ok();
        });
        cx.notify();
    }

    // ---------------------------------------------------------------- rendering

    /// The dashboard's controls for its pane header: the section switch, Refresh, Inspector and
    /// `⋯`. Active-only, Auto-refresh and the read-only pill sit inline while the pane is wide
    /// enough; what does not fit (down to the switch itself) folds into `⋯`, which also holds Find.
    pub fn header_controls(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let p = palette(cx);
        let p = &p;
        let features = self.engine.spec().features;
        let has_sessions = features.supports_sessions;
        let sub_tab = self.sub_tab;
        let is_loading = matches!(self.sessions, Loadable::Loading);

        let tabs: Vec<(&'static str, &'static str, DashboardSubTab)> = has_sessions
            .then_some(("sd-tab-sessions", tr("Sessions"), DashboardSubTab::Sessions))
            .into_iter()
            .chain([("sd-tab-maintenance", tr("Maintenance"), DashboardSubTab::Maintenance)])
            .chain(
                features
                    .supports_users_roles
                    .then_some(("sd-tab-users", tr("Users & Roles"), DashboardSubTab::UsersRoles)),
            )
            .collect();
        let seg = |id: &'static str, label: &'static str, tab: DashboardSubTab| {
            MantaButton::new(id)
                .label(label)
                .ghost()
                .size(ButtonSize::Compact)
                .selected(sub_tab == tab)
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.set_sub_tab(tab, cx);
                }))
        };
        let switch_items: Vec<_> = tabs.iter().map(|&(id, label, tab)| seg(id, label, tab)).collect();

        let measured = f32::from(self.toolbar_width.get());
        let pane_px = if measured > 0.0 { measured } else { 800.0 };
        let is_read_only = self.access_mode == AccessMode::ReadOnly;
        let present: Vec<SdControl> = match sub_tab {
            DashboardSubTab::Sessions => vec![
                SdControl::Switch,
                SdControl::Refresh,
                SdControl::Inspector,
                SdControl::ActiveOnly,
                SdControl::AutoRefresh,
            ],
            DashboardSubTab::UsersRoles => vec![SdControl::Switch, SdControl::Refresh],
            DashboardSubTab::Maintenance => vec![SdControl::Switch],
        }
        .into_iter()
        .chain(is_read_only.then_some(SdControl::ReadOnly))
        .collect();
        let (inline, overflow) = sd_header_partition(pane_px, &present, tabs.len());
        let is_inline = |kind: SdControl| inline.contains(&kind);
        let is_overflow = |kind: SdControl| overflow.contains(&kind);
        let overflow_switch = is_overflow(SdControl::Switch);
        let overflow_refresh = is_overflow(SdControl::Refresh);
        let overflow_inspector = is_overflow(SdControl::Inspector);
        let overflow_active_only = is_overflow(SdControl::ActiveOnly);
        let overflow_auto_refresh = is_overflow(SdControl::AutoRefresh);
        let overflow_read_only = is_overflow(SdControl::ReadOnly);

        let active_only = self.active_only;
        let auto_refresh = self.auto_refresh;
        let inspector_open = self.inspector_open;
        let search_open = self.search_open;
        let loading_roles = matches!(self.roles, Loadable::Loading);
        let place = format!("{} · {}", self.connection_name, self.key.database);
        let weak_more = cx.entity().downgrade();
        let tab_menu: Vec<(&'static str, DashboardSubTab)> =
            tabs.iter().map(|&(_, label, tab)| (label, tab)).collect();
        let more_menu = icon_button("sd-more-actions", IconName::Ellipsis, tr("More actions"))
            .size(ButtonSize::IconSm)
            .flex_none()
            .dropdown_menu_with_anchor(Anchor::TopRight, move |mut menu, _, _| {
                if overflow_switch {
                    for &(label, tab) in &tab_menu {
                        let w = weak_more.clone();
                        menu = menu.item(
                            MenuItem::new(label)
                                .checked(sub_tab == tab)
                                .on_click(move |_, _, cx| {
                                    w.update(cx, |this, cx| this.set_sub_tab(tab, cx)).ok();
                                }),
                        );
                    }
                    menu = menu.separator();
                }
                if sub_tab != DashboardSubTab::Maintenance {
                    let w = weak_more.clone();
                    menu = menu.item(
                        MenuItem::new(if sub_tab == DashboardSubTab::Sessions {
                            tr("Find Sessions")
                        } else {
                            tr("Find Roles")
                        })
                        .icon(IconName::Search)
                        .checked(search_open)
                        .on_click(move |_, window, cx| {
                            w.update(cx, |this, cx| {
                                this.search_open = !this.search_open;
                                cx.notify();
                                if this.search_open {
                                    cx.on_next_frame(window, |this, window, cx| {
                                        let input = match this.sub_tab {
                                            DashboardSubTab::UsersRoles => &this.role_search,
                                            _ => &this.search_input,
                                        };
                                        input.focus_handle(cx).focus(window, cx)
                                    });
                                }
                            })
                            .ok();
                        }),
                    );
                }
                if overflow_refresh {
                    let w = weak_more.clone();
                    menu = menu.item(
                        MenuItem::new(if sub_tab == DashboardSubTab::Sessions {
                            tr("Refresh Sessions")
                        } else {
                            tr("Refresh Roles")
                        })
                        .icon(IconName::RefreshCw)
                        .disabled(is_loading || loading_roles)
                        .on_click(move |_, _, cx| {
                            w.update(cx, |this, cx| {
                                if this.sub_tab == DashboardSubTab::UsersRoles {
                                    this.refresh_roles(cx)
                                } else {
                                    this.refresh_sessions(cx)
                                }
                            })
                            .ok();
                        }),
                    );
                }
                if overflow_inspector {
                    let w = weak_more.clone();
                    menu = menu.item(
                        MenuItem::new(tr("Inspector"))
                            .icon(IconName::PanelRight)
                            .checked(inspector_open)
                            .on_click(move |_, _, cx| {
                                w.update(cx, |_, cx| {
                                    cx.emit(ServerDashboardEvent::ToggleInspector)
                                })
                                .ok();
                            }),
                    );
                }
                if overflow_active_only {
                    let w = weak_more.clone();
                    menu = menu.item(
                        MenuItem::new(tr("Active only"))
                            .checked(active_only)
                            .on_click(move |_, _, cx| {
                                w.update(cx, |this, cx| {
                                    this.active_only = !this.active_only;
                                    cx.notify();
                                })
                                .ok();
                            }),
                    );
                }
                if overflow_auto_refresh {
                    let w = weak_more.clone();
                    menu = menu.item(
                        MenuItem::new(tr("Auto-refresh (5s)"))
                            .checked(auto_refresh)
                            .on_click(move |_, _, cx| {
                                w.update(cx, |this, cx| {
                                    this.set_auto_refresh(!this.auto_refresh, cx);
                                })
                                .ok();
                            }),
                    );
                }
                if overflow_read_only {
                    menu = menu.item(MenuItem::new(tr("Read-only connection")).disabled(true));
                }
                menu.separator().item(MenuItem::new(place.clone()).disabled(true))
            });

        // Not shrinkable: the header's controls box is right-aligned, so any overflow spills off
        // its left and `⋯` (last) stays visible.
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap_2()
            .when(is_inline(SdControl::Switch), |d| {
                d.child(segmented_switch(p, switch_items))
            })
            .when(is_inline(SdControl::ActiveOnly), |d| {
                d.child(
                    MantaSwitch::new("sd-active-only")
                        .checked(self.active_only)
                        .label(tr("Active only"))
                        .on_click(cx.listener(|this, checked: &bool, _, cx| {
                            this.active_only = *checked;
                            cx.notify();
                        })),
                )
            })
            .when(is_inline(SdControl::AutoRefresh), |d| {
                d.child(
                    MantaSwitch::new("sd-auto-refresh")
                        .checked(self.auto_refresh)
                        .label(tr("Auto 5s"))
                        .on_click(cx.listener(|this, checked: &bool, _, cx| {
                            this.set_auto_refresh(*checked, cx);
                        })),
                )
            })
            .when(is_inline(SdControl::ReadOnly), |d| {
                d.child(pill(tr("Read-only"), None, p.warning, with_alpha(p.warning, 0.14)))
            })
            .when(is_inline(SdControl::Refresh), |d| {
                d.child(match sub_tab {
                    DashboardSubTab::UsersRoles => {
                        icon_button("sd-roles-refresh", IconName::RefreshCw, tr("Refresh roles"))
                            .size(ButtonSize::IconSm)
                            .flex_none()
                            .loading(loading_roles)
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.refresh_roles(cx);
                            }))
                    }
                    _ => icon_button("sd-refresh", IconName::RefreshCw, tr("Refresh sessions"))
                        .size(ButtonSize::IconSm)
                        .flex_none()
                        .loading(is_loading)
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.refresh_sessions(cx);
                        })),
                })
            })
            .when(is_inline(SdControl::Inspector), |d| {
                d.child(
                    icon_button("sd-toggle-inspector", IconName::PanelRight, tr("Toggle Inspector"))
                        .size(ButtonSize::IconSm)
                        .flex_none()
                        .selected(self.inspector_open)
                        .on_click(cx.listener(|_, _: &ClickEvent, _, cx| {
                            cx.emit(ServerDashboardEvent::ToggleInspector);
                        })),
                )
            })
            .child(more_menu)
            .into_any_element()
    }

    fn set_sub_tab(&mut self, tab: DashboardSubTab, cx: &mut Context<Self>) {
        if self.sub_tab != tab {
            self.sub_tab = tab;
            if tab == DashboardSubTab::UsersRoles && !self.roles_loaded_once {
                self.refresh_roles(cx);
            }
            cx.emit(ServerDashboardEvent::InspectorChanged);
            cx.notify();
        }
    }

    /// The find strip under the header: shown after Find is chosen or while a filter is typed.
    fn render_search_strip(&self, p: &Palette, cx: &mut Context<Self>) -> Option<Div> {
        let input = match self.sub_tab {
            DashboardSubTab::Sessions => &self.search_input,
            DashboardSubTab::UsersRoles => &self.role_search,
            DashboardSubTab::Maintenance => return None,
        };
        let typed = !input.read(cx).value().is_empty();
        (self.search_open || typed).then(|| {
            sub_strip_frame(p).child(
                div()
                    .w(px(260.))
                    .min_w(px(96.))
                    .child(Input::new(input).manta_input(InputSize::Regular)),
            )
        })
    }

    fn render_sessions(&self, p: &Palette, cx: &mut Context<Self>) -> Div {
        let search = self.search_input.read(cx).value().to_string();
        let read_only = self.access_mode == AccessMode::ReadOnly;
        let density = current_ui_prefs(cx).grid_density;
        let mono_px = mono_font_size(cx);
        let gm = density.metrics(mono_px, ui_scale_factor(cx));
        let row_h = gm.row_height;
        let mono_sz = gm.mono_px;

        let mut root = div().flex().flex_col().flex_1().min_h_0();

        if let Some((id, action, sql, _)) = &self.pending_action {
            let sql_text = sql.clone();
            let title = match action {
                SessionAction::CancelQuery => trf!("Cancel query #{id}?", id = id),
                SessionAction::TerminateSession => trf!("Terminate session #{id}?", id = id),
            };
            let confirm_bar = div()
                .flex()
                .flex_none()
                .items_center()
                .gap_3()
                .px_4()
                .py_2()
                .bg(rgb(composite(p.danger, 0.10, p.bg)))
                .border_b_1()
                .border_color(rgb(p.danger))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w_0()
                        .gap_1()
                        .child(
                            div()
                                .type_role(TypeRole::Body)
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(p.danger))
                                .child(title),
                        )
                        .child(
                            div()
                                .font_family(mono_font(cx))
                                .text_size(px(mono_px))
                                .text_color(rgb(p.text))
                                .truncate()
                                .child(sql_text),
                        ),
                )
                .child(
                    ghost_button("sd-cancel-confirm", tr("Cancel"), None).on_click(cx.listener(
                        |this, _: &ClickEvent, _, cx| {
                            this.pending_action = None;
                            cx.notify();
                        },
                    )),
                )
                .child(
                    danger_button("sd-exec-confirm", action.verb(), None)
                        .loading(self.action_busy)
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.execute_pending_session_action(cx);
                        })),
                );
            root = root.child(confirm_bar);
        } else if let Some((ok, msg)) = &self.action_status {
            let tone = if *ok { p.success } else { p.danger };
            root = root.child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap_2()
                    .px_4()
                    .py_1()
                    .bg(rgb(composite(tone, 0.10, p.bg)))
                    .border_b_1()
                    .border_color(rgb(p.border))
                    .child(
                        div()
                            .flex_1()
                            .type_role(TypeRole::Secondary)
                            .text_color(rgb(tone))
                            .child(msg.clone()),
                    )
                    .child(ghost_button("sd-dismiss-status", tr("Dismiss"), None).on_click(
                        cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.action_status = None;
                            cx.notify();
                        }),
                    )),
            );
        }

        match &self.sessions {
            Loadable::Loading => root.child(empty_state(p, tr("Loading sessions…"))),
            Loadable::Failed(err) => root.child(error_state(
                trf!("Could not load server sessions: {err}", err = err),
                "sd-retry-sessions",
                cx.listener(|this, _: &ClickEvent, _, cx| {
                    this.refresh_sessions(cx);
                }),
                cx,
            )),
            Loadable::Ready((all, metrics)) => {
                let mut filtered = filter_sessions(all, self.active_only, &search);
                let cut_note = cut_sessions(&mut filtered);
                let has_nodes = all.iter().any(|s| s.node.is_some());
                let key_value = self.is_key_value();
                // Redis numbers every client since its start.
                let id_width = px(if key_value { 120. } else { 72. });
                let actions_width = px(if key_value { 64. } else { 152. });
                let place_width = px(if has_nodes { 170. } else { 110. });
                let mono = mono_font(cx);

                let metric_item = |label: &str, value: String, value_color: u32| {
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap_1p5()
                        .type_role(TypeRole::Secondary)
                        .child(div().text_color(rgb(p.muted)).child(format!("{label}:")))
                        .child(
                            div()
                                .font_family(mono.clone())
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(value_color))
                                .child(value),
                        )
                };

                let mut metrics_strip = sub_strip_frame(p)
                    .w_full()
                    .min_w_0()
                    .overflow_hidden()
                    .gap_4()
                    // Redis has more metrics than a narrow pane can show in one line.
                    .when(key_value, |d| d.h_auto().flex_wrap().gap_y_1().py_2())
                    .child(metric_item(
                        tr("Active"),
                        metrics.active_connections.to_string(),
                        p.accent,
                    ))
                    .child(metric_item(
                        tr("Connections"),
                        match metrics.max_connections {
                            Some(max) => format!("{} / {max}", metrics.total_connections),
                            None => metrics.total_connections.to_string(),
                        },
                        p.text,
                    ));
                if let Some(up) = metrics.uptime_secs {
                    metrics_strip = metrics_strip.child(metric_item(
                        tr("Uptime"),
                        format_uptime(up),
                        p.text,
                    ));
                }
                for (label, value) in &metrics.extra {
                    metrics_strip =
                        metrics_strip.child(metric_item(label, value.clone(), p.text));
                }
                if let Some(ver) = &metrics.server_version {
                    metrics_strip = metrics_strip.child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .justify_end()
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .font_family(mono.clone())
                                    .type_role(TypeRole::Secondary)
                                    .text_color(rgb(p.muted))
                                    .child(ver.clone()),
                            ),
                    );
                }

                let table_header = div()
                    .h(px(gm.header_height))
                    .min_w(px(740.))
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap_2()
                    .px_3()
                    .bg(rgb(p.thead))
                    .border_b_1()
                    .border_color(rgb(p.border))
                    .type_role(TypeRole::ColHeader)
                    .text_color(rgb(p.text))
                    .child(div().w(id_width).child("ID"))
                    .child(div().w(px(110.)).child(tr("User")))
                    // A cluster has only one database.
                    .child(match has_nodes {
                        true => div().w(place_width).child(tr("Node")),
                        false => div().w(place_width).child(tr("Database")),
                    })
                    .child(div().w(px(110.)).child(tr("State")))
                    .child(div().w(px(76.)).child(if key_value { tr("Age") } else { tr("Duration") }))
                    .child(div().flex_1().min_w_0().child(if key_value { tr("Client") } else { tr("Query") }))
                    .child(div().w(actions_width).text_right().child(tr("Actions")));

                let mut rows_col = div()
                    .id("sd-session-rows")
                    .min_w(px(740.))
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0();

                if filtered.is_empty() {
                    rows_col = rows_col.child(empty_state(p, tr("No matching sessions.")));
                } else {
                    for (idx, s) in filtered.into_iter().enumerate() {
                        let sid = s.key();
                        let is_self = s.is_self;
                        let is_selected =
                            self.selected_session.as_deref() == Some(sid.as_str());
                        let state_text = if !s.state.is_empty() {
                            s.state.clone()
                        } else {
                            s.command.clone()
                        };
                        let state_color = if s.is_active { p.success } else { p.muted };
                        let row_bg = if is_selected {
                            rgb(p.selected)
                        } else if row_is_zebra(idx) {
                            rgb(p.zebra)
                        } else {
                            rgb(p.bg)
                        };
                        let query_preview = if s.query.trim().is_empty() {
                            "—".to_string()
                        } else {
                            preview_sql(&s.query, MAX_PREVIEW_CHARS)
                        };
                        let id_label = if is_self {
                            trf!("{id} (self)", id = s.id)
                        } else {
                            s.id.clone()
                        };
                        let refusal = s.action_refusal();
                        let disable_actions =
                            read_only || is_self || self.action_busy || refusal.is_some();
                        let sid_row = sid.clone();
                        let sid_cancel = s.id.clone();
                        let sid_kill = s.id.clone();

                        rows_col = rows_col.child(
                            div()
                                .id(SharedString::from(format!("sd-row-{sid}")))
                                .h(px(row_h))
                                .flex()
                                .flex_none()
                                .items_center()
                                .gap_2()
                                .px_3()
                                .border_b_1()
                                .border_color(rgb(p.grid_line))
                                .bg(row_bg)
                                .hover(|st| st.bg(rgb(p.hover)))
                                .cursor_pointer()
                                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                    this.selected_session =
                                        if this.selected_session.as_deref() == Some(sid_row.as_str())
                                        {
                                            None
                                        } else {
                                            Some(sid_row.clone())
                                        };
                                    cx.emit(ServerDashboardEvent::InspectorChanged);
                                    cx.notify();
                                }))
                                .child(
                                    div()
                                        .w(id_width)
                                        .font_family(mono.clone())
                                        .text_size(px(mono_sz))
                                        .text_color(rgb(if is_self { p.accent } else { p.text }))
                                        .truncate()
                                        .child(id_label),
                                )
                                .child(
                                    div()
                                        .w(px(110.))
                                        .type_role(TypeRole::Body)
                                        .text_color(rgb(p.text))
                                        .truncate()
                                        .child(s.user.clone()),
                                )
                                .child(
                                    div()
                                        .w(place_width)
                                        .type_role(TypeRole::Body)
                                        .text_color(rgb(p.muted))
                                        .truncate()
                                        .child(s.node.as_ref().unwrap_or(&s.database).clone()),
                                )
                                .child(
                                    div()
                                        .w(px(110.))
                                        .type_role(TypeRole::Body)
                                        .text_color(rgb(state_color))
                                        .truncate()
                                        .child(state_text),
                                )
                                .child(
                                    div()
                                        .w(px(76.))
                                        .font_family(mono.clone())
                                        .text_size(px(mono_sz))
                                        .text_color(rgb(p.muted))
                                        .child(format_duration(s.duration_secs)),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .font_family(mono.clone())
                                        .text_size(px(mono_sz))
                                        .text_color(rgb(p.text))
                                        .truncate()
                                        .child(query_preview),
                                )
                                .child(
                                    div()
                                        .w(actions_width)
                                        .flex()
                                        .justify_end()
                                        .gap_1()
                                        // Redis cannot stop a command of another client.
                                        .when(!key_value, |d| d.child(
                                            ghost_button(
                                                SharedString::from(format!("sd-cancel-{sid}")),
                                                tr("Cancel"),
                                                None,
                                            )
                                            .disabled(disable_actions)
                                            .on_click(cx.listener(
                                                move |this, _: &ClickEvent, _, cx| {
                                                    cx.stop_propagation();
                                                    this.request_session_action(
                                                        &sid_cancel,
                                                        is_self,
                                                        SessionAction::CancelQuery,
                                                        cx,
                                                    );
                                                },
                                            )),
                                        ))
                                        .child(
                                            danger_button(
                                                SharedString::from(format!("sd-kill-{sid}")),
                                                tr("Kill"),
                                                None,
                                            )
                                            .disabled(disable_actions)
                                            .when_some(refusal, |b, why| b.tooltip(why))
                                            .on_click(cx.listener(
                                                move |this, _: &ClickEvent, _, cx| {
                                                    cx.stop_propagation();
                                                    this.request_session_action(
                                                        &sid_kill,
                                                        is_self,
                                                        SessionAction::TerminateSession,
                                                        cx,
                                                    );
                                                },
                                            )),
                                        ),
                                ),
                        );
                    }
                }

                let strip_note = |text: String, tone: u32| {
                    div()
                        .flex_none()
                        .px_3()
                        .py_1()
                        .bg(rgb(composite(tone, 0.10, p.bg)))
                        .border_b_1()
                        .border_color(rgb(p.border))
                        .type_role(TypeRole::Secondary)
                        .text_color(rgb(tone))
                        .child(text)
                };
                root.children((!metrics.problems.is_empty()).then(|| {
                    strip_note(metrics.problems.join(" "), p.danger)
                }))
                .child(metrics_strip)
                .children(cut_note.map(|note| strip_note(note, p.warning)))
                .child(
                    div()
                        .id("sd-sessions-scroll")
                        .flex_1()
                        .min_h_0()
                        .overflow_scroll()
                        .flex()
                        .flex_col()
                        .child(table_header)
                        .child(rows_col),
                )
            }
        }
    }

    fn render_maintenance(&self, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let Some(op) = self.selected_op else {
            return div()
                .flex()
                .flex_1()
                .child(empty_state(
                    p,
                    tr("No maintenance operations are available for this engine."),
                ))
                .into_any_element();
        };

        let scope_kind = op.scope_kind(self.engine);
        let sql_preview = self.current_maintenance_sql();
        let access_err = check_maintenance_access(self.access_mode, op).err();

        let mut op_pills = div().flex().flex_wrap().gap_2();
        for &candidate in &self.ops {
            let active = candidate == op;
            op_pills = op_pills.child(sub_tab_button(
                SharedString::from(format!("sd-op-{candidate:?}")),
                candidate.label(),
                active,
                p,
                cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.select_maintenance_op(candidate, cx);
                }),
            ));
        }

        let mut content = div()
            .id("sd-maintenance-body")
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .p_4()
            .gap_4()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .type_role(TypeRole::GroupLabel)
                            .text_color(rgb(p.muted))
                            .child(tr("OPERATION")),
                    )
                    .child(op_pills)
                    .child(
                        div()
                            .type_role(TypeRole::Secondary)
                            .text_color(rgb(p.muted))
                            .child(op.description()),
                    ),
            );

        if scope_kind != OpScopeKind::DatabaseOnly {
            let mut scope_chips = div()
                .id("sd-table-chips")
                .flex()
                .flex_wrap()
                .gap_1()
                .max_h(px(140.))
                .overflow_y_scroll();
            if scope_kind == OpScopeKind::DatabaseOrTable {
                scope_chips = scope_chips.child(sub_tab_button(
                    "sd-scope-database",
                    tr("Whole database"),
                    self.scope_table.is_none(),
                    p,
                    cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.scope_table = None;
                        this.confirm_maintenance = false;
                        cx.notify();
                    }),
                ));
            }
            for table in &self.tables {
                let t = table.clone();
                let selected = self.scope_table.as_deref() == Some(table.as_str());
                scope_chips = scope_chips.child(sub_tab_button(
                    SharedString::from(format!("sd-scope-tbl-{table}")),
                    table.clone(),
                    selected,
                    p,
                    cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.scope_table = Some(t.clone());
                        this.confirm_maintenance = false;
                        cx.notify();
                    }),
                ));
            }
            content = content.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .type_role(TypeRole::GroupLabel)
                                    .text_color(rgb(p.muted))
                                    .child(if scope_kind == OpScopeKind::TableOnly {
                                        tr("TARGET TABLE")
                                    } else {
                                        tr("SCOPE (DATABASE OR TABLE)")
                                    }),
                            )
                            .child(
                                ghost_button("sd-reload-tables", tr("Reload tables"), Some(IconName::RefreshCw))
                                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                        this.load_tables(cx);
                                    })),
                            ),
                    )
                    .child(if self.tables.is_empty() && scope_kind == OpScopeKind::TableOnly {
                        div()
                            .type_role(TypeRole::Secondary)
                            .text_color(rgb(p.muted))
                            .child(tr("No tables found in this database."))
                            .into_any_element()
                    } else {
                        scope_chips.into_any_element()
                    }),
            );
        }

        // SQL Preview + actions
        let preview_card = div()
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .corner_md()
            .bg(rgb(p.panel))
            .border_1()
            .border_color(rgb(p.border))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .type_role(TypeRole::GroupLabel)
                            .text_color(rgb(p.muted))
                            .child(if self.is_key_value() { tr("COMMAND PREVIEW") } else { tr("SQL PREVIEW") }),
                    )
                    .child(div().flex_1())
                    .when_some(sql_preview.clone().ok(), |d, sql| {
                        d.child(
                            ghost_button("sd-maint-open-query", tr("Open in Query"), Some(IconName::SquareCode))
                                .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                                    cx.emit(ServerDashboardEvent::OpenInQuery(sql.clone()));
                                })),
                        )
                    }),
            )
            .child(
                div()
                    .font_family(mono_font(cx))
                    .text_size(px(mono_font_size(cx)))
                    .child(match &sql_preview {
                        Ok(sql) => self.statement(sql.clone(), cx).into_any_element(),
                        Err(msg) => div()
                            .text_color(rgb(p.warning))
                            .child(msg.clone())
                            .into_any_element(),
                    }),
            );

        let can_run = sql_preview.is_ok() && access_err.is_none() && !self.maint_busy;
        let action_row = if let Some(msg) = access_err {
            div()
                .type_role(TypeRole::Secondary)
                .text_color(rgb(p.warning))
                .child(msg)
        } else if self.confirm_maintenance {
            div()
                .flex()
                .items_center()
                .gap_2()
                .p_2()
                .corner_md()
                .bg(rgb(composite(p.warning, 0.12, p.bg)))
                .border_1()
                .border_color(rgb(p.warning))
                .child(
                    div()
                        .flex_1()
                        .type_role(TypeRole::Body)
                        .text_color(rgb(p.text))
                        .child(if self.is_key_value() {
                            tr("Run this command on the live server? It is not limited to one database.")
                        } else {
                            tr("Run this maintenance command against the live database?")
                        }),
                )
                .child(
                    ghost_button("sd-maint-cancel", tr("Cancel"), None).on_click(cx.listener(
                        |this, _: &ClickEvent, _, cx| {
                            this.confirm_maintenance = false;
                            cx.notify();
                        },
                    )),
                )
                .child(
                    primary_button("sd-maint-confirm-run", tr("Confirm & run"), None)
                        .loading(self.maint_busy)
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.run_maintenance(cx);
                        })),
                )
        } else {
            div().flex().items_center().gap_2().child(
                primary_button("sd-maint-run", trf!("Run {operation}", operation = op.label()), Some(IconName::Play))
                    .disabled(!can_run)
                    .loading(self.maint_busy)
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        if op.is_read_only() {
                            this.run_maintenance(cx);
                        } else {
                            this.confirm_maintenance = true;
                            cx.notify();
                        }
                    })),
            )
        };

        content = content.child(preview_card).child(action_row);

        if let Some(output) = &self.maint_output {
            let result_box = match output {
                Ok(res) => {
                    let mut box_div = div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .p_3()
                        .corner_md()
                        .bg(rgb(composite(p.success, 0.08, p.bg)))
                        .border_1()
                        .border_color(rgb(p.success))
                        .child(
                            div()
                                .type_role(TypeRole::Body)
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(p.success))
                                .child(res.title.clone()),
                        )
                        .child(
                            div()
                                .font_family(mono_font(cx))
                                .type_role(TypeRole::Secondary)
                                .text_color(rgb(p.muted))
                                .child(res.sql.clone()),
                        );
                    for line in &res.rows {
                        box_div = box_div.child(
                            div()
                                .font_family(mono_font(cx))
                                .text_size(px(mono_font_size(cx)))
                                .text_color(rgb(p.text))
                                .child(line.clone()),
                        );
                    }
                    box_div
                }
                Err(err) => div()
                    .p_3()
                    .corner_md()
                    .bg(rgb(composite(p.danger, 0.08, p.bg)))
                    .border_1()
                    .border_color(rgb(p.danger))
                    .type_role(TypeRole::Secondary)
                    .text_color(rgb(p.danger))
                    .child(err.clone()),
            };
            content = content.child(result_box);
        }

        content.into_any_element()
    }

    fn render_users_roles(&self, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let mono = mono_font(cx);
        let key_value = self.is_key_value();
        let query = self.role_search.read(cx).value().trim().to_lowercase();
        let left: AnyElement = match &self.roles {
            Loadable::Loading => empty_state(p, tr("Loading users & roles…")).into_any_element(),
            Loadable::Failed(err) => error_state(
                trf!("Could not load users & roles: {err}", err = err),
                "sd-retry-roles",
                cx.listener(|this, _: &ClickEvent, _, cx| this.refresh_roles(cx)),
                cx,
            )
            .into_any_element(),
            Loadable::Ready(list) => {
                let filtered: Vec<&ServerRole> = list
                    .iter()
                    .filter(|r| {
                        query.is_empty() || r.display_label().to_lowercase().contains(&query)
                    })
                    .collect();
                if filtered.is_empty() {
                    empty_state(p, tr("No matching users or roles")).into_any_element()
                } else {
                    div()
                        .id("sd-roles-list")
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .p_2()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .children(filtered.into_iter().enumerate().map(|(i, role)| {
                            let selected = self.selected_role.as_deref() == Some(&role.key());
                            let r_clone = role.clone();
                            div()
                                .id(("sd-role-row", i))
                                .px_2p5()
                                .py_1p5()
                                .corner_md()
                                .cursor_pointer()
                                .when(selected, |d| {
                                    d.bg(rgb(p.selected))
                                        .border_l_2()
                                        .border_color(rgb(p.accent))
                                })
                                .when(!selected, |d| d.hover(|s| s.bg(rgb(p.hover))))
                                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                    this.select_role(r_clone.clone(), cx);
                                }))
                                .flex()
                                .items_center()
                                .gap_1p5()
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .font_family(mono.clone())
                                        .type_role(TypeRole::Body)
                                        .child(role.display_label()),
                                )
                                .when(role.is_superuser, |d| {
                                    d.child(pill(
                                        if key_value { "+@all" } else { "SUPER" },
                                        None,
                                        p.danger,
                                        with_alpha(p.danger, 0.14),
                                    ))
                                })
                                .when(role.missing_on > 0, |d| {
                                    d.child(pill(
                                        match role.missing_on {
                                            1 => tr("Missing on 1 node").to_string(),
                                            n => trf!("Missing on {count} nodes", count = n),
                                        },
                                        None,
                                        p.warning,
                                        with_alpha(p.warning, 0.14),
                                    ))
                                })
                                .when(!role.can_login && role.missing_on == 0, |d| {
                                    d.child(pill(
                                        if key_value { "OFF" } else { "ROLE" },
                                        None,
                                        p.muted,
                                        with_alpha(p.muted, 0.14),
                                    ))
                                })
                        }))
                        .into_any_element()
                }
            }
        };

        let active_role = self.active_role().filter(|r| {
            query.is_empty() || r.display_label().to_lowercase().contains(&query)
        });
        let Some(role) = active_role else {
            return div()
                .flex_1()
                .min_h_0()
                .flex()
                .child(
                    div()
                        .w(relative(0.35))
                        .min_w(px(220.))
                        .h_full()
                        .flex()
                        .flex_col()
                        .border_r_1()
                        .border_color(rgb(p.border))
                        .child(left),
                )
                .child(empty_state(p, tr("Select a user or role to inspect and manage grants")))
                .into_any_element();
        };

        let grants_box: AnyElement = match &self.role_grants {
            Loadable::Loading => div()
                .type_role(TypeRole::Secondary)
                .text_color(rgb(p.muted))
                .child(tr("Loading grants…"))
                .into_any_element(),
            Loadable::Failed(e) => error_state(
                e.to_string(),
                "sd-retry-role-grants",
                cx.listener({
                    let retry_role = role.clone();
                    move |this, _: &ClickEvent, _, cx| this.select_role(retry_role.clone(), cx)
                }),
                cx,
            )
            .into_any_element(),
            Loadable::Ready(lines) if lines.is_empty() => div()
                .type_role(TypeRole::Secondary)
                .text_color(rgb(p.muted))
                .child(tr("No explicit grants returned for this role."))
                .into_any_element(),
            Loadable::Ready(lines) => div()
                .id("sd-role-grants")
                .max_h(px(140.))
                .overflow_y_scroll()
                .p_2()
                .corner_md()
                .bg(rgb(p.panel))
                .border_1()
                .border_color(rgb(p.border))
                .font_family(mono.clone())
                .text_size(px(mono_font_size(cx)))
                .flex()
                .flex_col()
                .gap_0p5()
                .children(lines.iter().map(|line| div().child(line.clone())))
                .into_any_element(),
        };

        let avail = available_privileges(self.engine, self.grant_scope);
        let active_table = self
            .grant_table
            .clone()
            .or_else(|| self.tables.first().cloned())
            .unwrap_or_else(|| tr("Select table…").into());
        let weak = cx.entity().downgrade();
        let tables_for_menu = self.tables.clone();
        let table_picker = ghost_button("sd-grant-table", active_table, Some(IconName::ChevronDown))
            .dropdown_menu(move |mut m, _, _| {
                for tbl in &tables_for_menu {
                    let w = weak.clone();
                    let pick = tbl.clone();
                    m = m.item(MenuItem::new(tbl.clone()).on_click(move |_, _, cx| {
                        w.update(cx, |this, cx| {
                            this.grant_table = Some(pick.clone());
                            this.confirm_grant = false;
                            cx.notify();
                        })
                        .ok();
                    }));
                }
                m
            });

        let sql_res = self.current_grant_sql(cx);
        let access_err = check_grant_access(self.access_mode).err();
        let warning =
            grant_warning(self.engine, self.grant_action, &role, self.connected_user.as_deref());
        let can_run = sql_res.is_ok() && access_err.is_none() && !self.grant_busy;

        let right = div()
            .id("sd-roles-detail")
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_y_scroll()
            .p_4()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .font_family(mono.clone())
                            .type_role(TypeRole::SectionTitle)
                            .child(role.display_label()),
                    )
                    .when(role.can_create_db, |d| {
                        d.child(pill("CREATEDB", None, p.accent, with_alpha(p.accent, 0.14)))
                    })
                    .when(role.can_create_role, |d| {
                        d.child(pill("CREATEROLE", None, p.accent, with_alpha(p.accent, 0.14)))
                    }),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .type_role(TypeRole::GroupLabel)
                            .text_color(rgb(p.muted))
                            .child(tr("CURRENT GRANTS")),
                    )
                    .child(grants_box),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .p_3()
                    .corner_md()
                    .bg(rgb(p.sidebar2))
                    .border_1()
                    .border_color(rgb(p.border))
                    .child(
                        div()
                            .type_role(TypeRole::GroupLabel)
                            .text_color(rgb(p.muted))
                            .child(tr("PREPARE GRANT / REVOKE")),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_2()
                            .child(segmented_switch(
                                p,
                                [
                                    MantaButton::new("sd-grant-act-grant")
                                        .label("GRANT")
                                        .ghost()
                                        .selected(self.grant_action == GrantAction::Grant)
                                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                            this.grant_action = GrantAction::Grant;
                                            this.confirm_grant = false;
                                            cx.notify();
                                        })),
                                    MantaButton::new("sd-grant-act-revoke")
                                        .label("REVOKE")
                                        .ghost()
                                        .selected(self.grant_action == GrantAction::Revoke)
                                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                            this.grant_action = GrantAction::Revoke;
                                            this.confirm_grant = false;
                                            cx.notify();
                                        })),
                                ],
                            ))
                            // Rights in Redis have no scope: they hold for the whole server.
                            .when(!key_value, |d| d.child(segmented_switch(
                                p,
                                GrantScopeKind::ALL
                                    .into_iter()
                                    .filter(|&sc| !available_privileges(self.engine, sc).is_empty())
                                    .enumerate()
                                    .map(|(i, sc)| {
                                        MantaButton::new(("sd-grant-scope", i))
                                            .label(sc.label())
                                            .ghost()
                                            .selected(self.grant_scope == sc)
                                            .on_click(cx.listener(
                                                move |this, _: &ClickEvent, _, cx| {
                                                    this.grant_scope = sc;
                                                    this.grant_privileges =
                                                        prune_privileges_for_scope(
                                                            this.engine,
                                                            sc,
                                                            &this.grant_privileges,
                                                        );
                                                    this.confirm_grant = false;
                                                    cx.notify();
                                                },
                                            ))
                                    }),
                            )))
                            .when(self.grant_scope != GrantScopeKind::Database, |d| {
                                d.child(table_picker).child(
                                    icon_button(
                                        "sd-reload-tables",
                                        IconName::RefreshCw,
                                        tr("Reload table list"),
                                    )
                                    .size(ButtonSize::IconSm)
                                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                        this.load_tables(cx);
                                    })),
                                )
                            }),
                    )
                    .when(self.grant_scope == GrantScopeKind::Columns, |d| {
                        d.child(div().max_w(px(360.)).child(
                            Input::new(&self.grant_columns_input).manta_input(InputSize::Regular),
                        ))
                    })
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_1()
                            .children(avail.iter().enumerate().map(|(i, &pr)| {
                                let on = self.grant_privileges.contains(&pr);
                                MantaButton::new(("sd-priv", i))
                                    .label(pr.label())
                                    .ghost()
                                    .selected(on)
                                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                        if let Some(pos) =
                                            this.grant_privileges.iter().position(|x| *x == pr)
                                        {
                                            this.grant_privileges.remove(pos);
                                        } else {
                                            this.grant_privileges.push(pr);
                                        }
                                        this.confirm_grant = false;
                                        cx.notify();
                                    }))
                            })),
                    )
                    .child(match &sql_res {
                        Ok(sql) => div()
                            .p_2()
                            .corner_md()
                            .bg(rgb(p.panel))
                            .border_1()
                            .border_color(rgb(p.border))
                            .child(self.statement(sql.clone(), cx))
                            .into_any_element(),
                        Err(err) => div()
                            .type_role(TypeRole::Secondary)
                            .text_color(rgb(p.muted))
                            .child(err.clone())
                            .into_any_element(),
                    })
                    .children(grant_note(self.engine).map(|note| {
                        div()
                            .type_role(TypeRole::Secondary)
                            .text_color(rgb(p.muted))
                            .child(note)
                    }))
                    .children(warning.map(|warning| {
                        div()
                            .type_role(TypeRole::Secondary)
                            .text_color(rgb(p.warning))
                            .child(warning)
                    }))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .when_some(sql_res.as_ref().ok().cloned(), |d, sql| {
                                d.child(
                                    ghost_button(
                                        "sd-grant-open-query",
                                        tr("Open in Query"),
                                        Some(IconName::SquareCode),
                                    )
                                    .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                                        cx.emit(ServerDashboardEvent::OpenInQuery(sql.clone()));
                                    })),
                                )
                            })
                            .child(div().flex_1())
                            .when_some(access_err, |d, msg| {
                                d.child(
                                    div()
                                        .type_role(TypeRole::Secondary)
                                        .text_color(rgb(p.warning))
                                        .child(msg),
                                )
                            })
                            .when(!self.confirm_grant, |d| {
                                d.child(
                                    primary_button(
                                        "sd-grant-run",
                                        self.grant_action.label(),
                                        None,
                                    )
                                    .disabled(!can_run)
                                    .loading(self.grant_busy)
                                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                        this.confirm_grant = true;
                                        cx.notify();
                                    })),
                                )
                            })
                            .when(self.confirm_grant, |d| {
                                d.child(
                                    div()
                                        .type_role(TypeRole::Secondary)
                                        .text_color(rgb(p.warning))
                                        .child(tr("Confirm privilege change?")),
                                )
                                .child(
                                    danger_button("sd-grant-confirm-yes", tr("Execute"), None)
                                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                            this.run_grant_sql(cx);
                                        })),
                                )
                                .child(
                                    ghost_button("sd-grant-confirm-no", tr("Cancel"), None)
                                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                            this.confirm_grant = false;
                                            cx.notify();
                                        })),
                                )
                            }),
                    )
                    .when_some(self.grant_status.as_ref(), |d, (ok, msg)| {
                        let color = if *ok { p.success } else { p.danger };
                        d.child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .type_role(TypeRole::Secondary)
                                        .text_color(rgb(color))
                                        .child(msg.clone()),
                                )
                                .child(
                                    icon_button("sd-dismiss-grant-status", IconName::Close, tr("Dismiss"))
                                        .size(ButtonSize::IconSm)
                                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                            this.grant_status = None;
                                            cx.notify();
                                        })),
                                ),
                        )
                    }),
            );

        div()
            .flex_1()
            .min_h_0()
            .flex()
            .child(
                div()
                    .w(relative(0.35))
                    .min_w(px(220.))
                    .h_full()
                    .flex()
                    .flex_col()
                    .border_r_1()
                    .border_color(rgb(p.border))
                    .child(left),
            )
            .child(right)
            .into_any_element()
    }
}

/// A control in the dashboard pane header, in fold-last-first order.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum SdControl {
    Switch,
    Refresh,
    Inspector,
    ActiveOnly,
    AutoRefresh,
    ReadOnly,
    More,
}

/// Splits the header's `present` controls (highest priority first) into inline and folded ones
/// for a pane `pane_px` wide with `tab_count` section tabs; `⋯` is always inline. The header keeps
/// ~220px for its icon, title and close button.
fn sd_header_partition(
    pane_px: f32,
    present: &[SdControl],
    tab_count: usize,
) -> (Vec<SdControl>, Vec<SdControl>) {
    let width = |c: SdControl| match c {
        SdControl::Switch => 96.0 * tab_count as f32,
        SdControl::ActiveOnly => 112.0,
        SdControl::AutoRefresh => 96.0,
        SdControl::ReadOnly => 76.0,
        SdControl::Refresh | SdControl::Inspector | SdControl::More => 28.0,
    };
    let controls: Vec<SdControl> = present.iter().copied().chain([SdControl::More]).collect();
    let spec: Vec<(f32, bool)> = controls.iter().map(|&c| (width(c), c == SdControl::More)).collect();
    let (inline, overflow) = partition_toolbar_actions((pane_px - 220.0).max(0.0), &spec, 8.0, 0.0);
    let pick = |idx: Vec<usize>| idx.into_iter().map(|i| controls[i]).collect();
    (pick(inline), pick(overflow))
}

impl Render for ServerDashboardView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette(cx);
        div()
            .track_focus(&self.focus)
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(p.bg))
            .text_color(rgb(p.text))
            .child(width_probe(self.toolbar_width.clone(), cx.entity().downgrade()))
            .children(self.render_search_strip(&p, cx))
            .child(match self.sub_tab {
                DashboardSubTab::Sessions => self.render_sessions(&p, cx).into_any_element(),
                DashboardSubTab::Maintenance => self.render_maintenance(&p, cx),
                DashboardSubTab::UsersRoles => self.render_users_roles(&p, cx),
            })
    }
}

fn sub_tab_button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    active: bool,
    p: &Palette,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    div()
        .id(id)
        .px_2()
        .py_1()
        .corner_sm()
        .type_role(TypeRole::Body)
        .cursor_pointer()
        .when(active, |d| {
            d.bg(rgb(composite(p.accent, COUNT_CHIP_ALPHA, p.panel)))
                .text_color(rgb(p.accent))
                .font_weight(FontWeight::MEDIUM)
        })
        .when(!active, |d| {
            d.text_color(rgb(p.muted))
                .hover(|s| s.bg(rgb(p.panel)).text_color(rgb(p.text)))
        })
        .on_click(on_click)
        .child(label.into())
}

#[cfg(test)]
mod header_tests {
    use super::{SdControl::*, sd_header_partition};

    #[test]
    fn header_folds_at_boundaries_and_keeps_more() {
        let sessions = [Switch, Refresh, Inspector, ActiveOnly, AutoRefresh];
        // 288 + 28 + 28 + 112 + 96 + 28 = 580, 5 gaps of 8 = 40, plus 220 reserved.
        let (_, overflow) = sd_header_partition(840.0, &sessions, 3);
        assert!(overflow.is_empty());
        let (_, overflow) = sd_header_partition(839.0, &sessions, 3);
        assert_eq!(overflow, vec![AutoRefresh]);
        for w in [0.0, 140.0, 400.0] {
            let (inline, overflow) = sd_header_partition(w, &[Switch, Refresh, ReadOnly], 2);
            assert!(inline.contains(&More) && !overflow.contains(&More), "{w}");
        }
        let (inline, _) = sd_header_partition(140.0, &sessions, 3);
        assert_eq!(inline, vec![More]);
    }
}
