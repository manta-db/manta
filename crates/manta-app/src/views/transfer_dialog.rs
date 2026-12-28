//! Modal dialog for copying / transferring a table (schema + data) to another database or
//! connection — including cross-engine type conversion with live DDL preview and warnings.

use manta_app::i18n::tr;
use manta_app::trf;
use manta_app::ui::chrome::CornerExt as _;
use manta_app::ui::components::{InputSize, MantaInputExt as _, checkbox_sized};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::base::FocusTrapElement as _;
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use manta_app::ui::menu::{DropdownMenuExt as _, MenuItem};
use gpui_kit::component::{Disableable as _, Icon, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use manta_app::export::dialog::thousands;
use manta_app::form::engine_label;
use manta_app::grid::split_object_ref;
use manta_app::transfer::{
    MultiTableProgress, MultiTableTransferRequest, MultiTableTransferStatus,
    MultiTableTransferSummary, TransferProgress, TransferRequest, TransferSummary,
    build_transfer_plan, order_tables_by_fk, run_multi_table_transfer, run_table_transfer,
    validate_transfer_target,
};
use manta_app::ui::chrome::{ModalKind, TypeStyleExt as _, modal_shell, modal_spec, ui_rem};
use manta_app::ui::button::ButtonSize;
use manta_app::ui::components::{danger_button, ghost_button, primary_button};
use manta_app::ui::theme_runtime::{mono_font, palette, with_alpha};
use manta_app::ui::tokens::TypeRole;
use manta_core::connection::{AccessMode, ConnectionConfig, EngineKind, EnvTag, WorktreeKey};
use manta_core::driver::{DriverProvider as _, ObjectSchema};
use manta_drivers::manager::ConnectionManager;
use tokio::runtime::Handle;

use crate::views::schema_inspector::highlighted_sql;

pub enum TransferEvent {
    Completed(WorktreeKey),
    Closed,
}

impl EventEmitter<TransferEvent> for TransferDialog {}

pub struct TransferDialog {
    src_key: WorktreeKey,
    src_conn_name: String,
    src_engine: EngineKind,
    src_object: String,
    multi_mode: bool,
    src_schema_filter: Option<String>,
    all_tables: Result<Vec<ObjectSchema>, String>,
    tables_loading: bool,
    table_selected: Vec<bool>,
    continue_on_error: bool,
    multi_progress: MultiTableProgress,
    multi_outcome: Option<Result<MultiTableTransferSummary, String>>,
    connections: Vec<ConnectionConfig>,
    manager: Arc<ConnectionManager>,
    runtime: Handle,
    focus: FocusHandle,

    source_schema: Result<Option<ObjectSchema>, String>,
    target_conn_idx: usize,
    target_databases: Vec<String>,
    loading_dbs: bool,
    dbs_error: Option<String>,
    target_db: String,
    target_table_input: Entity<InputState>,
    prod_confirm_input: Entity<InputState>,
    create_table: bool,
    if_not_exists: bool,
    copy_data: bool,

    running: bool,
    cancelling: bool,
    progress: TransferProgress,
    outcome: Option<Result<TransferSummary, String>>,
    schema_task: Task<()>,
    dbs_task: Task<()>,
    run_task: Task<()>,
    poll_task: Task<()>,
    _subscriptions: Vec<Subscription>,
}

fn unsupported_transfer_target_reason(engine: EngineKind) -> Option<String> {
    (!engine.spec().features.supports_transfer).then(|| {
        trf!("{engine} does not support table transfer.", engine = engine_label(engine))
    })
}

#[allow(clippy::too_many_arguments)]
fn validate_single_transfer_target(
    src_key: &WorktreeKey,
    src_object: &str,
    dst_conn: &ConnectionConfig,
    target_db: &str,
    target_table: &str,
    prod_confirm: &str,
    create_table: bool,
    copy_data: bool,
) -> Result<(), String> {
    if let Some(msg) = unsupported_transfer_target_reason(dst_conn.engine) {
        return Err(msg);
    }
    validate_transfer_target(
        &src_key.connection_id,
        &src_key.database,
        src_object,
        &dst_conn.id,
        target_db,
        target_table,
        dst_conn.access_mode,
        dst_conn.env_tag,
        prod_confirm,
        create_table,
        copy_data,
    )
}

#[allow(clippy::too_many_arguments)]
fn validate_multi_transfer_target(
    src_key: &WorktreeKey,
    dst_conn: Option<&ConnectionConfig>,
    target_db: &str,
    prefix: &str,
    prod_confirm: &str,
    create_table: bool,
    copy_data: bool,
    selected_count: usize,
) -> Option<String> {
    match dst_conn {
        None => Some(tr("Select a target connection.").into()),
        Some(dc) if !dc.engine.spec().features.supports_transfer => {
            unsupported_transfer_target_reason(dc.engine)
        }
        Some(dc) if dc.access_mode == AccessMode::ReadOnly => {
            Some(tr("Target connection is read-only.").into())
        }
        Some(_) if target_db.trim().is_empty() => Some(tr("Select a target database.").into()),
        Some(_) if !create_table && !copy_data => {
            Some(tr("Enable at least one of Create tables or Copy data.").into())
        }
        Some(_) if selected_count == 0 => Some(tr("Select at least one table.").into()),
        Some(dc)
            if dc.id == src_key.connection_id
                && target_db == src_key.database
                && prefix.is_empty() =>
        {
            Some(tr("Specify a table prefix when duplicating into the same database.").into())
        }
        Some(dc) if dc.env_tag == EnvTag::Prod && prod_confirm.trim() != target_db => {
            Some(trf!("Target is Prod — type `{database}` to confirm.", database = target_db))
        }
        Some(_) => None,
    }
}

impl TransferDialog {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        src_key: WorktreeKey,
        src_conn_name: String,
        src_engine: EngineKind,
        src_object: String,
        connections: Vec<ConnectionConfig>,
        manager: Arc<ConnectionManager>,
        runtime: Handle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let default_idx = connections
            .iter()
            .position(|c| {
                c.id == src_key.connection_id
                    && c.access_mode != AccessMode::ReadOnly
                    && c.engine.spec().features.supports_transfer
            })
            .or_else(|| {
                connections.iter().position(|c| {
                    c.access_mode != AccessMode::ReadOnly
                        && c.engine.spec().features.supports_transfer
                })
            })
            .unwrap_or(0);

        let same_conn = connections
            .get(default_idx)
            .is_some_and(|c| c.id == src_key.connection_id);
        let default_db = connections
            .get(default_idx)
            .and_then(|c| {
                if c.id == src_key.connection_id {
                    Some(src_key.database.clone())
                } else {
                    c.default_database.clone().or_else(|| {
                        c.engine.implicit_default_database().map(str::to_string)
                    })
                }
            })
            .unwrap_or_else(|| "main".into());

        let (_, bare) = split_object_ref(src_engine, &src_object);
        let initial_target_name = if same_conn {
            format!("{bare}_copy")
        } else {
            bare.to_string()
        };

        let target_table_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("target_table")
                .default_value(initial_target_name)
        });
        let prod_confirm_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr("Type target database name to confirm"))
        });
        let s1 = cx.subscribe(&target_table_input, |this: &mut Self, _, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::Change) {
                this.outcome = None;
                this.multi_outcome = None;
                cx.notify();
            }
        });
        let s2 = cx.subscribe(&prod_confirm_input, |_, _, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::Change) {
                cx.notify();
            }
        });

        let mut dlg = Self {
            src_key,
            src_conn_name,
            src_engine,
            src_object,
            multi_mode: false,
            src_schema_filter: None,
            all_tables: Ok(Vec::new()),
            tables_loading: false,
            table_selected: Vec::new(),
            continue_on_error: false,
            multi_progress: MultiTableProgress::new(0),
            multi_outcome: None,
            connections,
            manager,
            runtime,
            focus: cx.focus_handle(),
            source_schema: Ok(None),
            target_conn_idx: default_idx,
            target_databases: vec![default_db.clone()],
            loading_dbs: false,
            dbs_error: None,
            target_db: default_db,
            target_table_input,
            prod_confirm_input,
            create_table: true,
            if_not_exists: true,
            copy_data: true,
            running: false,
            cancelling: false,
            progress: TransferProgress::default(),
            outcome: None,
            schema_task: Task::ready(()),
            dbs_task: Task::ready(()),
            run_task: Task::ready(()),
            poll_task: Task::ready(()),
            _subscriptions: vec![s1, s2],
        };
        dlg.load_source_schema(cx);
        dlg.load_target_databases(cx);
        dlg
    }

    /// Opens the transfer dialog in Multi-Table / Duplicate Database mode.
    #[allow(clippy::too_many_arguments)]
    pub fn new_database(
        src_key: WorktreeKey,
        src_conn_name: String,
        src_engine: EngineKind,
        src_schema_filter: Option<String>,
        connections: Vec<ConnectionConfig>,
        manager: Arc<ConnectionManager>,
        runtime: Handle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let default_idx = connections
            .iter()
            .position(|c| {
                c.id != src_key.connection_id
                    && c.access_mode != AccessMode::ReadOnly
                    && c.engine.spec().features.supports_transfer
            })
            .or_else(|| {
                connections.iter().position(|c| {
                    c.access_mode != AccessMode::ReadOnly
                        && c.engine.spec().features.supports_transfer
                })
            })
            .unwrap_or(0);
        let default_db = connections
            .get(default_idx)
            .and_then(|c| {
                if c.id == src_key.connection_id {
                    Some(src_key.database.clone())
                } else {
                    c.default_database.clone().or_else(|| {
                        c.engine.implicit_default_database().map(str::to_string)
                    })
                }
            })
            .unwrap_or_else(|| "main".into());
        let same_conn_same_db = connections
            .get(default_idx)
            .is_some_and(|c| c.id == src_key.connection_id && default_db == src_key.database);
        let initial_prefix = if same_conn_same_db { "copy_" } else { "" };

        let target_table_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(tr("Optional table prefix (e.g. bak_)"))
                .default_value(initial_prefix)
        });
        let prod_confirm_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr("Type target database name to confirm"))
        });
        let s1 = cx.subscribe(&target_table_input, |this: &mut Self, _, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::Change) {
                this.multi_outcome = None;
                cx.notify();
            }
        });
        let s2 = cx.subscribe(&prod_confirm_input, |_, _, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::Change) {
                cx.notify();
            }
        });

        let mut dlg = Self {
            src_key,
            src_conn_name,
            src_engine,
            src_object: String::new(),
            multi_mode: true,
            src_schema_filter,
            all_tables: Ok(Vec::new()),
            tables_loading: true,
            table_selected: Vec::new(),
            continue_on_error: false,
            multi_progress: MultiTableProgress::new(0),
            multi_outcome: None,
            connections,
            manager,
            runtime,
            focus: cx.focus_handle(),
            source_schema: Ok(None),
            target_conn_idx: default_idx,
            target_databases: vec![default_db.clone()],
            loading_dbs: false,
            dbs_error: None,
            target_db: default_db,
            target_table_input,
            prod_confirm_input,
            create_table: true,
            if_not_exists: true,
            copy_data: true,
            running: false,
            cancelling: false,
            progress: TransferProgress::default(),
            outcome: None,
            schema_task: Task::ready(()),
            dbs_task: Task::ready(()),
            run_task: Task::ready(()),
            poll_task: Task::ready(()),
            _subscriptions: vec![s1, s2],
        };
        dlg.load_all_source_tables(cx);
        dlg.load_target_databases(cx);
        dlg
    }

    fn load_all_source_tables(&mut self, cx: &mut Context<Self>) {
        let manager = self.manager.clone();
        let conn_id = self.src_key.connection_id.clone();
        let db = self.src_key.database.clone();
        let schema_filter = self.src_schema_filter.clone();
        let job = self.runtime.spawn(async move {
            let drv = manager.driver(&conn_id).await.map_err(|e| e.to_string())?;
            let summary = drv.get_schema(&db, None).await.map_err(|e| e.to_string())?;
            let tables: Vec<ObjectSchema> = summary
                .objects
                .into_iter()
                .filter(|o| o.kind.eq_ignore_ascii_case("table"))
                .filter(|o| {
                    schema_filter
                        .as_deref()
                        .is_none_or(|sc| o.schema.as_deref() == Some(sc))
                })
                .collect();
            Ok::<_, String>(order_tables_by_fk(&tables))
        });
        self.schema_task = cx.spawn(async move |this, cx| {
            let res = match job.await {
                Ok(r) => r,
                Err(e) => Err(trf!("Failed to load tables: {err}", err = e)),
            };
            this.update(cx, |dlg, cx| {
                dlg.tables_loading = false;
                match res {
                    Ok(list) => {
                        let n = list.len();
                        dlg.table_selected = vec![true; n];
                        dlg.multi_progress = MultiTableProgress::new(n);
                        dlg.all_tables = Ok(list);
                    }
                    Err(e) => {
                        dlg.all_tables = Err(e);
                    }
                }
                cx.notify();
            })
            .ok();
        });
    }

    pub fn focus_initial(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.target_table_input
            .focus_handle(cx)
            .focus(window, cx);
    }

    pub fn is_running(&self) -> bool {
        self.running
    }

    fn target_conn(&self) -> Option<&ConnectionConfig> {
        self.connections.get(self.target_conn_idx)
    }

    fn load_source_schema(&mut self, cx: &mut Context<Self>) {
        let manager = self.manager.clone();
        let conn_id = self.src_key.connection_id.clone();
        let db = self.src_key.database.clone();
        let obj = self.src_object.clone();
        let job = self.runtime.spawn(async move {
            let driver = manager.driver(&conn_id).await.map_err(|e| e.to_string())?;
            let summary = driver
                .get_schema(&db, Some(&obj))
                .await
                .map_err(|e| e.to_string())?;
            summary
                .objects
                .into_iter()
                .next()
                .ok_or_else(|| trf!("Table `{table}` not found", table = obj))
        });
        self.schema_task = cx.spawn(async move |this, cx| {
            let res = match job.await {
                Ok(r) => r,
                Err(e) => Err(trf!("schema task failed: {err}", err = e)),
            };
            this.update(cx, |dlg, cx| {
                dlg.source_schema = res.map(Some);
                cx.notify();
            })
            .ok();
        });
    }

    fn load_target_databases(&mut self, cx: &mut Context<Self>) {
        let Some(conn) = self.target_conn().cloned() else {
            return;
        };
        let manager = self.manager.clone();
        let conn_id = conn.id.clone();
        self.loading_dbs = true;
        self.dbs_error = None;
        cx.notify();
        let job = self.runtime.spawn(async move {
            let driver = manager.driver(&conn_id).await.map_err(|e| e.to_string())?;
            driver.list_databases().await.map_err(|e| e.to_string())
        });
        self.dbs_task = cx.spawn(async move |this, cx| {
            let res = match job.await {
                Ok(r) => r,
                Err(e) => Err(trf!("database list task failed: {err}", err = e)),
            };
            this.update(cx, |dlg, cx| {
                dlg.loading_dbs = false;
                match res {
                    Ok(dbs) => {
                        if !dbs.is_empty() {
                            if !dbs.contains(&dlg.target_db) {
                                dlg.target_db = dbs[0].clone();
                            }
                            dlg.target_databases = dbs;
                        }
                    }
                    Err(err) => {
                        dlg.dbs_error = Some(err);
                    }
                }
                cx.notify();
            })
            .ok();
        });
    }

    fn select_target_conn(&mut self, idx: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.target_conn_idx == idx {
            return;
        }
        self.target_conn_idx = idx;
        self.outcome = None;
        if let Some(conn) = self.connections.get(idx).cloned() {
            let default_db = if conn.id == self.src_key.connection_id {
                self.src_key.database.clone()
            } else {
                conn.default_database
                    .clone()
                    .or_else(|| conn.engine.implicit_default_database().map(str::to_string))
                    .unwrap_or_else(|| "main".into())
            };
            self.target_db = default_db.clone();
            self.target_databases = vec![default_db];
            if !self.multi_mode {
                let (_, bare) = split_object_ref(self.src_engine, &self.src_object);
                let suggested = if conn.id == self.src_key.connection_id {
                    format!("{bare}_copy")
                } else {
                    bare.to_string()
                };
                self.target_table_input
                    .update(cx, |st, cx| st.set_value(suggested, window, cx));
            }
            self.multi_outcome = None;
            self.prod_confirm_input
                .update(cx, |st, cx| st.set_value("", window, cx));
            self.load_target_databases(cx);
        }
        cx.notify();
    }

    fn start_transfer(&mut self, cx: &mut Context<Self>) {
        if self.multi_mode {
            self.start_multi_transfer(cx);
            return;
        }
        if self.running {
            return;
        }
        let Some(dst_conn) = self.target_conn().cloned() else {
            return;
        };
        let Ok(Some(schema)) = &self.source_schema else {
            return;
        };
        let target_table = self.target_table_input.read(cx).value().trim().to_string();
        let prod_confirm = self.prod_confirm_input.read(cx).value().to_string();
        if let Err(err) = validate_single_transfer_target(
            &self.src_key,
            &self.src_object,
            &dst_conn,
            &self.target_db,
            &target_table,
            &prod_confirm,
            self.create_table,
            self.copy_data,
        ) {
            self.outcome = Some(Err(err));
            cx.notify();
            return;
        }
        let plan = match build_transfer_plan(
            schema,
            self.src_engine,
            dst_conn.engine,
            &target_table,
            self.if_not_exists,
        ) {
            Ok(p) => p,
            Err(e) => {
                self.outcome = Some(Err(e));
                cx.notify();
                return;
            }
        };

        self.running = true;
        self.outcome = None;
        self.progress = TransferProgress::default();
        let progress = self.progress.clone();
        let manager = self.manager.clone();
        let src_conn_id = self.src_key.connection_id.clone();
        let src_db = self.src_key.database.clone();
        let src_obj = self.src_object.clone();
        let dst_conn_id = dst_conn.id.clone();
        let dst_engine = dst_conn.engine;
        let dst_db = self.target_db.clone();
        let create_table = self.create_table;
        let copy_data = self.copy_data;

        let job = self.runtime.spawn(async move {
            let src_driver = manager
                .driver(&src_conn_id)
                .await
                .map_err(|e| trf!("Source driver error: {err}", err = e))?;
            let dst_driver = manager
                .driver(&dst_conn_id)
                .await
                .map_err(|e| trf!("Target driver error: {err}", err = e))?;
            run_table_transfer(
                TransferRequest {
                    src_driver,
                    src_database: src_db,
                    src_object: src_obj,
                    dst_driver,
                    dst_engine,
                    dst_database: dst_db,
                    dst_object: target_table,
                    plan,
                    create_table,
                    copy_data,
                },
                progress,
            )
            .await
        });

        self.poll_task = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(150))
                    .await;
                let still_running = this
                    .update(cx, |dlg, cx| {
                        if dlg.running {
                            cx.notify();
                        }
                        dlg.running
                    })
                    .unwrap_or(false);
                if !still_running {
                    break;
                }
            }
        });

        let target_key = WorktreeKey::new(dst_conn.id, self.target_db.clone());
        self.run_task = cx.spawn(async move |this, cx| {
            let res = match job.await {
                Ok(r) => r,
                Err(e) => Err(trf!("Transfer task failed: {err}", err = e)),
            };
            this.update(cx, |dlg, cx| {
                dlg.running = false;
                dlg.cancelling = false;
                let succeeded = res.is_ok();
                dlg.outcome = Some(res);
                if succeeded {
                    cx.emit(TransferEvent::Completed(target_key));
                }
                cx.notify();
            })
            .ok();
        });
        cx.notify();
    }

    fn start_multi_transfer(&mut self, cx: &mut Context<Self>) {
        if self.running {
            return;
        }
        let Some(dst_conn) = self.target_conn().cloned() else {
            return;
        };
        let Ok(all_tables) = &self.all_tables else {
            return;
        };
        let selected_indices: Vec<usize> = self
            .table_selected
            .iter()
            .enumerate()
            .filter_map(|(i, &sel)| sel.then_some(i))
            .collect();
        if selected_indices.is_empty() {
            return;
        }
        if let Some(err) = self.multi_validation_error(cx) {
            self.multi_outcome = Some(Err(err));
            cx.notify();
            return;
        }
        let prefix = self.target_table_input.read(cx).value().trim().to_string();
        let tables: Vec<ObjectSchema> = selected_indices
            .iter()
            .filter_map(|&i| all_tables.get(i).cloned())
            .collect();

        self.running = true;
        self.cancelling = false;
        self.multi_outcome = None;
        let run_progress = MultiTableProgress::new(tables.len());
        self.multi_progress = run_progress.clone();

        let manager = self.manager.clone();
        let src_conn_id = self.src_key.connection_id.clone();
        let src_engine = self.src_engine;
        let src_db = self.src_key.database.clone();
        let dst_conn_id = dst_conn.id.clone();
        let dst_engine = dst_conn.engine;
        let dst_db = self.target_db.clone();
        let create_table = self.create_table;
        let if_not_exists = self.if_not_exists;
        let copy_data = self.copy_data;
        let continue_on_error = self.continue_on_error;

        let job = self.runtime.spawn(async move {
            let src_driver = manager
                .driver(&src_conn_id)
                .await
                .map_err(|e| trf!("Source driver error: {err}", err = e))?;
            let dst_driver = manager
                .driver(&dst_conn_id)
                .await
                .map_err(|e| trf!("Target driver error: {err}", err = e))?;
            run_multi_table_transfer(
                MultiTableTransferRequest {
                    src_driver,
                    src_engine,
                    src_database: src_db,
                    dst_driver,
                    dst_engine,
                    dst_database: dst_db,
                    tables,
                    table_prefix: prefix,
                    create_table,
                    if_not_exists,
                    copy_data,
                    continue_on_error,
                },
                run_progress,
            )
            .await
        });

        self.poll_task = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(150))
                    .await;
                let still_running = this
                    .update(cx, |dlg, cx| {
                        if dlg.running {
                            cx.notify();
                        }
                        dlg.running
                    })
                    .unwrap_or(false);
                if !still_running {
                    break;
                }
            }
        });

        let target_key = WorktreeKey::new(dst_conn.id, self.target_db.clone());
        self.run_task = cx.spawn(async move |this, cx| {
            let res = match job.await {
                Ok(r) => r,
                Err(e) => Err(trf!("Transfer task failed: {err}", err = e)),
            };
            this.update(cx, |dlg, cx| {
                dlg.running = false;
                dlg.cancelling = false;
                let succeeded = res.as_ref().is_ok_and(|s| s.tables_succeeded > 0);
                dlg.multi_outcome = Some(res);
                if succeeded {
                    cx.emit(TransferEvent::Completed(target_key));
                }
                cx.notify();
            })
            .ok();
        });
        cx.notify();
    }

    fn cancel_or_close(&mut self, cx: &mut Context<Self>) {
        if self.running {
            self.cancelling = true;
            self.progress.cancel.store(true, Ordering::SeqCst);
            self.multi_progress.cancel.store(true, Ordering::SeqCst);
            cx.notify();
        } else {
            cx.emit(TransferEvent::Closed);
        }
    }
    /// Why the multi-table copy cannot start, if anything; checked on render and again on start.
    fn multi_validation_error(&self, cx: &Context<Self>) -> Option<String> {
        let dst_conn = self.target_conn();
        let prefix = self.target_table_input.read(cx).value().trim().to_string();
        let prod_confirm = self.prod_confirm_input.read(cx).value().to_string();
        let selected_count = self.table_selected.iter().filter(|&&b| b).count();
        validate_multi_transfer_target(
            &self.src_key,
            dst_conn,
            &self.target_db,
            &prefix,
            &prod_confirm,
            self.create_table,
            self.copy_data,
            selected_count,
        )
    }
    fn render_multi_table_modal(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = palette(cx);
        let mono = mono_font(cx);
        let (size, policy, allow_esc) = modal_spec(ModalKind::BackupRestore, self.running, false);

        let dst_conn = self.target_conn().cloned();
        let selected_count = self.table_selected.iter().filter(|&&b| b).count();
        let total_count = self.table_selected.len();
        let validation_err = self.multi_validation_error(cx);

        let can_start = !self.running
            && !self.tables_loading
            && self.all_tables.is_ok()
            && validation_err.is_none();

        let weak = cx.entity().downgrade();
        let conns_for_menu = self.connections.clone();
        let cur_conn_label = dst_conn
            .as_ref()
            .map(|c| format!("{} ({})", c.name, engine_label(c.engine)))
            .unwrap_or_else(|| tr("Select connection…").into());
        let conn_picker = ghost_button(
            "transfer-multi-dst-conn",
            cur_conn_label,
            Some(IconName::ChevronDown),
        )
        .disabled(self.running)
        .dropdown_menu(move |mut m, _, _| {
            for (idx, c) in conns_for_menu.iter().enumerate() {
                let w = weak.clone();
                let ro = c.access_mode == AccessMode::ReadOnly;
                let unsupported = !c.engine.spec().features.supports_transfer;
                let label = if unsupported {
                    trf!("{connection} ({engine}) — unsupported", connection = c.name, engine = engine_label(c.engine))
                } else if ro {
                    trf!("{connection} ({engine}) — read-only", connection = c.name, engine = engine_label(c.engine))
                } else {
                    format!("{} ({})", c.name, engine_label(c.engine))
                };
                m = m.item(MenuItem::new(label).disabled(ro || unsupported).on_click(
                    move |_, window, cx| {
                        w.update(cx, |this, cx| this.select_target_conn(idx, window, cx))
                            .ok();
                    },
                ));
            }
            m
        });

        let weak_db = cx.entity().downgrade();
        let dbs_for_menu = self.target_databases.clone();
        let db_picker = ghost_button(
            "transfer-multi-dst-db",
            self.target_db.clone(),
            Some(IconName::ChevronDown),
        )
        .loading(self.loading_dbs)
        .disabled(self.running || self.loading_dbs || dbs_for_menu.is_empty())
        .dropdown_menu(move |mut m, _, _| {
            for db in &dbs_for_menu {
                let w = weak_db.clone();
                let pick = db.clone();
                m = m.item(MenuItem::new(db.clone()).on_click(move |_, window, cx| {
                    w.update(cx, |this, cx| {
                        if this.target_db != pick {
                            this.target_db = pick.clone();
                            this.prod_confirm_input
                                .update(cx, |st, cx| st.set_value("", window, cx));
                        }
                        this.multi_outcome = None;
                        cx.notify();
                    })
                    .ok();
                }));
            }
            m
        });

        let statuses = self.multi_progress.snapshot();
        // Map original table index -> selected run index for live status lookup.
        let mut run_pos_by_orig: Vec<Option<usize>> = vec![None; self.table_selected.len()];
        let mut run_cursor = 0usize;
        for (i, &sel) in self.table_selected.iter().enumerate() {
            if sel {
                run_pos_by_orig[i] = Some(run_cursor);
                run_cursor += 1;
            }
        }

        let table_list: AnyElement = if self.tables_loading {
            div()
                .p_3()
                .text_color(rgb(p.muted))
                .child(tr("Loading source tables…"))
                .into_any_element()
        } else {
            match &self.all_tables {
                Err(err) => div()
                    .p_2()
                    .corner_md()
                    .bg(with_alpha(p.danger, 0.12))
                    .text_color(rgb(p.danger))
                    .child(err.clone())
                    .into_any_element(),
                Ok(tables) if tables.is_empty() => div()
                    .p_3()
                    .text_color(rgb(p.muted))
                    .child(tr("No tables found in source database."))
                    .into_any_element(),
                Ok(tables) => {
                    let show_progress = self.running || self.multi_outcome.is_some();
                    div()
                        .corner_md()
                        .border_1()
                        .border_color(rgb(p.border))
                        .overflow_hidden()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .px_2p5()
                                .py_1p5()
                                .bg(rgb(p.sidebar2))
                                .border_b_1()
                                .border_color(rgb(p.border))
                                .child(
                                    div()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .child(trf!("Tables ({selected} / {total} selected · FK-ordered)", selected = selected_count, total = total_count)),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_1()
                                        .child(
                                            ghost_button("transfer-multi-sel-all", tr("All"), None)
                                                .disabled(self.running)
                                                .on_click(cx.listener(
                                                    |this, _: &ClickEvent, _, cx| {
                                                        this.table_selected.fill(true);
                                                        this.multi_outcome = None;
                                                        cx.notify();
                                                    },
                                                )),
                                        )
                                        .child(
                                            ghost_button("transfer-multi-sel-none", tr("None"), None)
                                                .disabled(self.running)
                                                .on_click(cx.listener(
                                                    |this, _: &ClickEvent, _, cx| {
                                                        this.table_selected.fill(false);
                                                        this.multi_outcome = None;
                                                        cx.notify();
                                                    },
                                                )),
                                        ),
                                ),
                        )
                        .child(
                            div()
                                .id("transfer-multi-tables-scroll")
                                .max_h(px(220.))
                                .overflow_y_scroll()
                                .children(tables.iter().enumerate().map(|(idx, tbl)| {
                                    let checked =
                                        self.table_selected.get(idx).copied().unwrap_or(false);
                                    let status_el = if show_progress {
                                        if let Some(ridx) = run_pos_by_orig[idx] {
                                            match statuses.get(ridx) {
                                                Some(MultiTableTransferStatus::Done {
                                                    rows_copied,
                                                    elapsed_ms,
                                                }) => div()
                                                    .text_color(rgb(p.success))
                                                    .child(trf!("✓ {count} rows ({ms} ms)", count = thousands(*rows_copied), ms = elapsed_ms)),
                                                Some(MultiTableTransferStatus::Running {
                                                    rows_copied,
                                                }) => div()
                                                    .text_color(rgb(p.accent))
                                                    .child(trf!("Copying… {count} rows", count = thousands(*rows_copied))),
                                                Some(MultiTableTransferStatus::Failed(e)) => div()
                                                    .text_color(rgb(p.danger))
                                                    .max_w(px(240.))
                                                    .truncate()
                                                    .child(format!("✗ {e}")),
                                                Some(MultiTableTransferStatus::Skipped) => {
                                                    div().text_color(rgb(p.muted)).child(tr("Skipped"))
                                                }
                                                _ => {
                                                    div().text_color(rgb(p.muted)).child(tr("Pending"))
                                                }
                                            }
                                        } else {
                                            div().text_color(rgb(p.muted)).child(tr("Skipped"))
                                        }
                                    } else {
                                        div()
                                            .text_color(rgb(p.muted))
                                            .child(trf!("{count} cols", count = tbl.columns.len()))
                                    };
                                    div()
                                        .flex()
                                        .items_center()
                                        .justify_between()
                                        .gap_2()
                                        .px_2p5()
                                        .py_1()
                                        .border_b_1()
                                        .border_color(rgb(p.grid_line))
                                        .child(
                                            checkbox_sized(Checkbox::new(
                                                ("transfer-multi-tbl", idx),
                                            ))
                                                .label(tbl.name.clone())
                                                .checked(checked)
                                                .disabled(self.running)
                                                .on_click(cx.listener(
                                                    move |this, v: &bool, _, cx| {
                                                        if let Some(slot) =
                                                            this.table_selected.get_mut(idx)
                                                        {
                                                            *slot = *v;
                                                            this.multi_outcome = None;
                                                            cx.notify();
                                                        }
                                                    },
                                                )),
                                        )
                                        .child(status_el)
                                })),
                        )
                        .into_any_element()
                }
            }
        };

        let is_prod = dst_conn.as_ref().is_some_and(|c| c.env_tag == EnvTag::Prod);
        let body = div()
            .id("transfer-multi-body")
            .max_h(px(480.))
            .overflow_y_scroll()
            .min_h_0()
            .px_4()
            .py_3()
            .flex()
            .flex_col()
            .gap_3()
            .type_role(TypeRole::Body)
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .w(ui_rem(80.))
                            .type_role(TypeRole::Body)
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(p.text))
                            .child(tr("Target")),
                    )
                    .child(conn_picker)
                    .child(db_picker),
            )
            .when_some(self.dbs_error.as_ref(), |d, err| {
                d.child(
                    div()
                        .pl(ui_rem(88.))
                        .type_role(TypeRole::Secondary)
                        .text_color(rgb(p.warning))
                        .child(trf!("Could not list target databases: {err}", err = err)),
                )
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .w(ui_rem(80.))
                            .type_role(TypeRole::Body)
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(p.text))
                            .child(tr("Table prefix")),
                    )
                    .child(
                        div()
                            .w(px(260.))
                            .font_family(mono)
                            .child(
                                Input::new(&self.target_table_input)
                                    .manta_input(InputSize::Regular),
                            ),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_4()
                    .pl(px(88.))
                    .child(
                        checkbox_sized(Checkbox::new("transfer-multi-ddl"))
                            .label(tr("Create tables"))
                            .checked(self.create_table)
                            .disabled(self.running)
                            .on_click(cx.listener(|this, v: &bool, _, cx| {
                                this.create_table = *v;
                                this.multi_outcome = None;
                                cx.notify();
                            })),
                    )
                    .child(
                        checkbox_sized(Checkbox::new("transfer-multi-ine"))
                            .label("IF NOT EXISTS")
                            .checked(self.if_not_exists)
                            .disabled(self.running || !self.create_table)
                            .on_click(cx.listener(|this, v: &bool, _, cx| {
                                this.if_not_exists = *v;
                                this.multi_outcome = None;
                                cx.notify();
                            })),
                    )
                    .child(
                        checkbox_sized(Checkbox::new("transfer-multi-data"))
                            .label(tr("Copy data"))
                            .checked(self.copy_data)
                            .disabled(self.running)
                            .on_click(cx.listener(|this, v: &bool, _, cx| {
                                this.copy_data = *v;
                                this.multi_outcome = None;
                                cx.notify();
                            })),
                    )
                    .child(
                        checkbox_sized(Checkbox::new("transfer-multi-cont"))
                            .label(tr("Continue on error"))
                            .checked(self.continue_on_error)
                            .disabled(self.running)
                            .on_click(cx.listener(|this, v: &bool, _, cx| {
                                this.continue_on_error = *v;
                                cx.notify();
                            })),
                    ),
            )
            .child(table_list)
            .when(is_prod, |d| {
                d.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .p_2()
                        .corner_md()
                        .bg(with_alpha(p.danger, 0.10))
                        .border_1()
                        .border_color(rgb(p.danger))
                        .child(
                            Icon::new(IconName::TriangleAlert)
                                .size(px(14.))
                                .text_color(rgb(p.danger)),
                        )
                        .child(div().flex_1().child(
                            Input::new(&self.prod_confirm_input).manta_input(InputSize::Regular),
                        )),
                )
            })
            .when_some(self.multi_outcome.as_ref(), |d, res| match res {
                Ok(sum) => d.child(
                    div()
                        .p_2()
                        .corner_md()
                        .bg(with_alpha(
                            if sum.tables_failed == 0 {
                                p.success
                            } else {
                                p.warning
                            },
                            0.12,
                        ))
                        .text_color(rgb(if sum.tables_failed == 0 {
                            p.success
                        } else {
                            p.warning
                        }))
                        .child({
                            let done = trf!(
                                "Transferred {count} table(s) ({rows} rows) in {secs}s",
                                count = sum.tables_succeeded,
                                rows = thousands(sum.total_rows_copied),
                                secs = format!("{:.2}", sum.elapsed.as_secs_f64())
                            );
                            if sum.tables_failed > 0 {
                                format!("{done} · {}", trf!("{count} failed", count = sum.tables_failed))
                            } else {
                                done
                            }
                        }),
                ),
                Err(err) => d.child(
                    div()
                        .p_2()
                        .corner_md()
                        .bg(with_alpha(p.danger, 0.12))
                        .text_color(rgb(p.danger))
                        .child(err.clone()),
                ),
            })
            .when_some(validation_err, |d, msg| {
                d.child(div().text_color(rgb(p.muted)).child(msg))
            });

        let btn_label = if selected_count == 1 {
            tr("Transfer 1 Table").to_string()
        } else {
            trf!("Transfer {count} Tables", count = selected_count)
        };
        let footer = div()
            .flex()
            .items_center()
            .justify_end()
            .gap_2()
            .child(
                if self.running {
                    danger_button(
                        "transfer-multi-cancel",
                        if self.cancelling {
                            tr("Cancelling…")
                        } else {
                            tr("Cancel")
                        },
                        None,
                    )
                    .disabled(self.cancelling)
                } else {
                    ghost_button("transfer-multi-close", tr("Close"), None)
                }
                .size(ButtonSize::Dialog)
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    this.cancel_or_close(cx);
                })),
            )
            .child(
                primary_button("transfer-multi-start", btn_label, None)
                    .size(ButtonSize::Dialog)
                    .disabled(!can_start)
                    .loading(self.running)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.start_transfer(cx);
                    })),
            );

        let weak_close = cx.entity().downgrade();
        let src_scope = match &self.src_schema_filter {
            Some(sc) => format!("{} · {} / {sc}", self.src_conn_name, self.src_key.database),
            None => format!("{} · {}", self.src_conn_name, self.src_key.database),
        };
        let subtitle = div()
            .type_role(TypeRole::Secondary)
            .text_color(rgb(p.muted))
            .child(src_scope)
            .into_any_element();

        modal_shell(
            "transfer-modal",
            size,
            window.viewport_size(),
            policy,
            allow_esc,
            move |_, cx| {
                weak_close
                    .update(cx, |this, cx| this.cancel_or_close(cx))
                    .ok();
            },
            tr("Duplicate / Transfer Database Tables"),
            Some(subtitle),
            body,
            None,
            footer,
            cx,
        )
        .track_focus(&self.focus)
        .focus_trap("transfer-dialog-trap", &self.focus)
        .into_any_element()
    }
}

