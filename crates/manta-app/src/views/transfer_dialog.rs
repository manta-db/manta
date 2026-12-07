//! Modal dialog for copying / transferring a table (schema + data) to another database or
//! connection — including cross-engine type conversion with live DDL preview and warnings.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::base::FocusTrapElement as _;
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::{Disableable as _, Icon, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use manta_app::export::dialog::thousands;
use manta_app::form::engine_label;
use manta_app::grid::split_object_ref;
use manta_app::transfer::{
    TransferProgress, TransferRequest, TransferSummary, build_transfer_plan, run_table_transfer,
    validate_transfer_target,
};
use manta_app::ui::chrome::{ModalKind, modal_shell, modal_spec};
use manta_app::ui::components::{danger_button, ghost_button, primary_button};
use manta_app::ui::theme_runtime::{mono_font, palette, with_alpha};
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
            .position(|c| c.id == src_key.connection_id && c.access_mode != AccessMode::ReadOnly)
            .or_else(|| {
                connections
                    .iter()
                    .position(|c| c.access_mode != AccessMode::ReadOnly)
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
                    c.default_database.clone()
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
            InputState::new(window, cx).placeholder("Type target database name to confirm")
        });
        let s1 = cx.subscribe(&target_table_input, |this: &mut Self, _, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::Change) {
                this.outcome = None;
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
                .ok_or_else(|| format!("Table `{obj}` not found"))
        });
        self.schema_task = cx.spawn(async move |this, cx| {
            let res = match job.await {
                Ok(r) => r,
                Err(e) => Err(format!("schema task failed: {e}")),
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
                Err(e) => Err(format!("database list task failed: {e}")),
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
                conn.default_database.clone().unwrap_or_else(|| "main".into())
            };
            self.target_db = default_db.clone();
            self.target_databases = vec![default_db];
            let (_, bare) = split_object_ref(self.src_engine, &self.src_object);
            let suggested = if conn.id == self.src_key.connection_id {
                format!("{bare}_copy")
            } else {
                bare.to_string()
            };
            self.target_table_input
                .update(cx, |st, cx| st.set_value(suggested, window, cx));
            self.prod_confirm_input
                .update(cx, |st, cx| st.set_value("", window, cx));
            self.load_target_databases(cx);
        }
        cx.notify();
    }

    fn start_transfer(&mut self, cx: &mut Context<Self>) {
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
        if let Err(err) = validate_transfer_target(
            &self.src_key.connection_id,
            &self.src_key.database,
            &self.src_object,
            &dst_conn.id,
            &self.target_db,
            &target_table,
            dst_conn.access_mode,
            dst_conn.env_tag,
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
                .map_err(|e| format!("Source driver error: {e}"))?;
            let dst_driver = manager
                .driver(&dst_conn_id)
                .await
                .map_err(|e| format!("Target driver error: {e}"))?;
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
                Err(e) => Err(format!("Transfer task failed: {e}")),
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

    fn cancel_or_close(&mut self, cx: &mut Context<Self>) {
        if self.running {
            self.cancelling = true;
            self.progress.cancel.store(true, Ordering::SeqCst);
            cx.notify();
        } else {
            cx.emit(TransferEvent::Closed);
        }
    }
}

impl Render for TransferDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette(cx);
        let mono = mono_font(cx);
        let (size, policy, allow_esc) = modal_spec(ModalKind::BackupRestore, self.running, false);

        let dst_conn = self.target_conn().cloned();
        let target_table = self.target_table_input.read(cx).value().to_string();
        let prod_confirm = self.prod_confirm_input.read(cx).value().to_string();

        let plan_result = match (&self.source_schema, &dst_conn) {
            (Ok(Some(schema)), Some(dc)) => Some(build_transfer_plan(
                schema,
                self.src_engine,
                dc.engine,
                &target_table,
                self.if_not_exists,
            )),
            _ => None,
        };

        let validation = dst_conn.as_ref().map(|dc| {
            validate_transfer_target(
                &self.src_key.connection_id,
                &self.src_key.database,
                &self.src_object,
                &dc.id,
                &self.target_db,
                &target_table,
                dc.access_mode,
                dc.env_tag,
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
            .unwrap_or_else(|| "Select connection…".into());
        let conn_picker = ghost_button(
            "transfer-dst-conn",
            cur_conn_label,
            Some(IconName::ChevronDown),
        )
        .small()
        .disabled(self.running)
        .dropdown_menu(move |mut m, _, _| {
            for (idx, c) in conns_for_menu.iter().enumerate() {
                let w = weak.clone();
                let ro = c.access_mode == AccessMode::ReadOnly;
                let label = if ro {
                    format!("{} ({}) — read-only", c.name, engine_label(c.engine))
                } else {
                    format!("{} ({})", c.name, engine_label(c.engine))
                };
                m = m.item(PopupMenuItem::new(label).disabled(ro).on_click(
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
        .small()
        .loading(self.loading_dbs)
        .disabled(self.running || self.loading_dbs || dbs_for_menu.is_empty())
        .dropdown_menu(move |mut m, _, _| {
            for db in &dbs_for_menu {
                let w = weak_db.clone();
                let pick = db.clone();
                m = m.item(PopupMenuItem::new(db.clone()).on_click(move |_, window, cx| {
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
            .text_xs()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .p_2()
                    .rounded(px(6.))
                    .bg(rgb(p.sidebar2))
                    .border_1()
                    .border_color(rgb(p.border))
                    .child(div().text_color(rgb(p.muted)).child("Source:"))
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
                    .child(div().w(px(80.)).text_color(rgb(p.muted)).child("Target"))
                    .child(conn_picker)
                    .child(db_picker),
            )
            .when_some(self.dbs_error.as_ref(), |d, err| {
                d.child(
                    div()
                        .pl(px(88.))
                        .text_size(px(11.))
                        .text_color(rgb(p.warning))
                        .child(format!("Could not list target databases: {err}")),
                )
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().w(px(80.)).text_color(rgb(p.muted)).child("Table name"))
                    .child(
                        div()
                            .w(px(260.))
                            .font_family(mono.clone())
                            .child(Input::new(&self.target_table_input).small()),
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
                        Checkbox::new("transfer-opt-ddl")
                            .label("Create table (DDL)")
                            .checked(self.create_table)
                            .disabled(self.running)
                            .on_click(cx.listener(|this, v: &bool, _, cx| {
                                this.create_table = *v;
                                this.outcome = None;
                                cx.notify();
                            })),
                    )
                    .child(
                        Checkbox::new("transfer-opt-ine")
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
                        Checkbox::new("transfer-opt-data")
                            .label("Copy data")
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
                            .rounded(px(6.))
                            .bg(with_alpha(p.danger, 0.10))
                            .border_1()
                            .border_color(with_alpha(p.danger, 0.45))
                            .child(
                                div()
                                    .text_color(rgb(p.danger))
                                    .child(format!("Production target — type `{}`:", self.target_db)),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .child(Input::new(&self.prod_confirm_input).xsmall()),
                            ),
                    )
                },
            )
            .child(match &self.source_schema {
                Ok(None) => div()
                    .text_color(rgb(p.muted))
                    .child("Loading source table schema…")
                    .into_any_element(),
                Err(err) => div()
                    .text_color(rgb(p.danger))
                    .child(format!("Could not load schema: {err}"))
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
                                    .rounded(px(6.))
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
                                    .rounded(px(6.))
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
                        .child(format!("Copying… {} rows transferred", thousands(n))),
                )
            })
            .when_some(self.outcome.as_ref(), |d, res| match res {
                Ok(sum) => d.child(
                    div()
                        .p_2()
                        .rounded(px(6.))
                        .bg(with_alpha(p.success, 0.12))
                        .text_color(rgb(p.success))
                        .child(format!(
                            "Copied {} rows in {:.2}s.",
                            thousands(sum.rows_copied),
                            sum.elapsed.as_secs_f64()
                        )),
                ),
                Err(err) => d.child(
                    div()
                        .p_2()
                        .rounded(px(6.))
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
                            "Cancelling…"
                        } else {
                            "Cancel"
                        },
                        None,
                    )
                    .disabled(self.cancelling)
                } else {
                    ghost_button("transfer-close", "Close", None)
                }
                .small()
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    this.cancel_or_close(cx);
                })),
            )
            .child(
                primary_button("transfer-start", "Copy Table", None)
                    .small()
                    .disabled(!can_start)
                    .loading(self.running)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.start_transfer(cx);
                    })),
            );

        let weak_close = cx.entity().downgrade();

        let subtitle = div()
            .text_xs()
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
            "Copy Table to Another Database",
            Some(subtitle),
            body,
            None,
            footer,
            cx,
        )
        .track_focus(&self.focus)
        .focus_trap("transfer-dialog-trap", &self.focus)
    }
}