impl Render for TransferDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.multi_mode {
            return self.render_multi_table_modal(window, cx);
        }
        let p = palette(cx);
        let mono = mono_font(cx);
        let (size, policy, allow_esc) = modal_spec(ModalKind::BackupRestore, self.running, false);

        let dst_conn = self.target_conn().cloned();
        let target_table = self.target_table_input.read(cx).value().to_string();
        let prod_confirm = self.prod_confirm_input.read(cx).value().to_string();

        let plan_result = match (&self.source_schema, &dst_conn) {
            (Ok(Some(schema)), Some(dc)) if dc.engine.spec().features.supports_transfer => {
                Some(build_transfer_plan(
                    schema,
                    self.src_engine,
                    dc.engine,
                    &target_table,
                    self.if_not_exists,
                ))
            }
            _ => None,
        };

        let validation = dst_conn.as_ref().map(|dc| {
            validate_single_transfer_target(
                &self.src_key,
                &self.src_object,
                dc,
                &self.target_db,
                &target_table,
                &prod_confirm,
                self.create_table,
                self.copy_data,
            )
        });

        let can_start = !self.running
            && matches!(plan_result, Some(Ok(_)))
            && matches!(validation, Some(Ok(())));

        let weak = cx.entity().downgrade();
        let conns_for_menu = self.connections.clone();
        let cur_conn_label = dst_conn
            .as_ref()
            .map(|c| format!("{} ({})", c.name, engine_label(c.engine)))
            .unwrap_or_else(|| tr("Select connection…").into());
        let conn_picker = ghost_button(
            "transfer-dst-conn",
            cur_conn_label,
            Some(IconName::ChevronDown),
        )
        .disabled(self.running)
        .dropdown_menu(move |mut m, _, _| {
            for (idx, c) in conns_for_menu.iter().enumerate() {
                let w = weak.clone();
                let ro = c.access_mode == AccessMode::ReadOnly;
                let unsupported = !c.engine.spec().features.supports_transfer;
                let label = if unsupported {
                    trf!("{connection} ({engine}) — unsupported", connection = c.name, engine = engine_label(c.engine))
                } else if ro {
                    trf!("{connection} ({engine}) — read-only", connection = c.name, engine = engine_label(c.engine))
                } else {
                    format!("{} ({})", c.name, engine_label(c.engine))
                };
                m = m.item(MenuItem::new(label).disabled(ro || unsupported).on_click(
                    move |_, window, cx| {
                        w.update(cx, |this, cx| this.select_target_conn(idx, window, cx))
                            .ok();
                    },
                ));
            }
            m
        });

        let weak_db = cx.entity().downgrade();
        let dbs_for_menu = self.target_databases.clone();
        let db_picker = ghost_button(
            "transfer-dst-db",
            self.target_db.clone(),
            Some(IconName::ChevronDown),
        )
        .loading(self.loading_dbs)
        .disabled(self.running || self.loading_dbs || dbs_for_menu.is_empty())
        .dropdown_menu(move |mut m, _, _| {
            for db in &dbs_for_menu {
                let w = weak_db.clone();
                let pick = db.clone();
                m = m.item(MenuItem::new(db.clone()).on_click(move |_, window, cx| {
                    w.update(cx, |this, cx| {
                        if this.target_db != pick {
                            this.target_db = pick.clone();
                            this.prod_confirm_input
                                .update(cx, |st, cx| st.set_value("", window, cx));
                        }
                        this.outcome = None;
                        cx.notify();
                    })
                    .ok();
                }));
            }
            m
        });

        let body = div()
            .id("transfer-dialog-body")
            .max_h(px(480.))
            .overflow_y_scroll()
            .min_h_0()
            .px_4()
            .py_3()
            .flex()
            .flex_col()
            .gap_3()
            .type_role(TypeRole::Body)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .p_2()
                    .corner_md()
                    .bg(rgb(p.sidebar2))
                    .border_1()
                    .border_color(rgb(p.border))
                    .child(
                        div()
                            .type_role(TypeRole::Body)
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(p.muted))
                            .child(tr("Source:")),
                    )
                    .child(
                        div()
                            .font_family(mono.clone())
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(format!(
                                "{} / {} / {} ({})",
                                self.src_conn_name,
                                self.src_key.database,
                                self.src_object,
                                engine_label(self.src_engine)
                            )),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .w(ui_rem(80.))
                            .type_role(TypeRole::Body)
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(p.text))
                            .child(tr("Target")),
                    )
                    .child(conn_picker)
                    .child(db_picker),
            )
            .when_some(self.dbs_error.as_ref(), |d, err| {
                d.child(
                    div()
                        .pl(ui_rem(88.))
                        .type_role(TypeRole::Secondary)
                        .text_color(rgb(p.warning))
                        .child(trf!("Could not list target databases: {err}", err = err)),
                )
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .w(ui_rem(80.))
                            .type_role(TypeRole::Body)
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(p.text))
                            .child(tr("Table name")),
                    )
                    .child(
                        div()
                            .w(px(260.))
                            .font_family(mono.clone())
                            .child(
                                Input::new(&self.target_table_input)
                                    .manta_input(InputSize::Regular),
                            ),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_4()
                    .pl(px(88.))
                    .child(
                        checkbox_sized(Checkbox::new("transfer-opt-ddl"))
                            .label(tr("Create table (DDL)"))
                            .checked(self.create_table)
                            .disabled(self.running)
                            .on_click(cx.listener(|this, v: &bool, _, cx| {
                                this.create_table = *v;
                                this.outcome = None;
                                cx.notify();
                            })),
                    )
                    .child(
                        checkbox_sized(Checkbox::new("transfer-opt-ine"))
                            .label("IF NOT EXISTS")
                            .checked(self.if_not_exists)
                            .disabled(self.running || !self.create_table)
                            .on_click(cx.listener(|this, v: &bool, _, cx| {
                                this.if_not_exists = *v;
                                this.outcome = None;
                                cx.notify();
                            })),
                    )
                    .child(
                        checkbox_sized(Checkbox::new("transfer-opt-data"))
                            .label(tr("Copy data"))
                            .checked(self.copy_data)
                            .disabled(self.running)
                            .on_click(cx.listener(|this, v: &bool, _, cx| {
                                this.copy_data = *v;
                                this.outcome = None;
                                cx.notify();
                            })),
                    ),
            )
            .when_some(
                dst_conn.as_ref().filter(|c| c.env_tag == EnvTag::Prod),
                |d, _| {
                    d.child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .p_2()
                            .corner_md()
                            .bg(with_alpha(p.danger, 0.10))
                            .border_1()
                            .border_color(with_alpha(p.danger, 0.45))
                            .child(
                                div()
                                    .text_color(rgb(p.danger))
                                    .child(trf!("Production target — type `{database}`:", database = self.target_db)),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .child(
                                        Input::new(&self.prod_confirm_input)
                                            .manta_input(InputSize::Regular),
                                    ),
                            ),
                    )
                },
            )
            .child(match &self.source_schema {
                Ok(None) => div()
                    .text_color(rgb(p.muted))
                    .child(tr("Loading source table schema…"))
                    .into_any_element(),
                Err(err) => div()
                    .text_color(rgb(p.danger))
                    .child(trf!("Could not load schema: {err}", err = err))
                    .into_any_element(),
                Ok(Some(_)) => match &plan_result {
                    Some(Ok(plan)) => div()
                        .flex()
                        .flex_col()
                        .gap_1p5()
                        .when(!plan.warnings.is_empty(), |d| {
                            d.child(
                                div()
                                    .p_2()
                                    .corner_md()
                                    .bg(with_alpha(p.warning, 0.12))
                                    .border_1()
                                    .border_color(with_alpha(p.warning, 0.45))
                                    .flex()
                                    .flex_col()
                                    .gap_0p5()
                                    .children(plan.warnings.iter().map(|w| {
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap_1()
                                            .text_color(rgb(p.warning))
                                            .child(Icon::new(IconName::TriangleAlert).xsmall())
                                            .child(w.clone())
                                    })),
                            )
                        })
                        .when(self.create_table, |d| {
                            d.child(
                                div()
                                    .id("transfer-ddl-preview")
                                    .max_h(px(150.))
                                    .overflow_y_scroll()
                                    .p_2()
                                    .corner_md()
                                    .bg(rgb(p.bg))
                                    .border_1()
                                    .border_color(rgb(p.border))
                                    .child(highlighted_sql(plan.create_ddl.clone(), cx)),
                            )
                        })
                        .into_any_element(),
                    Some(Err(err)) => div()
                        .text_color(rgb(p.muted))
                        .child(err.clone())
                        .into_any_element(),
                    None => div().into_any_element(),
                },
            })
            .when(self.running, |d| {
                let n = self.progress.copied_rows.load(Ordering::Relaxed);
                d.child(
                    div()
                        .text_color(rgb(p.accent))
                        .child(trf!("Copying… {count} rows transferred", count = thousands(n))),
                )
            })
            .when_some(self.outcome.as_ref(), |d, res| match res {
                Ok(sum) => d.child(
                    div()
                        .p_2()
                        .corner_md()
                        .bg(with_alpha(p.success, 0.12))
                        .text_color(rgb(p.success))
                        .child(trf!("Copied {count} rows in {secs}s.", count = thousands(sum.rows_copied), secs = format!("{:.2}", sum.elapsed.as_secs_f64()))),
                ),
                Err(err) => d.child(
                    div()
                        .p_2()
                        .corner_md()
                        .bg(with_alpha(p.danger, 0.12))
                        .text_color(rgb(p.danger))
                        .child(err.clone()),
                ),
            })
            .when_some(
                validation.as_ref().and_then(|v| v.as_ref().err()),
                |d, msg| d.child(div().text_color(rgb(p.muted)).child(msg.clone())),
            );

        let footer = div()
            .flex()
            .items_center()
            .justify_end()
            .gap_2()
            .child(
                if self.running {
                    danger_button(
                        "transfer-cancel",
                        if self.cancelling {
                            tr("Cancelling…")
                        } else {
                            tr("Cancel")
                        },
                        None,
                    )
                    .disabled(self.cancelling)
                } else {
                    ghost_button("transfer-close", tr("Close"), None)
                }
                .size(ButtonSize::Dialog)
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    this.cancel_or_close(cx);
                })),
            )
            .child(
                primary_button("transfer-start", tr("Copy Table"), None)
                    .size(ButtonSize::Dialog)
                    .disabled(!can_start)
                    .loading(self.running)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.start_transfer(cx);
                    })),
            );

        let weak_close = cx.entity().downgrade();

        let subtitle = div()
            .type_role(TypeRole::Secondary)
            .text_color(rgb(p.muted))
            .child(format!("{} · {}", self.src_conn_name, self.src_object))
            .into_any_element();

        modal_shell(
            "transfer-modal",
            size,
            window.viewport_size(),
            policy,
            allow_esc,
            move |_, cx| {
                weak_close
                    .update(cx, |this, cx| this.cancel_or_close(cx))
                    .ok();
            },
            tr("Copy Table to Another Database"),
            Some(subtitle),
            body,
            None,
            footer,
            cx,
        )
        .track_focus(&self.focus)
        .focus_trap("transfer-dialog-trap", &self.focus)
        .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::{validate_multi_transfer_target, validate_single_transfer_target};
    use manta_core::connection::{AccessMode, ConnectionConfig, EngineKind, EnvTag, WorktreeKey};

    #[test]
    fn target_validation_rejects_non_transfer_engines_even_when_writable() {
        let src_key = WorktreeKey::new("src", "app_db");
        let mut redis = ConnectionConfig::new("Cache", EngineKind::Redis, EnvTag::Local);
        redis.id = "dst-redis".into();
        redis.access_mode = AccessMode::AutoApprove;

        let mut mongo = ConnectionConfig::new("Docs", EngineKind::MongoDb, EnvTag::Local);
        mongo.id = "dst-mongo".into();
        mongo.access_mode = AccessMode::AutoApprove;

        let mut pg = ConnectionConfig::new("Target PG", EngineKind::Postgres, EnvTag::Local);
        pg.id = "dst-pg".into();
        pg.access_mode = AccessMode::AutoApprove;

        for unsupported in [&redis, &mongo] {
            let single = validate_single_transfer_target(
                &src_key,
                "users",
                unsupported,
                "db0",
                "users_copy",
                "",
                true,
                true,
            );
            assert!(
                single.is_err(),
                "{:?} must be rejected in single-table validation",
                unsupported.engine
            );

            let multi = validate_multi_transfer_target(
                &src_key,
                Some(unsupported),
                "db0",
                "",
                "",
                true,
                true,
                1,
            );
            assert!(
                multi.is_some(),
                "{:?} must be rejected in multi-table validation",
                unsupported.engine
            );
        }

        assert!(
            validate_single_transfer_target(
                &src_key,
                "users",
                &pg,
                "app_db",
                "users_copy",
                "",
                true,
                true,
            )
            .is_ok()
        );
        assert!(
            validate_multi_transfer_target(&src_key, Some(&pg), "app_db", "", "", true, true, 1)
                .is_none()
        );
    }
}
