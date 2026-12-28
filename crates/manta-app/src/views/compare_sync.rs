//! Option B 3-Pane IDE Diff view for Compare & Sync (Schema + Rows).
//!
//! Layout:
//! 1. Top Config Bar (40px, responsive): `Schema | Rows` toggle, Source/Target endpoint
//!    pickers (`Connection ▾`, lazy `Database ▾`, PG `Schema ▾`), `Swap ⇄`, and `Compare`/`Cancel`.
//! 2. Summary & Filter Strip (30px): clickable status filter chips (`+`, `~`, `−`, `=`),
//!    search input, and `Safe` / `All` / `None` bulk selection buttons.
//! 3. Main Diff Pane: Schema Master-Detail split or Rows sub-bar + virtualized `uniform_list` grid.
//! 4. Always-visible resizable Live Bottom SQL Pane (`96.0..=380.0`, default `160.0`, collapsible).
//! 5. Sticky Footer Bar (36px), in-tab Confirmation Overlay (with DB name input for `EnvTag::Prod`),
//!    and bottom-left tab-local Toast.

use manta_app::i18n::tr;
use manta_app::trf;
use manta_app::ui::chrome::CornerExt as _;
use manta_app::ui::components::{
    InputSize, MantaInputExt as _, checkbox_sized, popover_frame, tooltip_sized,
};
use std::cell::{Cell, RefCell};
use std::collections::{BTreeSet, HashSet};
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::base::FocusTrapElement as _;
use manta_app::ui::button::{ButtonSize, MantaButton};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Escape, Input, InputEvent, InputState};
use manta_app::ui::menu::{DropdownMenuExt as _, MenuItem};
use gpui_kit::component::popover::Popover;
use gpui_kit::component::scroll::{Scrollbar, ScrollbarMode};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Disableable as _, Icon};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use manta_app::compare::presets::{ComparePreset, ComparePresetStore, PresetEndpoint};
use manta_app::compare::row_diff::{ROW_COMPARE_CAP, RowDiffResult, fetch_and_diff_rows};
use manta_app::compare::row_sql::compile_row_sync;
use manta_app::compare::schema_diff::{
    DdlObjectDiff, DdlObjectInput, DdlObjectKind, DiffLineKind, SchemaDiff, SchemaDiffItem,
    SchemaItemKind, TableSchemaDiff, diff_ddl_lines, diff_ddl_objects, diff_schemas,
    identifiers_case_sensitive,
};
use manta_app::compare::schema_sql::{CompiledSyncScript, compile_schema_sync};
use manta_app::compare::{
    CompareMode, DiffStatus, EndpointSpec, SyncCapability, engines_schema_sync_compatible,
    sync_capability,
};
use manta_app::ddl::ddl_dialect;
use manta_app::form::engine_label;
use manta_app::grid::{cell_preview, check_filter, column_width_with_metrics, object_ref};
use manta_app::ui::chrome::{
    ModalKind, TypeStyleExt, access_mode_label, env_label, modal_shell, modal_spec,
    partition_toolbar_actions, pane_footer_frame, segmented_switch, sub_strip_frame, ui_rem,
};
use manta_app::ui::components::{
    ACCESS_PILL_ALPHA, access_pill_colors, composite, danger_button, empty_view, ghost_button,
    icon_button, primary_button, section_label,
};
use manta_app::ui::shortcuts::{COMPARE_SYNC, CloseOverlay};
use manta_app::ui::theme_runtime::{
    current_ui_prefs, mono_font, mono_font_size, palette, ui_scale_factor,
};
use manta_app::ui::tokens::{
    GridMetrics, PANE_FOOTER_HEIGHT, Palette, SUB_STRIP_HEIGHT, TypeRole, env_color,
};
use manta_core::connection::{AccessMode, ConnectionConfig, EngineKind, EnvTag, WorktreeKey};
use manta_core::engine_spec::{ConnectionFormKind, SqlParserDialectKind};
use manta_core::driver::{
    DriverAdapter, DriverProvider as _, ObjectSchema, QueryResult, RoutineKind, ScriptRunResult,
    Value,
};
use manta_core::policy::{ExecutionIntent, check_execution};
use manta_drivers::manager::ConnectionManager;
use tokio::task::AbortHandle;

use crate::views::HoistedModalChanged;
use crate::views::compare_sync::helpers::*;
use crate::views::data_grid::width_probe;
use crate::views::schema_inspector::highlighted_sql;

const SQL_HEADER_H: f32 = 28.0;
const SQL_PANE_MIN_H: f32 = 96.0;
const SQL_PANE_MAX_H: f32 = 380.0;
const SQL_PANE_DEFAULT_H: f32 = 160.0;
const SQL_PREVIEW_MAX_STMTS: usize = 300;
const SCHEMA_MASTER_W: f32 = 250.0;
const SCHEMA_TABLE_ROW_H: f32 = 30.0;
const COPIED_RESET_DELAY: Duration = Duration::from_secs(2);
const TOAST_AUTO_DISMISS: Duration = Duration::from_secs(8);

/// Events emitted by [`CompareSyncView`] to its host pane (`Shell`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CompareSyncEvent {
    OpenInQuery {
        target_key: WorktreeKey,
        sql: String,
    },
    TargetMutated(WorktreeKey),
}

impl EventEmitter<CompareSyncEvent> for CompareSyncView {}
impl EventEmitter<HoistedModalChanged> for CompareSyncView {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EndpointSide {
    Source,
    Target,
}

#[derive(Debug, Clone, Copy)]
struct SplitterDrag {
    start_y: f32,
    start_height: f32,
}

#[derive(Debug, Clone)]
enum CompareToast {
    Applied {
        statements_executed: u64,
        rows_affected: u64,
        elapsed_ms: u64,
    },
    Failed {
        message: String,
        rolled_back: bool,
        wrap_tx: bool,
    },
}

/// Option B 3-Pane IDE Diff GPUI view for Schema & Row comparison and sync.
pub struct CompareSyncView {
    connections: Vec<ConnectionConfig>,
    manager: Arc<ConnectionManager>,
    runtime: tokio::runtime::Handle,
    session: CompareSessionState,

    filters: StatusFilters,
    object_filter: SchemaObjectFilter,
    presets: Vec<ComparePreset>,
    active_preset_id: Option<String>,
    saving_preset: bool,
    preset_name_input: Entity<InputState>,
    search_input: Entity<InputState>,
    where_input: Entity<InputState>,
    where_error: Option<String>,
    prod_confirm_input: Entity<InputState>,
    keys_popover_open: bool,

    sql_pane_height: f32,
    sql_pane_collapsed: bool,
    splitter_drag: Option<SplitterDrag>,
    copied_sql: bool,
    copied_seq: u64,

    apply_job: Option<AbortHandle>,
    toast: Option<CompareToast>,
    toast_gen: u64,
    toast_timer: Option<Task<()>>,

    schema_list_scroll: UniformListScrollHandle,
    rows_list_scroll: UniformListScrollHandle,
    rows_h_scroll: ScrollHandle,
    row_col_widths: RefCell<Option<(GridMetrics, Vec<Pixels>)>>,
    row_display_order: Vec<usize>,
    /// Cached filtered row-entry indices for the Rows grid. Recomputed only when
    /// `row_diff`, the status filters, or the search query change — never per frame.
    row_filter_cache: RowFilterCache,

    focus: FocusHandle,
    /// The pane's width, measured each frame so the header can fold its controls.
    toolbar_width: Rc<Cell<Pixels>>,
    confirm_cancel_focus: FocusHandle,
    confirm_trap_focus: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

impl Focusable for CompareSyncView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Drop for CompareSyncView {
    fn drop(&mut self) {
        self.session.abort_all_jobs();
        if let Some(job) = self.apply_job.take() {
            job.abort();
        }
    }
}

impl CompareSyncView {
    pub fn new(
        connections: Vec<ConnectionConfig>,
        initial_source: Option<EndpointSpec>,
        manager: Arc<ConnectionManager>,
        runtime: tokio::runtime::Handle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let search_input = cx.new(|cx| InputState::new(window, cx).placeholder(tr("Filter objects…")));
        let preset_name_input =
            cx.new(|cx| InputState::new(window, cx).placeholder(tr("Preset name (e.g. Staging → Prod)")));
        let where_input =
            cx.new(|cx| InputState::new(window, cx).placeholder(tr("Optional filter (e.g. id > 0)")));
        let prod_confirm_input = cx.new(|cx| InputState::new(window, cx).placeholder(tr("database")));

        let subscriptions = vec![
            cx.subscribe(&search_input, |this: &mut Self, _, ev: &InputEvent, cx| {
                if matches!(ev, InputEvent::Change) {
                    this.on_filters_changed(cx);
                    cx.notify();
                }
            }),
            cx.subscribe(
                &preset_name_input,
                |this: &mut Self, _, ev: &InputEvent, cx| match ev {
                    InputEvent::PressEnter { .. } if this.saving_preset => {
                        this.commit_save_preset(cx);
                    }
                    InputEvent::Change => cx.notify(),
                    _ => {}
                },
            ),
            cx.subscribe(&where_input, |this: &mut Self, _, ev: &InputEvent, cx| match ev {
                InputEvent::Change => {
                    this.where_error = None;
                    cx.notify();
                }
                InputEvent::PressEnter { .. }
                    if this.session.mode == CompareMode::Rows
                        && !this.session.comparing
                        && !this.session.applying =>
                {
                    this.start_compare(cx);
                }
                _ => {}
            }),
            cx.subscribe(
                &prod_confirm_input,
                |_: &mut Self, _, ev: &InputEvent, cx| {
                    if matches!(ev, InputEvent::Change) {
                        cx.notify();
                    }
                },
            ),
        ];

        let mut session = CompareSessionState::default();
        if let Some(src) = initial_source {
            session.source.spec = Some(src);
        } else if let Some(first) = connections.first() {
            session.source.spec = Some(endpoint_from_config(first));
        }

        let presets = ComparePresetStore::default_path()
            .map(|p| ComparePresetStore::load_from(&p))
            .unwrap_or_default();

        let mut view = Self {
            connections,
            manager,
            runtime,
            session,
            filters: StatusFilters::default(),
            object_filter: SchemaObjectFilter::All,
            presets,
            active_preset_id: None,
            saving_preset: false,
            preset_name_input,
            search_input,
            where_input,
            where_error: None,
            prod_confirm_input,
            keys_popover_open: false,
            sql_pane_height: SQL_PANE_DEFAULT_H,
            sql_pane_collapsed: false,
            splitter_drag: None,
            copied_sql: false,
            copied_seq: 0,
            apply_job: None,
            toast: None,
            toast_gen: 0,
            toast_timer: None,
            schema_list_scroll: UniformListScrollHandle::new(),
            rows_list_scroll: UniformListScrollHandle::new(),
            rows_h_scroll: ScrollHandle::new(),
            row_col_widths: RefCell::new(None),
            row_display_order: Vec::new(),
            row_filter_cache: RowFilterCache::default(),
            focus: cx.focus_handle(),
            toolbar_width: Rc::default(),
            confirm_cancel_focus: cx.focus_handle(),
            confirm_trap_focus: cx.focus_handle(),
            _subscriptions: subscriptions,
        };

        if view.session.source.spec.is_some() {
            view.load_endpoint_metadata(EndpointSide::Source, false, cx);
        }
        view
    }

    pub fn set_connections(&mut self, connections: Vec<ConnectionConfig>, cx: &mut Context<Self>) {
        self.connections = connections;
        let mut reset_needed = false;
        let mut reload_src = false;
        let mut reload_tgt = false;

        if let Some(src) = &mut self.session.source.spec {
            if let Some(cfg) = self.connections.iter().find(|c| c.id == src.connection_id) {
                let db_filled = src.database.is_empty() && cfg.default_database.is_some();
                update_endpoint_from_config(src, cfg);
                if db_filled {
                    reload_src = true;
                }
            } else {
                self.session.source.clear();
                reset_needed = true;
            }
        }

        if let Some(tgt) = &mut self.session.target.spec {
            if let Some(cfg) = self.connections.iter().find(|c| c.id == tgt.connection_id) {
                let db_filled = tgt.database.is_empty() && cfg.default_database.is_some();
                update_endpoint_from_config(tgt, cfg);
                if db_filled {
                    reload_tgt = true;
                }
            } else {
                self.session.target.clear();
                reset_needed = true;
            }
        }

        if reset_needed {
            self.session.clear_stale_compare_state();
            self.keys_popover_open = false;
            *self.row_col_widths.borrow_mut() = None;
            self.row_display_order.clear();
            self.row_filter_cache.clear();
        } else {
            self.session.recompile_script();
        }

        if reload_src {
            self.load_endpoint_metadata(EndpointSide::Source, false, cx);
        }
        if reload_tgt {
            self.load_endpoint_metadata(EndpointSide::Target, false, cx);
        }
        cx.notify();
    }

    fn slot_mut(&mut self, side: EndpointSide) -> &mut EndpointSlot {
        match side {
            EndpointSide::Source => &mut self.session.source,
            EndpointSide::Target => &mut self.session.target,
        }
    }

    fn slot(&self, side: EndpointSide) -> &EndpointSlot {
        match side {
            EndpointSide::Source => &self.session.source,
            EndpointSide::Target => &self.session.target,
        }
    }

    fn pick_connection(&mut self, side: EndpointSide, conn_id: &str, cx: &mut Context<Self>) {
        let Some(cfg) = self.connections.iter().find(|c| c.id == conn_id).cloned() else {
            return;
        };
        self.keys_popover_open = false;
        self.where_error = None;
        self.session.clear_stale_compare_state();
        *self.row_col_widths.borrow_mut() = None;
        self.row_display_order.clear();
        self.row_filter_cache.clear();

        let slot = self.slot_mut(side);
        slot.clear();
        slot.spec = Some(endpoint_from_config(&cfg));

        let load_objects = self.session.mode == CompareMode::Rows;
        self.load_endpoint_metadata(side, load_objects, cx);
        self.session.refresh_common_tables();
        cx.notify();
    }

    fn pick_database(&mut self, side: EndpointSide, database: String, cx: &mut Context<Self>) {
        if self.slot(side).spec.is_none() {
            return;
        }
        if should_skip_pick_database(self.slot(side), &database, self.session.mode) {
            self.keys_popover_open = false;
            cx.notify();
            return;
        }
        self.keys_popover_open = false;
        self.where_error = None;
        self.session.clear_stale_compare_state();
        *self.row_col_widths.borrow_mut() = None;
        self.row_display_order.clear();
        self.row_filter_cache.clear();

        let Some(spec) = self.slot_mut(side).spec.as_mut() else {
            return;
        };
        spec.database = database;
        spec.schema = spec
            .engine
            .spec()
            .uses_schema_namespace
            .then(|| {
                spec.engine
                    .spec()
                    .default_schema
                    .unwrap_or("public")
                    .to_string()
            });
        let slot = self.slot_mut(side);
        slot.pg_schemas.clear();
        slot.objects.clear();
        slot.objects_ready = false;

        let load_objects = self.session.mode == CompareMode::Rows;
        self.load_endpoint_metadata(side, load_objects, cx);
        self.session.refresh_common_tables();
        cx.notify();
    }

    fn pick_pg_schema(&mut self, side: EndpointSide, schema: String, cx: &mut Context<Self>) {
        self.keys_popover_open = false;
        self.where_error = None;
        self.session.clear_stale_compare_state();
        *self.row_col_widths.borrow_mut() = None;
        self.row_display_order.clear();
        self.row_filter_cache.clear();

        if let Some(spec) = self.slot_mut(side).spec.as_mut() {
            spec.schema = Some(schema);
        }
        self.session.refresh_common_tables();
        cx.notify();
    }

    fn swap_endpoints(&mut self, cx: &mut Context<Self>) {
        if self.session.applying {
            return;
        }
        let had_confirm = self.session.confirm_open;
        self.keys_popover_open = false;
        self.where_error = None;
        self.session.swap_endpoints();
        if had_confirm && !self.session.confirm_open {
            cx.emit(HoistedModalChanged);
        }
        *self.row_col_widths.borrow_mut() = None;
        self.row_display_order.clear();
        self.row_filter_cache.clear();

        // Reload metadata if either endpoint was mid-load or missing database list.
        let need_src_meta = self
            .session
            .source
            .spec
            .as_ref()
            .is_some_and(|s| needs_endpoint_meta_reload(&self.session.source, s));
        let need_tgt_meta = self
            .session
            .target
            .spec
            .as_ref()
            .is_some_and(|t| needs_endpoint_meta_reload(&self.session.target, t));
        let load_objs = self.session.mode == CompareMode::Rows;
        if need_src_meta {
            self.load_endpoint_metadata(EndpointSide::Source, load_objs, cx);
        } else if load_objs && self.session.source.spec.is_some() && !self.session.source.objects_ready {
            self.load_endpoint_metadata(EndpointSide::Source, true, cx);
        }
        if need_tgt_meta {
            self.load_endpoint_metadata(EndpointSide::Target, load_objs, cx);
        } else if load_objs && self.session.target.spec.is_some() && !self.session.target.objects_ready {
            self.load_endpoint_metadata(EndpointSide::Target, true, cx);
        }
        cx.notify();
    }

    fn switch_mode(&mut self, mode: CompareMode, window: &mut Window, cx: &mut Context<Self>) {
        if self.session.mode == mode || self.session.comparing || self.session.applying {
            return;
        }
        self.session.mode = mode;
        self.keys_popover_open = false;
        self.where_error = None;
        self.session.compare_error = None;
        self.set_confirm_open(false, cx);
        let placeholder = match mode {
            CompareMode::Schema => tr("Filter tables…"),
            CompareMode::Rows => tr("Filter keys/values…"),
        };
        self.search_input
            .update(cx, |inp, cx| inp.set_placeholder(placeholder, window, cx));

        if mode == CompareMode::Rows {
            self.ensure_rows_metadata_loaded(cx);
            self.session.refresh_common_tables();
        }
        self.session.recompile_script();
        cx.notify();
    }

    fn ensure_rows_metadata_loaded(&mut self, cx: &mut Context<Self>) {
        for side in [EndpointSide::Source, EndpointSide::Target] {
            if should_fetch_rows_metadata(self.slot(side)) {
                self.load_endpoint_metadata(side, true, cx);
            }
        }
    }

    fn load_endpoint_metadata(
        &mut self,
        side: EndpointSide,
        also_load_objects: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(spec) = self.slot(side).spec.clone() else {
            return;
        };
        let slot = self.slot_mut(side);
        if let Some(prev) = slot.meta_job.take() {
            prev.abort();
        }
        slot.meta_gen = slot.meta_gen.wrapping_add(1);
        slot.meta_loading = true;
        let have_dbs = !slot.databases.is_empty();
        let have_objects = slot.objects_ready;
        slot.meta_loading_objects = also_load_objects && !have_objects;
        slot.meta_error = None;
        let generation = slot.meta_gen;
        let manager = self.manager.clone();

        let job = self.runtime.spawn(async move {
            let driver = manager.driver(&spec.connection_id).await?;
            let databases = if have_dbs {
                Vec::new()
            } else {
                driver.list_databases().await?
            };
            let active_db = resolve_active_database(&spec, &databases);
            let pg_schemas = if spec.engine.spec().uses_schema_namespace {
                fetch_endpoint_schemas(&*driver, spec.engine, &active_db).await
            } else {
                Vec::new()
            };
            let objects = if also_load_objects && !have_objects {
                Some(driver.get_schema(&active_db, None).await?.objects)
            } else {
                None
            };
            Ok::<_, manta_core::MantaError>((databases, active_db, pg_schemas, objects))
        });

        let abort = job.abort_handle();
        self.slot_mut(side).meta_job = Some(abort);

        cx.spawn(async move |this, cx| {
            let res = match job.await {
                Ok(r) => r.map_err(|e| e.to_string()),
                Err(e) if e.is_cancelled() => return,
                Err(e) => Err(trf!("Metadata load failed: {err}", err = e)),
            };
            this.update(cx, |this, cx| {
                let in_rows_mode = this.session.mode == CompareMode::Rows;
                let slot = this.slot_mut(side);
                if slot.meta_gen != generation {
                    return;
                }
                slot.meta_job = None;
                slot.meta_loading = false;
                slot.meta_loading_objects = false;
                let mut should_retry_objects = false;
                match res {
                    Ok((dbs, active_db, pg_schemas, objects)) => {
                        if !dbs.is_empty() {
                            slot.databases = dbs;
                        }
                        if let Some(ep) = &mut slot.spec {
                            if ep.database.is_empty() && !active_db.is_empty() {
                                ep.database = active_db;
                            }
                            if ep.engine.spec().uses_schema_namespace && !pg_schemas.is_empty() {
                                ep.schema = resolve_schema_selection(
                                    &pg_schemas,
                                    ep.schema.as_deref(),
                                    ep.engine.spec().default_schema,
                                );
                            }
                        }
                        if !pg_schemas.is_empty() {
                            slot.pg_schemas = pg_schemas;
                        }
                        if let Some(objs) = objects {
                            slot.objects = objs;
                            slot.objects_ready = true;
                        } else if in_rows_mode && !slot.objects_ready {
                            should_retry_objects = true;
                        }
                        this.session.refresh_common_tables();
                    }
                    Err(err) => {
                        slot.meta_error = Some(err);
                    }
                }
                if should_retry_objects {
                    this.load_endpoint_metadata(side, true, cx);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn start_compare(&mut self, cx: &mut Context<Self>) {
        if self.session.applying {
            return;
        }
        let (Some(src), Some(tgt)) = (
            self.session.source.spec.clone(),
            self.session.target.spec.clone(),
        ) else {
            return;
        };

        self.where_error = None;
        if self.session.mode == CompareMode::Rows {
            let Some(table_info) = self.session.selected_common_table().cloned() else {
                self.session.compare_error = Some(tr("Select a common table to compare rows.").into());
                cx.notify();
                return;
            };
            if self.session.selected_key_columns.is_empty() {
                self.session.compare_error =
                    Some(tr("Select at least one key column to compare rows.").into());
                cx.notify();
                return;
            }
            let raw_where = self.where_input.read(cx).value().to_string();
            let src_ref = object_ref(
                src.engine,
                table_info.source.schema.as_deref().or(src.schema.as_deref()),
                &table_info.source.name,
            );
            let tgt_ref = object_ref(
                tgt.engine,
                table_info.target.schema.as_deref().or(tgt.schema.as_deref()),
                &table_info.target.name,
            );
            let validated = match check_filter(src.engine, AccessMode::ReadOnly, &src_ref, &raw_where)
                .and_then(|f| {
                    check_filter(tgt.engine, AccessMode::ReadOnly, &tgt_ref, &raw_where).map(|_| f)
                }) {
                Ok(f) => f,
                Err(err) => {
                    self.where_error = Some(err.clone());
                    self.session.compare_error = Some(trf!("Invalid WHERE filter: {err}", err = err));
                    cx.notify();
                    return;
                }
            };

            self.run_rows_compare(src, tgt, table_info, validated, cx);
            return;
        }

        self.run_schema_compare(src, tgt, cx);
    }

    fn run_schema_compare(
        &mut self,
        src: EndpointSpec,
        tgt: EndpointSpec,
        cx: &mut Context<Self>,
    ) {
        self.session.cancel_compare();
        self.session.comparing = true;
        self.session.compare_error = None;
        self.set_confirm_open(false, cx);
        let generation = self.session.compare_gen;
        let manager = self.manager.clone();

        let job = self.runtime.spawn(async move {
            let (src_drv, tgt_drv) = tokio::try_join!(
                manager.driver(&src.connection_id),
                manager.driver(&tgt.connection_id),
            )?;
            let (src_sum, tgt_sum) = tokio::try_join!(
                src_drv.get_schema(&src.database, None),
                tgt_drv.get_schema(&tgt.database, None),
            )?;
            let src_objs = src_sum.objects;
            let tgt_objs = tgt_sum.objects;
            let (src_ddl, tgt_ddl) = tokio::join!(
                fetch_endpoint_ddl_objects(src_drv.as_ref(), &src, &src_objs),
                fetch_endpoint_ddl_objects(tgt_drv.as_ref(), &tgt, &tgt_objs),
            );
            let mut diff = diff_schemas(
                src.engine,
                tgt.engine,
                &src_objs,
                &tgt_objs,
                src.schema.as_deref(),
                tgt.schema.as_deref(),
            );
            diff.objects = diff_ddl_objects(&src_ddl, &tgt_ddl, src.engine, tgt.engine);
            Ok::<_, manta_core::MantaError>((src_objs, tgt_objs, diff))
        });

        self.session.compare_job = Some(job.abort_handle());

        cx.spawn(async move |this, cx| {
            let res = match job.await {
                Ok(r) => r.map_err(|e| e.to_string()),
                Err(e) if e.is_cancelled() => return,
                Err(e) => Err(trf!("Schema compare failed: {err}", err = e)),
            };
            this.update(cx, |this, cx| {
                if this.session.compare_gen != generation {
                    return;
                }
                this.session.compare_job = None;
                this.session.comparing = false;
                match res {
                    Ok((src_objs, tgt_objs, diff)) => {
                        this.session.source.objects = src_objs;
                        this.session.source.objects_ready = true;
                        this.session.target.objects = tgt_objs;
                        this.session.target.objects_ready = true;
                        this.session.refresh_common_tables();
                        this.session.schema_diff = Some(diff);
                        this.session.selected_table_idx = None;
                        this.session.selected_object_idx = None;
                        this.on_filters_changed(cx);
                        this.session.recompile_script();
                    }
                    Err(err) => {
                        this.session.compare_error = Some(err);
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn run_rows_compare(
        &mut self,
        src: EndpointSpec,
        tgt: EndpointSpec,
        table_info: CommonTableInfo,
        where_filter: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.session.cancel_compare();
        self.session.comparing = true;
        self.session.compare_error = None;
        self.set_confirm_open(false, cx);
        let generation = self.session.compare_gen;
        let key_columns = self.session.selected_key_columns.clone();
        let manager = self.manager.clone();

        let job = self.runtime.spawn(async move {
            let (src_drv, tgt_drv) = tokio::try_join!(
                manager.driver(&src.connection_id),
                manager.driver(&tgt.connection_id),
            )?;
            let src_ref = object_ref(
                src.engine,
                table_info.source.schema.as_deref().or(src.schema.as_deref()),
                &table_info.source.name,
            );
            let tgt_ref = object_ref(
                tgt.engine,
                table_info.target.schema.as_deref().or(tgt.schema.as_deref()),
                &table_info.target.name,
            );
            let (src_fresh, tgt_fresh) = tokio::try_join!(
                src_drv.get_schema(&src.database, Some(&src_ref)),
                tgt_drv.get_schema(&tgt.database, Some(&tgt_ref)),
            )?;
            let src_obj = src_fresh
                .objects
                .into_iter()
                .find(|o| o.kind.eq_ignore_ascii_case("table"))
                .unwrap_or(table_info.source);
            let tgt_obj = tgt_fresh
                .objects
                .into_iter()
                .find(|o| o.kind.eq_ignore_ascii_case("table"))
                .unwrap_or(table_info.target);

            fetch_and_diff_rows(
                &*src_drv,
                &src.database,
                src.engine,
                &src_obj,
                &*tgt_drv,
                &tgt.database,
                tgt.engine,
                &tgt_obj,
                &key_columns,
                where_filter.as_deref(),
                ROW_COMPARE_CAP,
            )
            .await
        });

        self.session.compare_job = Some(job.abort_handle());

        cx.spawn(async move |this, cx| {
            let res = match job.await {
                Ok(r) => r.map_err(|e| e.to_string()),
                Err(e) if e.is_cancelled() => return,
                Err(e) => Err(trf!("Row compare failed: {err}", err = e)),
            };
            this.update(cx, |this, cx| {
                if this.session.compare_gen != generation {
                    return;
                }
                this.session.compare_job = None;
                this.session.comparing = false;
                match res {
                    Ok(diff) => {
                        this.row_display_order = build_rows_display_order(&diff);
                        let m = current_ui_prefs(cx)
                            .grid_density
                            .metrics(mono_font_size(cx), ui_scale_factor(cx));
                        *this.row_col_widths.borrow_mut() =
                            Some((m, compute_rows_col_widths(&diff, &this.row_display_order, m)));
                        this.session.row_diff = Some(diff);
                        this.refresh_row_filter_cache(cx);
                        this.session.recompile_script();
                    }
                    Err(err) => {
                        this.session.compare_error = Some(err);
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn cancel_compare(&mut self, cx: &mut Context<Self>) {
        self.session.cancel_compare();
        cx.notify();
    }

    /// Called whenever status filters or the search query change.
    fn on_filters_changed(&mut self, cx: &App) {
        self.refresh_row_filter_cache(cx);
        self.sync_selected_table_after_filter(cx);
    }

    fn refresh_row_filter_cache(&mut self, cx: &App) {
        let query = self.search_input.read(cx).value().to_string();
        self.row_filter_cache
            .recompute(self.session.row_diff.as_ref(), self.filters, &query);
    }

    fn sync_selected_table_after_filter(&mut self, cx: &App) {
        if self.session.mode != CompareMode::Schema {
            return;
        }
        let Some(diff) = &self.session.schema_diff else {
            self.session.selected_table_idx = None;
            self.session.selected_object_idx = None;
            return;
        };
        let query = self.search_input.read(cx).value().to_string();
        let rows = build_schema_master_rows(diff, self.filters, self.object_filter, &query);
        if let Some(cur) = self.session.selected_table_idx
            && rows.iter().any(|r| matches!(r, MasterRow::Table(i) if *i == cur))
        {
            return;
        }
        if let Some(cur) = self.session.selected_object_idx
            && rows.iter().any(|r| matches!(r, MasterRow::Object(i) if *i == cur))
        {
            return;
        }
        self.session.selected_table_idx = None;
        self.session.selected_object_idx = None;
        for row in rows {
            match row {
                MasterRow::Table(i) => {
                    self.session.selected_table_idx = Some(i);
                    break;
                }
                MasterRow::Object(i) => {
                    self.session.selected_object_idx = Some(i);
                    break;
                }
                MasterRow::GroupHeader { .. } => {}
            }
        }
    }

    fn toggle_schema_object(&mut self, obj_idx: usize, cx: &mut Context<Self>) {
        if self.session.applying || self.is_schema_cross_engine() {
            return;
        }
        if let Some(diff) = &mut self.session.schema_diff {
            diff.toggle_object(obj_idx);
            self.session.recompile_script();
            cx.notify();
        }
    }

    fn load_preset(&mut self, preset_id: &str, cx: &mut Context<Self>) {
        let Some(preset) = self.presets.iter().find(|p| p.id == preset_id).cloned() else {
            return;
        };
        self.saving_preset = false;
        match apply_preset_to_session(&mut self.session, &self.connections, &preset) {
            Ok(()) => {
                self.active_preset_id = Some(preset.id.clone());
                let load_objs = self.session.mode == CompareMode::Rows;
                self.load_endpoint_metadata(EndpointSide::Source, load_objs, cx);
                self.load_endpoint_metadata(EndpointSide::Target, load_objs, cx);
            }
            Err(_) => {
                self.active_preset_id = None;
            }
        }
        cx.notify();
    }

    fn begin_save_preset(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let default_name = self
            .active_preset_id
            .as_deref()
            .and_then(|id| self.presets.iter().find(|p| p.id == id))
            .map(|p| p.name.clone())
            .unwrap_or_else(|| {
                let s = self
                    .session
                    .source
                    .spec
                    .as_ref()
                    .map_or("Source", |e| e.connection_name.as_str());
                let t = self
                    .session
                    .target
                    .spec
                    .as_ref()
                    .map_or("Target", |e| e.connection_name.as_str());
                format!("{s} → {t}")
            });
        self.saving_preset = true;
        self.preset_name_input.update(cx, |inp, cx| {
            inp.set_value(default_name, window, cx);
            inp.focus(window, cx);
        });
        cx.notify();
    }

    fn commit_save_preset(&mut self, cx: &mut Context<Self>) {
        let name = self.preset_name_input.read(cx).value().trim().to_string();
        if name.is_empty() {
            return;
        }
        let (Some(src), Some(tgt)) = (
            self.session.source.spec.as_ref(),
            self.session.target.spec.as_ref(),
        ) else {
            self.session.compare_error =
                Some(tr("Select both Source and Target connections before saving a preset.").into());
            self.saving_preset = false;
            cx.notify();
            return;
        };
        let id = self
            .active_preset_id
            .clone()
            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        let preset = ComparePreset {
            id: id.clone(),
            name,
            mode: self.session.mode,
            source: PresetEndpoint {
                connection_id: src.connection_id.clone(),
                database: src.database.clone(),
                schema: src.schema.clone(),
            },
            target: PresetEndpoint {
                connection_id: tgt.connection_id.clone(),
                database: tgt.database.clone(),
                schema: tgt.schema.clone(),
            },
            row_table: self.session.selected_row_table.clone(),
            key_columns: self.session.selected_key_columns.clone(),
        };
        ComparePresetStore::upsert(&mut self.presets, preset);
        if let Some(saved) = self
            .presets
            .iter()
            .find(|p| p.id == id || p.name.eq_ignore_ascii_case(self.preset_name_input.read(cx).value().trim()))
        {
            self.active_preset_id = Some(saved.id.clone());
        }
        if let Some(path) = ComparePresetStore::default_path()
            && let Err(e) = ComparePresetStore::save_to(&path, &self.presets)
        {
            self.session.compare_error = Some(e);
        }
        self.saving_preset = false;
        cx.notify();
    }

    fn delete_preset(&mut self, preset_id: &str, cx: &mut Context<Self>) {
        if ComparePresetStore::delete(&mut self.presets, preset_id) {
            if self.active_preset_id.as_deref() == Some(preset_id) {
                self.active_preset_id = None;
            }
            if let Some(path) = ComparePresetStore::default_path()
                && let Err(e) = ComparePresetStore::save_to(&path, &self.presets)
            {
                self.session.compare_error = Some(e);
            }
            cx.notify();
        }
    }

    fn apply_bulk_selection(&mut self, kind: BulkSelectionKind, cx: &mut Context<Self>) {
        if self.session.apply_bulk_selection(kind) {
            cx.notify();
        }
    }

    fn toggle_schema_table(&mut self, table_idx: usize, cx: &mut Context<Self>) {
        if self.session.applying || self.is_schema_cross_engine() {
            return;
        }
        if let Some(diff) = &mut self.session.schema_diff {
            diff.toggle_table(table_idx);
            self.session.recompile_script();
            cx.notify();
        }
    }

    fn toggle_schema_item(&mut self, table_idx: usize, item_idx: usize, cx: &mut Context<Self>) {
        if self.session.applying || self.is_schema_cross_engine() {
            return;
        }
        if let Some(diff) = &mut self.session.schema_diff {
            diff.toggle_item(table_idx, item_idx);
            self.session.recompile_script();
            cx.notify();
        }
    }

    fn toggle_row_entry(&mut self, entry_idx: usize, cx: &mut Context<Self>) {
        if self.session.applying {
            return;
        }
        if let Some(diff) = &mut self.session.row_diff
            && let Some(entry) = diff.entries.get_mut(entry_idx)
            && entry.status != DiffStatus::Identical
        {
            entry.checked = !entry.checked;
            self.session.recompile_script();
            cx.notify();
        }
    }

    fn is_schema_cross_engine(&self) -> bool {
        self.session.is_schema_cross_engine()
    }

    fn apply_block(&self) -> Option<ApplyBlockReason> {
        let truncated = self.session.row_diff.as_ref().is_some_and(RowDiffResult::is_truncated);
        apply_block_reason(
            self.session.mode,
            self.session.source.spec.as_ref(),
            self.session.target.spec.as_ref(),
            self.session.comparing,
            self.session.applying,
            truncated,
            self.session.cached_script.as_ref(),
        )
    }

    fn copy_sql(&mut self, cx: &mut Context<Self>) {
        let Some(script) = &self.session.cached_script else {
            return;
        };
        if script.is_empty() {
            return;
        }
        cx.write_to_clipboard(ClipboardItem::new_string(script.sql.clone()));
        self.copied_seq = self.copied_seq.wrapping_add(1);
        let seq = self.copied_seq;
        self.copied_sql = true;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(COPIED_RESET_DELAY).await;
            this.update(cx, |this, cx| {
                if this.copied_seq == seq {
                    this.copied_sql = false;
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn open_in_query(&mut self, cx: &mut Context<Self>) {
        let Some(tgt) = self.session.target.spec.as_ref() else {
            return;
        };
        let Some(script) = self.session.cached_script.as_ref() else {
            return;
        };
        if !can_open_in_query(
            Some(tgt),
            self.session.comparing,
            self.session.applying,
            Some(script),
        ) {
            return;
        }
        cx.emit(CompareSyncEvent::OpenInQuery {
            target_key: WorktreeKey::new(tgt.connection_id.clone(), tgt.database.clone()),
            sql: script.sql.clone(),
        });
    }

    /// Whether the Apply-Sync confirmation modal is currently open.
    pub fn has_confirm_open(&self) -> bool {
        self.session.confirm_open
    }

    /// Reclaims focus onto the Apply-Sync confirmation modal's Cancel button.
    pub fn focus_confirm_overlay(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.confirm_cancel_focus.focus(window, cx);
    }

    fn set_confirm_open(&mut self, open: bool, cx: &mut Context<Self>) {
        if self.session.confirm_open != open {
            self.session.confirm_open = open;
            cx.emit(HoistedModalChanged);
        }
    }

    fn open_confirm_overlay(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.apply_block().is_some() {
            return;
        }
        self.keys_popover_open = false;
        self.prod_confirm_input
            .update(cx, |inp, cx| inp.set_value("", window, cx));
        self.set_confirm_open(true, cx);
        self.confirm_cancel_focus.focus(window, cx);
        cx.notify();
    }

    fn close_confirm_overlay(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.session.applying {
            return;
        }
        self.set_confirm_open(false, cx);
        self.focus.focus(window, cx);
        cx.notify();
    }

    fn execute_apply_sync(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.apply_block().is_some() {
            return;
        }
        let Some(tgt) = self.session.target.spec.clone() else {
            return;
        };
        let typed = self.prod_confirm_input.read(cx).value().to_string();
        if !can_confirm_prod_apply(&tgt, &typed) {
            return;
        }
        let Some(script) = self.session.cached_script.clone() else {
            return;
        };

        self.set_confirm_open(false, cx);
        self.session.applying = true;
        self.focus.focus(window, cx);
        let manager = self.manager.clone();
        let statements = script.statements.clone();
        let wrap_tx = script.wrap_tx;
        let target_key = WorktreeKey::new(tgt.connection_id.clone(), tgt.database.clone());

        let job = self.runtime.spawn(async move {
            for stmt in &statements {
                check_execution(tgt.engine, tgt.access_mode, ExecutionIntent::Mutate, stmt)?;
            }
            let driver = manager.driver(&tgt.connection_id).await?;
            driver
                .execute_script(&tgt.database, &statements, wrap_tx, None)
                .await
        });

        self.apply_job = Some(job.abort_handle());

        cx.spawn(async move |this, cx| {
            let res: std::result::Result<ScriptRunResult, String> = match job.await {
                Ok(r) => r.map_err(|e| e.to_string()),
                Err(e) if e.is_cancelled() => return,
                Err(e) => Err(trf!("Apply task failed: {err}", err = e)),
            };
            this.update(cx, |this, cx| {
                this.apply_job = None;
                this.session.applying = false;
                match res {
                    Ok(run) => {
                        this.session.target.objects_ready = false;
                        this.show_toast(
                            CompareToast::Applied {
                                statements_executed: run.statements_executed,
                                rows_affected: run.total_rows_affected,
                                elapsed_ms: run.execution_time_ms,
                            },
                            cx,
                        );
                        cx.emit(CompareSyncEvent::TargetMutated(target_key));
                    }
                    Err(err) => {
                        this.show_toast(
                            CompareToast::Failed {
                                message: err,
                                rolled_back: wrap_tx,
                                wrap_tx,
                            },
                            cx,
                        );
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn show_toast(&mut self, toast: CompareToast, cx: &mut Context<Self>) {
        let sticky = matches!(toast, CompareToast::Failed { .. });
        self.toast_gen = self.toast_gen.wrapping_add(1);
        let generation = self.toast_gen;
        self.toast = Some(toast);
        self.toast_timer = if sticky {
            None
        } else {
            Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(TOAST_AUTO_DISMISS).await;
                this.update(cx, |this, cx| {
                    if this.toast_gen == generation {
                        this.toast = None;
                        this.toast_timer = None;
                        cx.notify();
                    }
                })
                .ok();
            }))
        };
        cx.notify();
    }

    fn dismiss_toast(&mut self, cx: &mut Context<Self>) {
        self.toast_gen = self.toast_gen.wrapping_add(1);
        self.toast = None;
        self.toast_timer = None;
        cx.notify();
    }

    fn handle_splitter_move(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        let Some(drag) = self.splitter_drag else {
            return;
        };
        if event.pressed_button != Some(MouseButton::Left) {
            self.splitter_drag = None;
            return;
        }
        let delta_up = drag.start_y - f32::from(event.position.y);
        let next = clamp_sql_pane_height(drag.start_height + delta_up);
        if (next - self.sql_pane_height).abs() > 0.25 {
            self.sql_pane_height = next;
            cx.notify();
        }
    }

    fn finish_splitter_drag(&mut self, cx: &mut Context<Self>) {
        if self.splitter_drag.take().is_some() {
            cx.notify();
        }
    }

    fn handle_escape(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.session.confirm_open {
            self.close_confirm_overlay(window, cx);
            return;
        }
        if self.saving_preset {
            self.saving_preset = false;
            self.focus.focus(window, cx);
            cx.notify();
            return;
        }
        if self.keys_popover_open {
            self.keys_popover_open = false;
            cx.notify();
            return;
        }
        if self.search_input.focus_handle(cx).is_focused(window) {
            self.search_input
                .update(cx, |s, cx| s.set_value("", window, cx));
            self.on_filters_changed(cx);
            self.focus.focus(window, cx);
            cx.notify();
            return;
        }
        cx.propagate();
    }

    /// The pane header's controls: Compare/Cancel (primary), the Schema/Rows switch and `⋯`,
    /// which holds Presets, Swap Endpoints and whatever the pane is too narrow for (Schema/Rows
    /// folds last but one, Compare last). The endpoint pickers live in `render_endpoints_strip`.
    pub fn header_controls(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let p = palette(cx);
        let p = &p;
        let measured = f32::from(self.toolbar_width.get());
        let pane_px = if measured > 0.0 { measured } else { 800.0 };
        let (inline, overflow) = compare_header_partition(pane_px);
        let fold_compare = overflow.contains(&CompareControl::Compare);
        let fold_mode = overflow.contains(&CompareControl::Mode);

        let mode_seg = {
            let seg = |id: &'static str, label: &'static str, mode: CompareMode| {
                MantaButton::new(id)
                    .label(label)
                    .ghost()
                    .size(ButtonSize::Compact)
                    .selected(self.session.mode == mode)
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        this.switch_mode(mode, window, cx);
                    }))
            };
            segmented_switch(
                p,
                [
                    seg("compare-mode-schema", tr("Schema"), CompareMode::Schema),
                    seg("compare-mode-rows", tr("Rows"), CompareMode::Rows),
                ],
            )
        };

        let swap_disabled = self.session.applying
            || (self.session.source.spec.is_none() && self.session.target.spec.is_none());
        let applying = self.session.applying;
        let comparing = self.session.comparing;
        let mode = self.session.mode;

        let compare_disabled = self.session.applying || !self.can_run_compare(cx);
        let compare_tip = self.compare_button_tooltip(cx);
        let action_btn: AnyElement = if self.session.comparing {
            danger_button("compare-cancel-btn", tr("Cancel"), Some(IconName::Square))
                .flex_none()
                .tooltip(tr("Cancel active comparison"))
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    this.cancel_compare(cx);
                }))
                .into_any_element()
        } else {
            primary_button("compare-run-btn", tr("Compare"), Some(IconName::Play))
                .flex_none()
                .disabled(compare_disabled)
                .when_some(compare_tip, |b, tip| b.tooltip(tip))
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    this.start_compare(cx);
                }))
                .into_any_element()
        };

        let active_preset_name = self
            .active_preset_id
            .as_deref()
            .and_then(|id| self.presets.iter().find(|pr| pr.id == id))
            .map(|pr| pr.name.clone());
        let preset_label = match active_preset_name {
            Some(name) => trf!("Presets: {name}", name = name),
            None => tr("Presets: none").to_string(),
        };
        let presets_list = self.presets.clone();
        let active_preset_id = self.active_preset_id.clone();
        let can_save_preset =
            self.session.source.spec.is_some() && self.session.target.spec.is_some();
        let weak_more = cx.entity().downgrade();
        let more_menu = icon_button("compare-more-actions", IconName::Ellipsis, tr("More actions"))
            .size(ButtonSize::IconSm)
            .flex_none()
            .dropdown_menu_with_anchor(Anchor::TopRight, move |mut menu, window, cx| {
                if fold_compare {
                    let w = weak_more.clone();
                    menu = menu.item(
                        MenuItem::new(if comparing { tr("Cancel") } else { tr("Compare") })
                            .icon(if comparing { IconName::Square } else { IconName::Play })
                            .disabled(!comparing && compare_disabled)
                            .on_click(move |_, _, cx| {
                                w.update(cx, |this, cx| {
                                    if this.session.comparing {
                                        this.cancel_compare(cx)
                                    } else {
                                        this.start_compare(cx)
                                    }
                                })
                                .ok();
                            }),
                    );
                }
                if fold_mode {
                    for (label, m) in [(tr("Schema"), CompareMode::Schema), (tr("Rows"), CompareMode::Rows)] {
                        let w = weak_more.clone();
                        menu = menu.item(
                            MenuItem::new(label)
                                .checked(mode == m)
                                .on_click(move |_, window, cx| {
                                    w.update(cx, |this, cx| this.switch_mode(m, window, cx)).ok();
                                }),
                        );
                    }
                }
                if fold_compare || fold_mode {
                    menu = menu.separator();
                }
                let w_swap = weak_more.clone();
                menu = menu.item(
                    MenuItem::new(tr("Swap Source and Target"))
                        .icon(IconName::ArrowLeftRight)
                        .disabled(swap_disabled)
                        .on_click(move |_, _, cx| {
                            w_swap.update(cx, |this, cx| this.swap_endpoints(cx)).ok();
                        }),
                );
                let weak_preset = weak_more.clone();
                let presets_list = presets_list.clone();
                let active_preset_id = active_preset_id.clone();
                menu.submenu(preset_label.clone(), window, cx, move |mut menu, _, _| {
                    menu = menu.scrollable(true).max_h(px(280.)).min_w(px(210.));
                    if applying {
                        return menu.label(tr("Unavailable while applying"));
                    }
                    if presets_list.is_empty() {
                        menu = menu.label(tr("No saved presets"));
                    } else {
                        for preset in &presets_list {
                            let pid = preset.id.clone();
                            let checked = active_preset_id.as_deref() == Some(pid.as_str());
                            let mode_tag = match preset.mode {
                                CompareMode::Schema => tr("Schema"),
                                CompareMode::Rows => tr("Rows"),
                            };
                            let w = weak_preset.clone();
                            menu = menu.item(
                                MenuItem::new(format!("{} ({mode_tag})", preset.name))
                                    .checked(checked)
                                    .on_click(move |_, _, cx| {
                                        w.update(cx, |this, cx| this.load_preset(&pid, cx)).ok();
                                    }),
                            );
                        }
                        menu = menu.separator();
                    }
                    let w_save = weak_preset.clone();
                    menu = menu.item(
                        MenuItem::new(tr("Save current as preset…"))
                            .icon(IconName::Save)
                            .disabled(!can_save_preset)
                            .on_click(move |_, window, cx| {
                                w_save
                                    .update(cx, |this, cx| this.begin_save_preset(window, cx))
                                    .ok();
                            }),
                    );
                    if let Some(del_id) = active_preset_id.clone() {
                        let w_del = weak_preset.clone();
                        menu = menu.item(
                            MenuItem::new(tr("Delete active preset"))
                                .icon(IconName::Trash)
                                .on_click(move |_, _, cx| {
                                    w_del
                                        .update(cx, |this, cx| this.delete_preset(&del_id, cx))
                                        .ok();
                                }),
                        );
                    }
                    menu
                })
            });

        // Not shrinkable: the header's controls box is right-aligned, so any overflow spills off
        // its left and `⋯` (last) stays visible.
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap_1p5()
            .when(inline.contains(&CompareControl::Mode), |d| d.child(mode_seg))
            .when(inline.contains(&CompareControl::Compare), |d| d.child(action_btn))
            .child(more_menu)
            .into_any_element()
    }

    /// The endpoint form under the header: Source, swap and Target pickers.
    fn render_endpoints_strip(&self, p: &Palette, cx: &mut Context<Self>) -> Div {
        let swap_disabled = self.session.applying
            || (self.session.source.spec.is_none() && self.session.target.spec.is_none());
        sub_strip_frame(p)
            .w_full()
            .min_w_0()
            .overflow_hidden()
            .gap_1p5()
            .child(self.render_endpoint_group(EndpointSide::Source, p, cx))
            .child(
                icon_button(
                    "compare-swap-btn",
                    IconName::ArrowLeftRight,
                    tr("Swap Source and Target endpoints"),
                )
                .size(ButtonSize::IconSm)
                .flex_none()
                .disabled(swap_disabled)
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    this.swap_endpoints(cx);
                })),
            )
            .child(self.render_endpoint_group(EndpointSide::Target, p, cx))
    }

    fn render_endpoint_group(
        &self,
        side: EndpointSide,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let slot = self.slot(side);
        let spec = slot.spec.as_ref();
        let (prefix_id, role_label) = match side {
            EndpointSide::Source => ("compare-src", tr("Src")),
            EndpointSide::Target => ("compare-tgt", tr("Tgt")),
        };
        let disabled = self.session.applying;

        let conn_label = spec.map_or_else(
            || tr("Select connection").to_string(),
            |s| s.connection_name.clone(),
        );
        let conn_tip = spec.map_or_else(
            || match side {
                EndpointSide::Source => tr("Choose Src connection").to_string(),
                EndpointSide::Target => tr("Choose Tgt connection").to_string(),
            },
            endpoint_tooltip,
        );
        let current_conn_id = spec.map(|s| s.connection_id.clone());
        let conns = self.connections.clone();
        let weak = cx.entity().downgrade();
        let conn_btn = ghost_button(format!("{prefix_id}-conn"), conn_label, Some(IconName::ChevronDown))
            .max_w_full()
            .flex_shrink(1.)
            .disabled(disabled || conns.is_empty())
            .tooltip(conn_tip)
            .dropdown_menu_with_anchor(Anchor::TopLeft, move |mut menu, _, _| {
                menu = menu.scrollable(true).max_h(px(280.)).min_w(px(200.));
                for cfg in &conns {
                    let cid = cfg.id.clone();
                    let checked = current_conn_id.as_deref() == Some(cid.as_str());
                    let label = format!(
                        "{} ({} · {})",
                        cfg.name,
                        cfg.engine.short_badge(),
                        env_label(cfg.env_tag)
                    );
                    let w = weak.clone();
                    menu = menu.item(
                        MenuItem::new(label)
                            .checked(checked)
                            .on_click(move |_, _, cx| {
                                w.update(cx, |this, cx| this.pick_connection(side, &cid, cx))
                                    .ok();
                            }),
                    );
                }
                menu
            });

        let db_label = match spec {
            None => tr("Database").to_string(),
            Some(_) if slot.meta_loading && slot.databases.is_empty() => tr("Loading…").to_string(),
            Some(s) if s.database.is_empty() => tr("Database").to_string(),
            Some(s) => s.database.clone(),
        };
        let current_db = spec.map(|s| s.database.clone()).unwrap_or_default();
        let dbs = slot.databases.clone();
        let meta_err = slot.meta_error.clone();
        let weak_db = cx.entity().downgrade();
        let db_tip = meta_err
            .clone()
            .unwrap_or_else(|| match side {
                EndpointSide::Source => trf!("Src database: {database}", database = db_label),
                EndpointSide::Target => trf!("Tgt database: {database}", database = db_label),
            });
        let db_btn = ghost_button(format!("{prefix_id}-db"), db_label, Some(IconName::ChevronDown))
            .max_w_full()
            .flex_shrink(1.)
            .disabled(disabled || spec.is_none())
            .tooltip(db_tip)
            .dropdown_menu_with_anchor(Anchor::TopLeft, move |mut menu, _, _| {
                menu = menu.scrollable(true).max_h(px(280.)).min_w(px(160.));
                if dbs.is_empty() {
                    if let Some(err) = &meta_err {
                        menu = menu.label(trf!("Error: {err}", err = err));
                    } else {
                        menu = menu.label(tr("No databases loaded"));
                    }
                    let w = weak_db.clone();
                    menu = menu.item(
                        MenuItem::new(tr("Retry"))
                            .icon(IconName::RefreshCw)
                            .on_click(move |_, _, cx| {
                                w.update(cx, |this, cx| {
                                    let load_objs = this.session.mode == CompareMode::Rows;
                                    this.load_endpoint_metadata(side, load_objs, cx);
                                })
                                .ok();
                            }),
                    );
                } else {
                    for db in &dbs {
                        let d = db.clone();
                        let checked = d == current_db;
                        let w = weak_db.clone();
                        menu = menu.item(
                            MenuItem::new(d.clone())
                                .checked(checked)
                                .on_click(move |_, _, cx| {
                                    w.update(cx, |this, cx| {
                                        this.pick_database(side, d.clone(), cx)
                                    })
                                    .ok();
                                }),
                        );
                    }
                }
                menu
            });

        let uses_schemas = spec.is_some_and(|s| s.engine.spec().uses_schema_namespace);
        let schema_ctrl = uses_schemas.then(|| {
            let current_schema = spec
                .and_then(|s| s.schema.clone())
                .unwrap_or_else(|| {
                    spec.and_then(|s| s.engine.spec().default_schema)
                        .unwrap_or("public")
                        .to_string()
                });
            let schemas = if slot.pg_schemas.is_empty() {
                vec![current_schema.clone()]
            } else {
                slot.pg_schemas.clone()
            };
            let weak_sch = cx.entity().downgrade();
            let sch_btn = ghost_button(
                format!("{prefix_id}-schema"),
                current_schema.clone(),
                Some(IconName::ChevronDown),
            )
            .max_w_full()
            .flex_shrink(1.)
            .tooltip(trf!("Schema: {schema}", schema = current_schema))
            .disabled(disabled)
            .dropdown_menu_with_anchor(Anchor::TopLeft, move |mut menu, _, _| {
                menu = menu.scrollable(true).max_h(px(280.)).min_w(px(150.));
                for sch in &schemas {
                    let s = sch.clone();
                    let checked = s == current_schema;
                    let w = weak_sch.clone();
                    menu = menu.item(
                        MenuItem::new(s.clone())
                            .checked(checked)
                            .on_click(move |_, _, cx| {
                                w.update(cx, |this, cx| this.pick_pg_schema(side, s.clone(), cx))
                                    .ok();
                            }),
                    );
                }
                menu
            });

            div()
                .min_w(px(32.))
                .max_w(px(108.))
                .flex_shrink(1.)
                .overflow_hidden()
                .child(sch_btn)
        });

        let show_ro_badge = side == EndpointSide::Target
            && spec.is_some_and(|s| s.access_mode == AccessMode::ReadOnly);
        let show_prod_badge = side == EndpointSide::Target
            && spec.is_some_and(|s| s.env_tag == EnvTag::Prod);

        div()
            .flex()
            .flex_1()
            .min_w(px(140.))
            .items_center()
            .gap_1()
            .px_1p5()
            .py(px(2.))
            .corner_md()
            .bg(rgb(p.bg))
            .border_1()
            .border_color(rgb(p.border))
            .overflow_hidden()
            .child(
                div()
                    .flex_none()
                    .type_role(TypeRole::GroupLabel)
                    .text_color(rgb(p.muted))
                    .child(role_label),
            )
            .when_some(spec, |d, s| {
                d.child(
                    div()
                        .flex_none()
                        .size(px(6.))
                        .rounded_full()
                        .bg(rgb(env_color(s.env_tag))),
                )
            })
            // Pickers truncate inside their own shrinkable group so the Target
            // safety pills (READ-ONLY / PROD) rendered after it are never clipped.
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .gap_1()
                    .overflow_hidden()
                    .child(
                        div()
                            .min_w(px(36.))
                            .max_w(px(150.))
                            .flex_shrink(1.)
                            .overflow_hidden()
                            .child(conn_btn),
                    )
                    .child(
                        div()
                            .min_w(px(32.))
                            .max_w(px(120.))
                            .flex_shrink(1.)
                            .overflow_hidden()
                            .child(db_btn),
                    )
                    .children(schema_ctrl),
            )
            .when(show_ro_badge, |d| {
                let (fg, bg) = readonly_badge_colors(p);
                d.child(compact_pill(tr("READ-ONLY"), fg, bg))
            })
            .when(show_prod_badge, |d| {
                let (fg, bg) = env_badge_colors(EnvTag::Prod, p);
                d.child(compact_pill("PROD", fg, bg))
            })
    }

    fn can_run_compare(&self, cx: &App) -> bool {
        let (Some(_), Some(_)) = (&self.session.source.spec, &self.session.target.spec) else {
            return false;
        };
        if !endpoints_have_databases(
            self.session.source.spec.as_ref(),
            self.session.target.spec.as_ref(),
        ) {
            return false;
        }
        if self.session.mode == CompareMode::Rows {
            if self.session.selected_common_table().is_none()
                || self.session.selected_key_columns.is_empty()
            {
                return false;
            }
            let _ = cx;
        }
        true
    }

    fn compare_button_tooltip(&self, _cx: &App) -> Option<&'static str> {
        if self.session.source.spec.is_none() || self.session.target.spec.is_none() {
            return Some(tr("Select Source and Target connections"));
        }
        if !endpoints_have_databases(
            self.session.source.spec.as_ref(),
            self.session.target.spec.as_ref(),
        ) {
            return Some(tr("Select Source and Target databases"));
        }
        if self.session.mode == CompareMode::Rows {
            if self.session.selected_common_table().is_none() {
                return Some(tr("Select a common table to compare rows"));
            }
            if self.session.selected_key_columns.is_empty() {
                return Some(tr("Select at least one key column"));
            }
        }
        None
    }

    fn render_filter_strip(&self, p: &Palette, cx: &mut Context<Self>) -> Div {
        let (c_src, c_diff, c_tgt, c_eq) = match self.session.mode {
            CompareMode::Schema => match &self.session.schema_diff {
                Some(d) => {
                    let c = d.counts();
                    (c.only_source, c.different, c.only_target, c.identical)
                }
                None => (0, 0, 0, 0),
            },
            CompareMode::Rows => match &self.session.row_diff {
                Some(d) => {
                    let c = d.counts();
                    (c.only_source, c.different, c.only_target, c.identical)
                }
                None => (0, 0, 0, 0),
            },
        };

        let chip = |id: &'static str,
                    status: DiffStatus,
                    label: &'static str,
                    count: usize,
                    active: bool| {
            let (fg, border, bg) = filter_chip_colors(status, active, p);
            let glyph = status_glyph(status);
            div()
                .id(id)
                .flex()
                .flex_none()
                .items_center()
                .gap_1()
                .px_2()
                .py(px(2.))
                .corner_sm()
                .border_1()
                .border_color(rgb(border))
                .bg(rgb(bg))
                .type_role(TypeRole::Micro)
                .text_color(rgb(fg))
                .when(active, |d| d.font_weight(FontWeight::SEMIBOLD))
                .cursor_pointer()
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.filters.toggle(status);
                    this.on_filters_changed(cx);
                    cx.notify();
                }))
                .child(glyph)
                .child(format!("{label} ({count})"))
        };

        let bulk_disabled = self.session.bulk_selection_disabled();
        let has_search = !self.search_input.read(cx).value().trim().is_empty();

        sub_strip_frame(p)
            .w_full()
            .min_w_0()
            .justify_between()
            .overflow_hidden()
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap_1()
                    .child(chip(
                        "cmp-filter-only-src",
                        DiffStatus::OnlySource,
                        tr("Only Source"),
                        c_src,
                        self.filters.only_source,
                    ))
                    .child(chip(
                        "cmp-filter-diff",
                        DiffStatus::Different,
                        tr("Different"),
                        c_diff,
                        self.filters.different,
                    ))
                    .child(chip(
                        "cmp-filter-only-tgt",
                        DiffStatus::OnlyTarget,
                        tr("Only Target"),
                        c_tgt,
                        self.filters.only_target,
                    ))
                    .child(chip(
                        "cmp-filter-identical",
                        DiffStatus::Identical,
                        tr("Identical"),
                        c_eq,
                        self.filters.identical,
                    )),
            )
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_w(px(120.))
                    .max_w(px(280.))
                    .items_center()
                    .child(
                        Input::new(&self.search_input)
                            .manta_input(InputSize::Regular)
                            .prefix(Icon::new(IconName::Search).size(px(12.)).text_color(rgb(p.muted)))
                            .when(has_search, |inp| {
                                inp.suffix(
                                    div()
                                        .id("compare-search-clear")
                                        .cursor_pointer()
                                        .text_color(rgb(p.muted))
                                        .hover(|s| s.text_color(rgb(p.text)))
                                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                            this.search_input.update(cx, |s, cx| {
                                                s.set_value("", window, cx);
                                            });
                                            this.on_filters_changed(cx);
                                            cx.notify();
                                        }))
                                        .child(Icon::new(IconName::X).size(px(11.))),
                                )
                            }),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap_1()
                    .child(
                        ghost_button("compare-bulk-safe", tr("Safe"), None)
                            .disabled(bulk_disabled)
                            .tooltip(tr("Select all non-destructive supported changes"))
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.apply_bulk_selection(BulkSelectionKind::Safe, cx);
                            })),
                    )
                    .child(
                        ghost_button("compare-bulk-all", tr("All"), None)
                            .disabled(bulk_disabled)
                            .tooltip(tr("Select all supported changes (includes drops/deletes)"))
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.apply_bulk_selection(BulkSelectionKind::All, cx);
                            })),
                    )
                    .child(
                        ghost_button("compare-bulk-none", tr("None"), None)
                            .disabled(bulk_disabled)
                            .tooltip(tr("Clear all selections"))
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.apply_bulk_selection(BulkSelectionKind::None, cx);
                            })),
                    ),
            )
    }

    fn render_main_diff_pane(&self, p: &Palette, cx: &mut Context<Self>) -> Div {
        let error_banner = self.session.compare_error.as_ref().map(|err| {
            let (fg, border, bg) = danger_banner_colors(p);
            div()
                .flex()
                .flex_none()
                .items_center()
                .justify_between()
                .gap_2()
                .px_3()
                .py_1p5()
                .bg(rgb(bg))
                .border_b_1()
                .border_color(rgb(border))
                .child(
                    div()
                        .flex()
                        .flex_1()
                        .min_w_0()
                        .items_center()
                        .gap_1p5()
                        .child(
                            Icon::new(IconName::CircleAlert)
                                .size(px(13.))
                                .flex_none()
                                .text_color(rgb(fg)),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .type_role(TypeRole::Secondary)
                                .text_color(rgb(p.text))
                                .child(err.clone()),
                        ),
                )
                .child(
                    icon_button("compare-err-dismiss", IconName::Close, tr("Dismiss error"))
                        .size(ButtonSize::IconSm)
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.session.compare_error = None;
                            cx.notify();
                        })),
                )
        });

        let body: AnyElement = match self.session.mode {
            CompareMode::Schema => self.render_schema_diff_pane(p, cx),
            CompareMode::Rows => self.render_rows_diff_pane(p, cx),
        };

        div()
            .flex_1()
            .min_h_0()
            .w_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .children(error_banner)
            .child(body)
    }

    fn render_schema_diff_pane(&self, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        if self.session.comparing {
            return self.render_loading_diff(
                tr("Comparing table schemas on Source and Target…"),
                p,
                cx,
            );
        }

        let Some(diff) = &self.session.schema_diff else {
            let can_compare = self.can_run_compare(cx);
            return div()
                .flex_1()
                .min_h_0()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap_3()
                .child(
                    empty_view(
                        IconName::GitCompare,
                        tr("Select Source and Target endpoints and click Compare to diff schemas"),
                        cx,
                    )
                    .h_auto(),
                )
                .when(can_compare && !self.session.applying, |d| {
                    d.child(
                        primary_button("compare-empty-run", tr("Compare Schemas"), Some(IconName::Play))
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.start_compare(cx);
                            })),
                    )
                })
                .into_any_element();
        };

        let cross_engine = self.is_schema_cross_engine();
        let query = self.search_input.read(cx).value().to_string();
        let master_rows =
            build_schema_master_rows(diff, self.filters, self.object_filter, &query);
        let selected_table_idx = self.session.selected_table_idx.filter(|idx| {
            master_rows
                .iter()
                .any(|r| matches!(r, MasterRow::Table(i) if i == idx))
        });
        let selected_object_idx = if selected_table_idx.is_some() {
            None
        } else {
            self.session.selected_object_idx.filter(|idx| {
                master_rows
                    .iter()
                    .any(|r| matches!(r, MasterRow::Object(i) if i == idx))
            })
        };
        let (selected_table_idx, selected_object_idx) =
            if selected_table_idx.is_none() && selected_object_idx.is_none() {
                master_rows
                    .iter()
                    .find_map(|r| match *r {
                        MasterRow::Table(i) => Some((Some(i), None)),
                        MasterRow::Object(i) => Some((None, Some(i))),
                        MasterRow::GroupHeader { .. } => None,
                    })
                    .unwrap_or((None, None))
            } else {
                (selected_table_idx, selected_object_idx)
            };

        let cross_banner = cross_engine.then(|| {
            let (fg, border, bg) = warning_banner_colors(p);
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap_2()
                .px_3()
                .py_1p5()
                .bg(rgb(bg))
                .border_b_1()
                .border_color(rgb(border))
                .child(
                    Icon::new(IconName::TriangleAlert)
                        .size(px(13.))
                        .flex_none()
                        .text_color(rgb(fg)),
                )
                .child(
                    div()
                        .type_role(TypeRole::Secondary)
                        .text_color(rgb(p.text))
                        .child(trf!("Cross-engine schema comparison ({source} → {target}) is read-only — automated DDL generation and Apply Sync are disabled.", source = engine_label(diff.source_engine), target = engine_label(diff.target_engine))),
                )
        });

        let master_list: AnyElement = if master_rows.is_empty() {
            div()
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .p_4()
                .type_role(TypeRole::Secondary)
                .text_color(rgb(p.muted))
                .child(tr("No objects match active filters"))
                .into_any_element()
        } else {
            let rows_clone = master_rows.clone();
            let applying = self.session.applying;
            let p_copy = *p;
            uniform_list(
                "compare-schema-tables",
                rows_clone.len(),
                cx.processor(move |this, range: Range<usize>, _window, cx| {
                    let Some(diff) = &this.session.schema_diff else {
                        return Vec::new();
                    };
                    range
                        .filter_map(|display_i| {
                            let row = *rows_clone.get(display_i)?;
                            match row {
                                MasterRow::GroupHeader { label, count } => Some(
                                    div()
                                        .id(("cmp-schema-grp", display_i))
                                        .w_full()
                                        .h(px(SCHEMA_TABLE_ROW_H))
                                        .px_2p5()
                                        .flex()
                                        .items_center()
                                        .justify_between()
                                        .bg(rgb(p_copy.panel))
                                        .border_b_1()
                                        .border_color(rgb(p_copy.border))
                                        .child(
                                            div()
                                                .type_role(TypeRole::GroupLabel)
                                                .text_color(rgb(p_copy.muted))
                                                .child(format!("{label} ({count})")),
                                        )
                                        .into_any_element(),
                                ),
                                MasterRow::Table(orig_idx) => {
                                    let table = diff.tables.get(orig_idx)?;
                                    let is_selected = selected_table_idx == Some(orig_idx);
                                    let (badge_fg, badge_bg) =
                                        diff_status_badge_colors(table.status, &p_copy);
                                    let (checked, indeterminate, disabled) =
                                        table_checkbox_state(table, cross_engine, applying);
                                    let row_bg = if is_selected {
                                        p_copy.selected
                                    } else if display_i % 2 == 1 {
                                        p_copy.zebra
                                    } else {
                                        p_copy.sidebar
                                    };
                                    let unsupported_tip = table.unsupported_reason.clone();

                                    Some(
                                        div()
                                            .id(("cmp-schema-tbl", orig_idx))
                                            .w_full()
                                            .h(px(SCHEMA_TABLE_ROW_H))
                                            .px_2()
                                            .flex()
                                            .items_center()
                                            .gap_1p5()
                                            .bg(rgb(row_bg))
                                            .border_b_1()
                                            .border_color(rgb(p_copy.grid_line))
                                            .hover(|s| s.bg(rgb(p_copy.hover)))
                                            .cursor_pointer()
                                            .on_click(cx.listener(
                                                move |this, _: &ClickEvent, _, cx| {
                                                    this.session.selected_table_idx =
                                                        Some(orig_idx);
                                                    this.session.selected_object_idx = None;
                                                    cx.notify();
                                                },
                                            ))
                                            .child(
                                                div()
                                                    .flex_none()
                                                    .on_mouse_down(
                                                        MouseButton::Left,
                                                        |_, _, cx| {
                                                            cx.stop_propagation();
                                                        },
                                                    )
                                                    .child(
                                                        checkbox_sized(Checkbox::new(
                                                            ("cmp-tbl-cb", orig_idx),
                                                        ))
                                                            .checked(checked)
                                                            .indeterminate(indeterminate)
                                                            .disabled(disabled)
                                                            .accessibility_label(trf!("Select table {table}", table = table.table_name))
                                                            .on_change(cx.listener(
                                                                move |this, _: &bool, _, cx| {
                                                                    this.toggle_schema_table(
                                                                        orig_idx, cx,
                                                                    );
                                                                },
                                                            )),
                                                    ),
                                            )
                                            .child(status_glyph_chip(
                                                table.status,
                                                badge_fg,
                                                badge_bg,
                                            ))
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .truncate()
                                                    .type_role(TypeRole::Body)
                                                    .text_color(rgb(p_copy.text))
                                                    .when(is_selected, |d| {
                                                        d.font_weight(FontWeight::SEMIBOLD)
                                                    })
                                                    .child(table.table_name.clone()),
                                            )
                                            .when_some(unsupported_tip, |d, tip| {
                                                d.child(
                                                    div()
                                                        .id(("cmp-tbl-lock", orig_idx))
                                                        .flex_none()
                                                        .text_color(rgb(p_copy.warning))
                                                        .tooltip(move |window, cx| {
                                                            tooltip_sized(Tooltip::new(tip.clone()))
                                                                .build(window, cx)
                                                        })
                                                        .child(
                                                            Icon::new(IconName::Lock)
                                                                .size(px(11.)),
                                                        ),
                                                )
                                            })
                                            .when(!table.items.is_empty(), |d| {
                                                d.child(
                                                    div()
                                                        .flex_none()
                                                        .px_1p5()
                                                        .py(px(1.))
                                                        .corner_md()
                                                        .bg(rgb(composite(
                                                            p_copy.muted,
                                                            0.15,
                                                            p_copy.panel,
                                                        )))
                                                        .type_role(TypeRole::Micro)
                                                        .text_color(rgb(p_copy.text))
                                                        .child(table.items.len().to_string()),
                                                )
                                            })
                                            .into_any_element(),
                                    )
                                }
                                MasterRow::Object(orig_idx) => {
                                    let obj = diff.objects.get(orig_idx)?;
                                    let is_selected = selected_object_idx == Some(orig_idx);
                                    let (badge_fg, badge_bg) =
                                        diff_status_badge_colors(obj.status, &p_copy);
                                    let disabled = applying
                                        || cross_engine
                                        || obj.status == DiffStatus::Identical
                                        || obj.unsupported_reason.is_some();
                                    let row_bg = if is_selected {
                                        p_copy.selected
                                    } else if display_i % 2 == 1 {
                                        p_copy.zebra
                                    } else {
                                        p_copy.sidebar
                                    };
                                    let kind_tag = match obj.kind {
                                        DdlObjectKind::View => "V",
                                        DdlObjectKind::Function => "Fn",
                                        DdlObjectKind::Procedure => "Pr",
                                        DdlObjectKind::Trigger => "Tr",
                                    };
                                    let unsupported_tip = obj.unsupported_reason.clone();

                                    Some(
                                        div()
                                            .id(("cmp-schema-obj", orig_idx))
                                            .w_full()
                                            .h(px(SCHEMA_TABLE_ROW_H))
                                            .px_2()
                                            .flex()
                                            .items_center()
                                            .gap_1p5()
                                            .bg(rgb(row_bg))
                                            .border_b_1()
                                            .border_color(rgb(p_copy.grid_line))
                                            .hover(|s| s.bg(rgb(p_copy.hover)))
                                            .cursor_pointer()
                                            .on_click(cx.listener(
                                                move |this, _: &ClickEvent, _, cx| {
                                                    this.session.selected_object_idx =
                                                        Some(orig_idx);
                                                    this.session.selected_table_idx = None;
                                                    cx.notify();
                                                },
                                            ))
                                            .child(
                                                div()
                                                    .flex_none()
                                                    .on_mouse_down(
                                                        MouseButton::Left,
                                                        |_, _, cx| {
                                                            cx.stop_propagation();
                                                        },
                                                    )
                                                    .child(
                                                        checkbox_sized(Checkbox::new(
                                                            ("cmp-obj-cb", orig_idx),
                                                        ))
                                                            .checked(obj.checked)
                                                            .disabled(disabled)
                                                            .accessibility_label(match obj.kind {
                                                                DdlObjectKind::View => {
                                                                    trf!("Select View {name}", name = obj.name)
                                                                }
                                                                DdlObjectKind::Function => {
                                                                    trf!("Select Function {name}", name = obj.name)
                                                                }
                                                                DdlObjectKind::Procedure => {
                                                                    trf!("Select Procedure {name}", name = obj.name)
                                                                }
                                                                DdlObjectKind::Trigger => {
                                                                    trf!("Select Trigger {name}", name = obj.name)
                                                                }
                                                            })
                                                            .on_change(cx.listener(
                                                                move |this, _: &bool, _, cx| {
                                                                    this.toggle_schema_object(
                                                                        orig_idx, cx,
                                                                    );
                                                                },
                                                            )),
                                                    ),
                                            )
                                            .child(status_glyph_chip(
                                                obj.status,
                                                badge_fg,
                                                badge_bg,
                                            ))
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .truncate()
                                                    .type_role(TypeRole::Body)
                                                    .text_color(rgb(p_copy.text))
                                                    .when(is_selected, |d| {
                                                        d.font_weight(FontWeight::SEMIBOLD)
                                                    })
                                                    .child(obj.name.clone()),
                                            )
                                            .when_some(unsupported_tip, |d, tip| {
                                                d.child(
                                                    div()
                                                        .id(("cmp-obj-lock", orig_idx))
                                                        .flex_none()
                                                        .text_color(rgb(p_copy.warning))
                                                        .tooltip(move |window, cx| {
                                                            tooltip_sized(Tooltip::new(tip.clone()))
                                                                .build(window, cx)
                                                        })
                                                        .child(
                                                            Icon::new(IconName::Lock)
                                                                .size(px(11.)),
                                                        ),
                                                )
                                            })
                                            .child(compact_pill(
                                                kind_tag,
                                                p_copy.muted,
                                                composite(p_copy.muted, 0.14, p_copy.panel),
                                            ))
                                            .into_any_element(),
                                    )
                                }
                            }
                        })
                        .collect()
                }),
            )
            .flex_1()
            .track_scroll(&self.schema_list_scroll)
            .into_any_element()
        };

        let kind_chip = |id: &'static str, label: &'static str, kind: SchemaObjectFilter| {
            let active = self.object_filter == kind;
            div()
                .id(id)
                .px_1p5()
                .py(px(1.5))
                .corner_sm()
                .cursor_pointer()
                .type_role(TypeRole::Micro)
                .when(active, |d| {
                    d.bg(rgb(p.accent))
                        .text_color(rgb(p.on_accent))
                        .font_weight(FontWeight::SEMIBOLD)
                })
                .when(!active, |d| {
                    d.text_color(rgb(p.muted))
                        .hover(|s| s.bg(rgb(p.hover)).text_color(rgb(p.text)))
                })
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.object_filter = kind;
                    this.sync_selected_table_after_filter(cx);
                    cx.notify();
                }))
                .child(label)
        };

        let left_pane = div()
            .w(px(SCHEMA_MASTER_W))
            .flex_none()
            .h_full()
            .flex()
            .flex_col()
            .bg(rgb(p.sidebar))
            .border_r_1()
            .border_color(rgb(p.border))
            .child(
                div()
                    .flex_none()
                    .px_2()
                    .py_1()
                    .flex()
                    .items_center()
                    .gap_1()
                    .border_b_1()
                    .border_color(rgb(p.border))
                    .child(kind_chip("cmp-kind-all", tr("All"), SchemaObjectFilter::All))
                    .child(kind_chip(
                        "cmp-kind-tables",
                        tr("Tables"),
                        SchemaObjectFilter::Tables,
                    ))
                    .child(kind_chip(
                        "cmp-kind-views",
                        tr("Views"),
                        SchemaObjectFilter::Views,
                    ))
                    .child(kind_chip(
                        "cmp-kind-routines",
                        tr("Routines"),
                        SchemaObjectFilter::Routines,
                    )),
            )
            .child(master_list);

        let right_pane = if let Some((orig_idx, table)) =
            selected_table_idx.and_then(|idx| diff.tables.get(idx).map(|t| (idx, t)))
        {
            self.render_schema_table_detail(orig_idx, table, cross_engine, p, cx)
        } else if let Some((orig_idx, obj)) =
            selected_object_idx.and_then(|idx| diff.objects.get(idx).map(|o| (idx, o)))
        {
            self.render_schema_object_detail(orig_idx, obj, diff.target_engine, p, cx)
        } else {
            div()
                .flex_1()
                .min_w_0()
                .h_full()
                .flex()
                .items_center()
                .justify_center()
                .type_role(TypeRole::Secondary)
                .text_color(rgb(p.muted))
                .child(tr("Select an object to inspect schema differences"))
                .into_any_element()
        };

        div()
            .flex_1()
            .min_h_0()
            .w_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .children(cross_banner)
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .flex()
                    .overflow_hidden()
                    .child(left_pane)
                    .child(right_pane),
            )
            .into_any_element()
    }

    fn render_schema_object_detail(
        &self,
        obj_idx: usize,
        obj: &DdlObjectDiff,
        target_engine: EngineKind,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mono = mono_font(cx);
        let mono_px = mono_font_size(cx);
        let (badge_fg, badge_bg) = diff_status_badge_colors(obj.status, p);
        let status_text = match obj.status {
            DiffStatus::OnlySource => tr("Only Source"),
            DiffStatus::Different => tr("Different"),
            DiffStatus::OnlyTarget => tr("Only Target"),
            DiffStatus::Identical => tr("Identical"),
        };
        let sync_action = match obj.status {
            DiffStatus::Identical => tr("No changes"),
            DiffStatus::OnlySource => "CREATE",
            DiffStatus::OnlyTarget => "DROP IF EXISTS",
            DiffStatus::Different => {
                let dialect = ddl_dialect(target_engine).as_supported();
                match obj.kind {
                    DdlObjectKind::View
                        if dialect.is_some_and(|d| !d.supports_create_or_replace_view()) =>
                    {
                        "DROP + CREATE VIEW"
                    }
                    DdlObjectKind::View => "CREATE OR REPLACE VIEW",
                    DdlObjectKind::Trigger => "DROP + CREATE TRIGGER",
                    DdlObjectKind::Function | DdlObjectKind::Procedure
                        if dialect.is_some_and(|d| d.supports_create_or_replace_routine()) =>
                    {
                        "CREATE OR REPLACE"
                    }
                    DdlObjectKind::Function | DdlObjectKind::Procedure => "DROP + CREATE",
                }
            }
        };

        let src_text = obj
            .source_ddl
            .as_deref()
            .unwrap_or(if obj.status == DiffStatus::OnlyTarget {
                "-- Not present on Source"
            } else {
                "-- Definition hidden or unavailable on Source"
            });
        let tgt_text = obj
            .target_ddl
            .as_deref()
            .unwrap_or(if obj.status == DiffStatus::OnlySource {
                "-- Not present on Target"
            } else {
                "-- Definition hidden or unavailable on Target"
            });

        let (src_lines, tgt_lines) = match (obj.source_ddl.as_deref(), obj.target_ddl.as_deref()) {
            (Some(s), Some(t)) => diff_ddl_lines(s, t),
            _ => (
                src_text
                    .lines()
                    .map(|l| manta_app::compare::schema_diff::DdlDiffLine {
                        kind: if obj.status == DiffStatus::OnlySource {
                            DiffLineKind::Added
                        } else {
                            DiffLineKind::Context
                        },
                        text: l.to_string(),
                    })
                    .collect(),
                tgt_text
                    .lines()
                    .map(|l| manta_app::compare::schema_diff::DdlDiffLine {
                        kind: if obj.status == DiffStatus::OnlyTarget {
                            DiffLineKind::Removed
                        } else {
                            DiffLineKind::Context
                        },
                        text: l.to_string(),
                    })
                    .collect(),
            ),
        };

        let render_code_pane = |id: &'static str,
                                title: String,
                                lines: Vec<manta_app::compare::schema_diff::DdlDiffLine>| {
            div()
                .flex_1()
                .min_w_0()
                .h_full()
                .flex()
                .flex_col()
                .corner_md()
                .border_1()
                .border_color(rgb(p.border))
                .bg(rgb(p.panel))
                .overflow_hidden()
                .child(
                    div()
                        .flex_none()
                        .px_2p5()
                        .py_1()
                        .border_b_1()
                        .border_color(rgb(p.border))
                        .bg(rgb(p.sidebar))
                        .type_role(TypeRole::GroupLabel)
                        .text_color(rgb(p.muted))
                        .child(title),
                )
                .child(
                    div()
                        .id((id, obj_idx))
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .overflow_x_scroll()
                        .p_2()
                        .font_family(mono.clone())
                        .text_size(px(mono_px))
                        .children(lines.into_iter().map(|line| {
                            let (bg, fg, prefix) = match line.kind {
                                DiffLineKind::Added => (
                                    Some(composite(p.success, 0.16, p.panel)),
                                    p.text,
                                    "+ ",
                                ),
                                DiffLineKind::Removed => (
                                    Some(composite(p.danger, 0.16, p.panel)),
                                    p.text,
                                    "- ",
                                ),
                                DiffLineKind::Context => (None, p.text, "  "),
                            };
                            div()
                                .w_full()
                                .px_1()
                                .when_some(bg, |d, c| d.bg(rgb(c)))
                                .text_color(rgb(fg))
                                .whitespace_nowrap()
                                .child(format!("{prefix}{}", line.text))
                        })),
                )
        };

        let src_label = self
            .session
            .source
            .spec
            .as_ref()
            .map_or_else(|| tr("Source").into(), |s| trf!("Source ({connection})", connection = s.connection_name));
        let tgt_label = self
            .session
            .target
            .spec
            .as_ref()
            .map_or_else(|| tr("Target").into(), |s| trf!("Target ({connection})", connection = s.connection_name));

        let unsupported_banner = obj.unsupported_reason.as_ref().map(|reason| {
            let (fg, border, bg) = warning_banner_colors(p);
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap_2()
                .px_3()
                .py_1p5()
                .corner_sm()
                .bg(rgb(bg))
                .border_1()
                .border_color(rgb(border))
                .child(Icon::new(IconName::Lock).size(px(12.)).text_color(rgb(fg)))
                .child(
                    div()
                        .type_role(TypeRole::Secondary)
                        .text_color(rgb(p.text))
                        .child(reason.clone()),
                )
        });

        div()
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .overflow_hidden()
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .min_w_0()
                            .child(compact_pill(
                                obj.kind.sql_keyword(),
                                p.accent,
                                composite(p.accent, 0.14, p.panel),
                            ))
                            .child(
                                div()
                                    .truncate()
                                    .type_role(TypeRole::SectionTitle)
                                    .text_color(rgb(p.text))
                                    .child(obj.name.clone()),
                            )
                            .child(compact_pill(status_text, badge_fg, badge_bg)),
                    )
                    .child(
                        div()
                            .flex_none()
                            .type_role(TypeRole::Secondary)
                            .text_color(rgb(p.muted))
                            .child(trf!("Sync: {action}", action = sync_action)),
                    ),
            )
            .children(unsupported_banner)
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .flex()
                    .gap_2()
                    .overflow_hidden()
                    .child(render_code_pane("cmp-ddl-src", src_label, src_lines))
                    .child(render_code_pane("cmp-ddl-tgt", tgt_label, tgt_lines)),
            )
            .into_any_element()
    }

    fn render_schema_table_detail(
        &self,
        table_idx: usize,
        table: &TableSchemaDiff,
        cross_engine: bool,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mono = mono_font(cx);
        let (st_fg, st_bg) = diff_status_badge_colors(table.status, p);
        let (checked, indeterminate, cb_disabled) =
            table_checkbox_state(table, cross_engine, self.session.applying);

        let header = div()
            .flex_none()
            .px_3()
            .py_2()
            .bg(rgb(p.panel))
            .border_b_1()
            .border_color(rgb(p.border))
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .min_w_0()
                    .when(table.status != DiffStatus::Identical, |d| {
                        d.child(
                            checkbox_sized(Checkbox::new(("cmp-detail-tbl-cb", table_idx)))
                                .checked(checked)
                                .indeterminate(indeterminate)
                                .disabled(cb_disabled)
                                .accessibility_label(trf!("Select table {table}", table = table.table_name))
                                .on_change(cx.listener(move |this, _: &bool, _, cx| {
                                    this.toggle_schema_table(table_idx, cx);
                                })),
                        )
                    })
                    .child(
                        div()
                            .font_family(mono.clone())
                            .type_role(TypeRole::SectionTitle)
                            .text_color(rgb(p.text))
                            .truncate()
                            .child(table.table_name.clone()),
                    )
                    .child(compact_pill(status_label(table.status), st_fg, st_bg)),
            )
            .when(table.status == DiffStatus::OnlyTarget, |d| {
                let (dfg, dbg) = destructive_chip_colors(p);
                d.child(compact_pill("DROP TABLE", dfg, dbg))
            });

        let unsupported_banner = table.unsupported_reason.as_ref().map(|reason| {
            let (fg, border, bg) = warning_banner_colors(p);
            div()
                .flex_none()
                .px_3()
                .py_1p5()
                .bg(rgb(bg))
                .border_b_1()
                .border_color(rgb(border))
                .flex()
                .items_center()
                .gap_1p5()
                .child(Icon::new(IconName::Lock).size(px(12.)).text_color(rgb(fg)))
                .child(
                    div()
                        .type_role(TypeRole::Secondary)
                        .text_color(rgb(p.text))
                        .child(reason.clone()),
                )
        });

        let body: AnyElement = if table.status == DiffStatus::Different {
            let sections = [
                (tr("Columns"), SchemaItemKind::Column),
                (tr("Indexes"), SchemaItemKind::Index),
                (tr("Foreign Keys"), SchemaItemKind::ForeignKey),
            ];
            let mut section_els = Vec::new();
            for (title, kind) in sections {
                let matching: Vec<(usize, &SchemaDiffItem)> = table
                    .items
                    .iter()
                    .enumerate()
                    .filter(|(_, item)| item.kind == kind)
                    .collect();
                if matching.is_empty() {
                    continue;
                }
                section_els.push(self.render_schema_item_section(
                    table_idx,
                    title,
                    &matching,
                    cross_engine,
                    p,
                    mono.clone(),
                    cx,
                ));
            }

            div()
                .id("compare-schema-detail-scroll")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .p_3()
                .flex()
                .flex_col()
                .gap_3()
                .children(section_els)
                .into_any_element()
        } else {
            let obj = table.source.as_ref().or(table.target.as_ref());
            self.render_whole_table_preview(table.status, obj, p, mono, cx)
        };

        div()
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .flex_col()
            .bg(rgb(p.bg))
            .overflow_hidden()
            .child(header)
            .children(unsupported_banner)
            .child(body)
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn render_schema_item_section(
        &self,
        table_idx: usize,
        title: &'static str,
        items: &[(usize, &SchemaDiffItem)],
        cross_engine: bool,
        p: &Palette,
        mono: SharedString,
        cx: &mut Context<Self>,
    ) -> Div {
        let applying = self.session.applying;
        let rows = items.iter().enumerate().map(|(row_i, &(item_idx, item))| {
            let (s_fg, s_bg) = diff_status_badge_colors(item.status, p);
            let item_disabled =
                item.unsupported_reason.is_some() || cross_engine || applying;
            let row_bg = diff_status_row_bg(item.status, p, row_i % 2 == 1);
            let unsupported = item.unsupported_reason.clone();

            div()
                .id(("cmp-item-row", table_idx * 4096 + item_idx))
                .w_full()
                .px_2p5()
                .py_1p5()
                .bg(rgb(row_bg))
                .border_b_1()
                .border_color(rgb(p.grid_line))
                .flex()
                .items_center()
                .gap_2()
                .type_role(TypeRole::Body)
                .child(
                    div().w(px(22.)).flex_none().child(
                        checkbox_sized(Checkbox::new(("cmp-item-cb", table_idx * 4096 + item_idx)))
                            .checked(item.checked)
                            .disabled(item_disabled)
                            .accessibility_label(trf!("Select {name}", name = item.name))
                            .on_change(cx.listener(move |this, _: &bool, _, cx| {
                                this.toggle_schema_item(table_idx, item_idx, cx);
                            })),
                    ),
                )
                .child(
                    div()
                        .w(px(28.))
                        .flex_none()
                        .child(status_glyph_chip(item.status, s_fg, s_bg)),
                )
                .child(
                    div()
                        .w(px(150.))
                        .flex_none()
                        .truncate()
                        .font_family(mono.clone())
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(p.text))
                        .child(item.name.clone()),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .font_family(mono.clone())
                        .type_role(TypeRole::Secondary)
                        .text_color(rgb(if item.source_desc.is_empty() {
                            p.muted
                        } else {
                            p.text
                        }))
                        .child(if item.source_desc.is_empty() {
                            "—".to_string()
                        } else {
                            item.source_desc.clone()
                        }),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .font_family(mono.clone())
                        .type_role(TypeRole::Secondary)
                        .text_color(rgb(if item.target_desc.is_empty() {
                            p.muted
                        } else {
                            p.text
                        }))
                        .child(if item.target_desc.is_empty() {
                            "—".to_string()
                        } else {
                            item.target_desc.clone()
                        }),
                )
                .child(div().w(px(96.)).flex_none().flex().justify_end().child(
                    if let Some(reason) = unsupported {
                        let (wfg, wbg) = warning_chip_colors(p);
                        div()
                            .id(("cmp-item-lock", table_idx * 4096 + item_idx))
                            .flex()
                            .items_center()
                            .gap_1()
                            .px_1p5()
                            .py(px(1.))
                            .corner_sm()
                            .bg(rgb(wbg))
                            .type_role(TypeRole::Micro)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(wfg))
                            .tooltip(move |window, cx| {
                                tooltip_sized(Tooltip::new(reason.clone())).build(window, cx)
                            })
                            .child(Icon::new(IconName::Lock).size(px(10.)))
                            .child(tr("Locked"))
                            .into_any_element()
                    } else if item.destructive {
                        let (dfg, dbg) = destructive_chip_colors(p);
                        let lbl = if item.status == DiffStatus::OnlyTarget {
                            "DROP"
                        } else {
                            "RECREATE"
                        };
                        compact_pill(lbl, dfg, dbg).into_any_element()
                    } else {
                        div().into_any_element()
                    },
                ))
        });

        div()
            .flex()
            .flex_col()
            .gap_1p5()
            .child(section_label(title, Some(items.len()), cx))
            .child(
                div()
                    .w_full()
                    .corner_md()
                    .border_1()
                    .border_color(rgb(p.border))
                    .bg(rgb(p.panel))
                    .overflow_hidden()
                    .child(
                        div()
                            .w_full()
                            .px_2p5()
                            .py_1()
                            .bg(rgb(p.thead))
                            .border_b_1()
                            .border_color(rgb(p.border))
                            .flex()
                            .items_center()
                            .gap_2()
                            .type_role(TypeRole::ColHeader)
                            .text_color(rgb(p.text))
                            .child(div().w(px(22.)).flex_none())
                            .child(div().w(px(28.)).flex_none().child("St"))
                            .child(div().w(px(150.)).flex_none().child(tr("Name")))
                            .child(div().flex_1().min_w_0().child(tr("Source")))
                            .child(div().flex_1().min_w_0().child(tr("Target")))
                            .child(div().w(px(96.)).flex_none().text_right().child(tr("Notes"))),
                    )
                    .children(rows),
            )
    }

    fn render_whole_table_preview(
        &self,
        status: DiffStatus,
        obj: Option<&ObjectSchema>,
        p: &Palette,
        mono: SharedString,
        cx: &App,
    ) -> AnyElement {
        let note = match status {
            DiffStatus::OnlySource => tr("Table exists only on Source. When checked, Sync generates CREATE TABLE (with indexes and foreign keys)."),
            DiffStatus::OnlyTarget => tr("Table exists only on Target. Unchecked by default — checking it generates DROP TABLE."),
            DiffStatus::Identical => tr("Table columns, indexes, and foreign keys match between Source and Target."),
            DiffStatus::Different => "",
        };
        let Some(obj) = obj else {
            return div()
                .p_3()
                .type_role(TypeRole::Secondary)
                .text_color(rgb(p.muted))
                .child(note)
                .into_any_element();
        };

        div()
            .id("compare-schema-table-preview")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .p_3()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .type_role(TypeRole::Secondary)
                    .text_color(rgb(p.muted))
                    .child(note),
            )
            .child(section_label(tr("Columns"), Some(obj.columns.len()), cx))
            .child(
                div()
                    .corner_md()
                    .border_1()
                    .border_color(rgb(p.border))
                    .bg(rgb(p.panel))
                    .overflow_hidden()
                    .children(obj.columns.iter().enumerate().map(|(i, col)| {
                        div()
                            .px_2p5()
                            .py_1()
                            .when(i % 2 == 1, |d| d.bg(rgb(p.zebra)))
                            .border_b_1()
                            .border_color(rgb(p.grid_line))
                            .flex()
                            .items_center()
                            .gap_2()
                            .type_role(TypeRole::Secondary)
                            .font_family(mono.clone())
                            .child(
                                div()
                                    .w(px(180.))
                                    .flex_none()
                                    .truncate()
                                    .text_color(rgb(p.text))
                                    .child(col.name.clone()),
                            )
                            .child(
                                div()
                                    .w(px(160.))
                                    .flex_none()
                                    .truncate()
                                    .text_color(rgb(p.muted))
                                    .child(col.data_type.clone()),
                            )
                            .child(
                                div()
                                    .text_color(rgb(p.muted))
                                    // PK columns are always created NOT NULL (see `compile_create_table`),
                                    // even where SQLite metadata reports them nullable.
                                    .child(if col.nullable && !col.is_primary_key {
                                        "NULL"
                                    } else {
                                        "NOT NULL"
                                    }),
                            )
                            .when(col.is_primary_key, |d| {
                                d.child(compact_pill("PK", p.on_accent, p.accent_fill))
                            })
                    })),
            )
            .when(!obj.indexes.is_empty(), |d| {
                d.child(section_label(tr("Indexes"), Some(obj.indexes.len()), cx))
                    .child(
                        div()
                            .corner_md()
                            .border_1()
                            .border_color(rgb(p.border))
                            .bg(rgb(p.panel))
                            .overflow_hidden()
                            .children(obj.indexes.iter().enumerate().map(|(i, idx)| {
                                div()
                                    .px_2p5()
                                    .py_1()
                                    .when(i % 2 == 1, |d| d.bg(rgb(p.zebra)))
                                    .border_b_1()
                                    .border_color(rgb(p.grid_line))
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .type_role(TypeRole::Secondary)
                                    .font_family(mono.clone())
                                    .child(
                                        div()
                                            .w(px(180.))
                                            .flex_none()
                                            .truncate()
                                            .text_color(rgb(p.text))
                                            .child(idx.name.clone()),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .text_color(rgb(p.muted))
                                            .child(format!("({})", idx.columns.join(", "))),
                                    )
                                    .when(idx.is_unique, |d| {
                                        let (wfg, wbg) = warning_chip_colors(p);
                                        d.child(compact_pill("UNIQUE", wfg, wbg))
                                    })
                            })),
                    )
            })
            .when(!obj.foreign_keys.is_empty(), |d| {
                d.child(section_label(
                    tr("Foreign Keys"),
                    Some(obj.foreign_keys.len()),
                    cx,
                ))
                .child(
                    div()
                        .corner_md()
                        .border_1()
                        .border_color(rgb(p.border))
                        .bg(rgb(p.panel))
                        .overflow_hidden()
                        .children(obj.foreign_keys.iter().enumerate().map(|(i, fk)| {
                            div()
                                .px_2p5()
                                .py_1()
                                .when(i % 2 == 1, |d| d.bg(rgb(p.zebra)))
                                .border_b_1()
                                .border_color(rgb(p.grid_line))
                                .flex()
                                .items_center()
                                .gap_2()
                                .type_role(TypeRole::Secondary)
                                .font_family(mono.clone())
                                .child(
                                    div()
                                        .w(px(180.))
                                        .flex_none()
                                        .truncate()
                                        .text_color(rgb(p.text))
                                        .child(
                                            fk.name
                                                .clone()
                                                .unwrap_or_else(|| tr("(unnamed)").to_string()),
                                        ),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_color(rgb(p.muted))
                                        .child(format!(
                                            "({}) → {} ({})",
                                            fk.columns.join(", "),
                                            fk.referenced_table,
                                            fk.referenced_columns.join(", ")
                                        )),
                                )
                        })),
                )
            })
            .into_any_element()
    }

    fn render_rows_diff_pane(&self, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let sub_bar = self.render_rows_sub_bar(p, cx);

        if self.session.comparing {
            return div()
                .flex_1()
                .min_h_0()
                .flex()
                .flex_col()
                .overflow_hidden()
                .child(sub_bar)
                .child(self.render_loading_diff(
                    tr("Streaming up to 50,000 rows per side in key order…"),
                    p,
                    cx,
                ))
                .into_any_element();
        }

        let keyless_warning = (self.session.selected_common_table().is_some()
            && self.session.selected_key_columns.is_empty())
        .then(|| {
            let (fg, border, bg) = warning_banner_colors(p);
            render_banner(
                IconName::Key,
                fg,
                border,
                bg,
                tr("Table has no primary key — select key column(s) above to compare rows."),
                p,
            )
        });

        let Some(diff) = &self.session.row_diff else {
            let msg = if self.session.source.meta_loading || self.session.target.meta_loading {
                tr("Loading common tables…")
            } else if self.session.common_tables.is_empty() {
                tr("No common tables found between Source and Target")
            } else {
                tr("Pick a table, key column(s), and optional WHERE filter, then click Compare")
            };
            return div()
                .flex_1()
                .min_h_0()
                .flex()
                .flex_col()
                .overflow_hidden()
                .child(sub_bar)
                .children(keyless_warning)
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .flex()
                        .flex_col()
                        .items_center()
                        .justify_center()
                        .gap_3()
                        .child(empty_view(IconName::Table, msg, cx).h_auto())
                        .when(self.can_run_compare(cx) && !self.session.applying, |d| {
                            d.child(
                                primary_button(
                                    "compare-rows-empty-run",
                                    tr("Compare Rows"),
                                    Some(IconName::Play),
                                )
                                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                    this.start_compare(cx);
                                })),
                            )
                        }),
                )
                .into_any_element();
        };

        let trunc_banner = diff.is_truncated().then(|| {
            let (fg, border, bg) = warning_banner_colors(p);
            render_banner(
                IconName::TriangleAlert,
                fg,
                border,
                bg,
                tr("Capped at 50,000 rows per side — Apply Sync is disabled. Add a WHERE filter for complete results."),
                p,
            )
        });

        let dup_banner = (diff.duplicate_source_keys > 0 || diff.duplicate_target_keys > 0).then(|| {
            let (fg, border, bg) = warning_banner_colors(p);
            render_banner(
                IconName::TriangleAlert,
                fg,
                border,
                bg,
                trf!("Excluded {source} source and {target} target duplicate key(s) from diff & sync.", source = diff.duplicate_source_keys, target = diff.duplicate_target_keys),
                p,
            )
        });

        let mismatch_banner = (!diff.source_only_columns.is_empty()
            || !diff.target_only_columns.is_empty())
        .then(|| {
            let mut parts = Vec::new();
            if !diff.source_only_columns.is_empty() {
                parts.push(trf!("Source only: {columns}", columns = diff.source_only_columns.join(", ")));
            }
            if !diff.target_only_columns.is_empty() {
                parts.push(trf!("Target only: {columns}", columns = diff.target_only_columns.join(", ")));
            }
            let (fg, border, bg) = warning_banner_colors(p);
            render_banner(
                IconName::CircleAlert,
                fg,
                border,
                bg,
                trf!("Excluded non-common columns — {columns}", columns = parts.join(" · ")),
                p,
            )
        });

        let filtered_len = self.row_filter_cache.indices().len();
        let grid_el = if filtered_len == 0 {
            let empty_msg = if diff.entries.is_empty() {
                tr("Both tables have 0 rows in scope")
            } else if diff.counts().identical == diff.entries.len() && !self.filters.identical {
                tr("All compared rows are identical — toggle '= Identical' above to inspect them")
            } else {
                tr("No rows match active filters")
            };
            div()
                .flex_1()
                .min_h_0()
                .flex()
                .items_center()
                .justify_center()
                .type_role(TypeRole::Secondary)
                .text_color(rgb(p.muted))
                .child(empty_msg)
                .into_any_element()
        } else {
            self.render_rows_grid(diff, filtered_len, p, cx)
        };

        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .overflow_hidden()
            .child(sub_bar)
            .children(keyless_warning)
            .children(trunc_banner)
            .children(dup_banner)
            .children(mismatch_banner)
            .child(grid_el)
            .into_any_element()
    }

    fn render_rows_sub_bar(&self, p: &Palette, cx: &mut Context<Self>) -> Div {
        let disabled = self.session.comparing || self.session.applying;
        let common_tables = self.session.common_tables.clone();
        let selected_table = self.session.selected_row_table.clone();
        let loading_tables = self.session.source.meta_loading || self.session.target.meta_loading;

        let table_label = match (&selected_table, loading_tables) {
            (Some(t), _) => t.clone(),
            (None, true) => tr("Loading tables…").to_string(),
            (None, false) if common_tables.is_empty() => tr("No common tables").to_string(),
            (None, false) => tr("Select table…").to_string(),
        };
        let weak_tbl = cx.entity().downgrade();
        let table_dropdown = ghost_button("compare-rows-table", table_label, Some(IconName::ChevronDown))
            .max_w_full()
            .flex_shrink(1.)
            .disabled(disabled || common_tables.is_empty())
            .tooltip(tr("Common tables present in both Source and Target"))
            .dropdown_menu_with_anchor(Anchor::TopLeft, move |mut menu, _, _| {
                menu = menu.scrollable(true).max_h(px(280.)).min_w(px(200.));
                for tbl in &common_tables {
                    let name = tbl.display_name.clone();
                    let checked = selected_table.as_deref() == Some(name.as_str());
                    let w = weak_tbl.clone();
                    menu = menu.item(
                        MenuItem::new(name.clone())
                            .checked(checked)
                            .on_click(move |_, _, cx| {
                                w.update(cx, |this, cx| {
                                    this.session.select_common_table(&name);
                                    *this.row_col_widths.borrow_mut() = None;
                                    this.row_display_order.clear();
                                    cx.notify();
                                })
                                .ok();
                            }),
                    );
                }
                menu
            });

        let key_cols = &self.session.selected_key_columns;
        let keys_label = if key_cols.is_empty() {
            tr("Keys: none (pick)").to_string()
        } else {
            trf!("Keys: {columns}", columns = key_cols.join(", "))
        };
        let common_cols: Vec<CommonColumnInfo> = self
            .session
            .selected_common_table()
            .map(|t| t.common_columns.clone())
            .unwrap_or_default();
        let keys_trigger = ghost_button("compare-rows-keys", keys_label, Some(IconName::ChevronDown))
            .max_w_full()
            .flex_shrink(1.)
            .disabled(disabled || common_cols.is_empty())
            .tooltip(tr("Key columns used to match and order rows"));

        let weak_keys = cx.entity().downgrade();
        let keys_popover: AnyElement = if disabled || common_cols.is_empty() {
            keys_trigger.into_any_element()
        } else {
            let selected_keys: HashSet<String> =
                self.session.selected_key_columns.iter().cloned().collect();
            let p_copy = *p;
            let mono = mono_font(cx);
            Popover::new("compare-rows-keys-popover")
                .anchor(Anchor::TopLeft)
                .open(self.keys_popover_open)
                .on_open_change(move |open, _, cx| {
                    weak_keys
                        .update(cx, |this, cx| {
                            this.keys_popover_open = *open;
                            cx.notify();
                        })
                        .ok();
                })
                .trigger(keys_trigger)
                .map(|pop| popover_frame(pop, cx))
                .child(
                    div()
                        .id("compare-rows-keys-list")
                        .w(px(240.))
                        .max_h(px(240.))
                        .overflow_y_scroll()
                        .flex()
                        .flex_col()
                        .gap_0p5()
                        .children(common_cols.into_iter().enumerate().map(|(i, col)| {
                            let is_checked = selected_keys.contains(&col.name);
                            let col_name = col.name.clone();
                            let col_name2 = col.name.clone();
                            div()
                                .id(("cmp-key-opt", i))
                                .px_2()
                                .py_1()
                                .corner_sm()
                                .hover(|s| s.bg(rgb(p_copy.hover)))
                                .cursor_pointer()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                    this.session.toggle_key_column(&col_name);
                                    *this.row_col_widths.borrow_mut() = None;
                                    this.row_display_order.clear();
                                    cx.notify();
                                }))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_1p5()
                                        .min_w_0()
                                        .child(
                                            div()
                                                .flex_none()
                                                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                                    cx.stop_propagation();
                                                })
                                                .child(
                                                    checkbox_sized(Checkbox::new(("cmp-key-cb", i)))
                                                        .checked(is_checked)
                                                        .accessibility_label(trf!("Use key column {column}", column = col.name))
                                                        .on_change(cx.listener(
                                                            move |this, _: &bool, _, cx| {
                                                                this.session
                                                                    .toggle_key_column(&col_name2);
                                                                *this.row_col_widths.borrow_mut() =
                                                                    None;
                                                                this.row_display_order.clear();
                                                                cx.notify();
                                                            },
                                                        )),
                                                ),
                                        )
                                        .child(
                                            div()
                                                .font_family(mono.clone())
                                                .type_role(TypeRole::Body)
                                                .text_color(rgb(p_copy.text))
                                                .truncate()
                                                .child(col.name),
                                        ),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_1()
                                        .flex_none()
                                        .when(col.is_pk, |d| {
                                            d.child(compact_pill("PK", p_copy.on_accent, p_copy.accent_fill))
                                        })
                                        .child(
                                            div()
                                                .font_family(mono.clone())
                                                .type_role(TypeRole::Micro)
                                                .text_color(rgb(p_copy.muted))
                                                .child(col.data_type),
                                        ),
                                )
                        })),
                )
                .into_any_element()
        };

        let has_where = !self.where_input.read(cx).value().trim().is_empty();
        let where_err = self.where_error.clone();
        let where_invalid = where_err.is_some();
        let mono = mono_font(cx);
        let row_stats = self.session.row_diff.as_ref().map(|d| {
            trf!("{source} src · {target} tgt", source = d.source_rows_read, target = d.target_rows_read)
        });

        div()
            .w_full()
            .h(ui_rem(SUB_STRIP_HEIGHT))
            .flex()
            .flex_none()
            .items_center()
            .gap_2()
            .px_2p5()
            .bg(rgb(p.panel))
            .border_b_1()
            .border_color(rgb(p.border))
            .overflow_hidden()
            .child(
                div()
                    .min_w(px(110.))
                    .max_w(px(210.))
                    .flex_shrink(1.)
                    .overflow_hidden()
                    .child(table_dropdown),
            )
            .child(
                div()
                    .min_w(px(90.))
                    .max_w(px(200.))
                    .flex_shrink(1.)
                    .overflow_hidden()
                    .child(keys_popover),
            )
            .child(
                div()
                    .id("compare-where-wrap")
                    .flex_1()
                    .min_w(px(140.))
                    .when_some(where_err, |d, err| {
                        d.tooltip(move |window, cx| {
                            tooltip_sized(Tooltip::new(err.clone())).build(window, cx)
                        })
                    })
                    .child(
                        Input::new(&self.where_input)
                            .manta_input(InputSize::Regular)
                            // The input's own border turns danger, so the error adds no height.
                            .when(where_invalid, |i| i.border_color(rgb(p.danger)))
                            .disabled(disabled)
                            .prefix(
                                div()
                                    .font_family(mono)
                                    .type_role(TypeRole::GroupLabel)
                                    .text_color(rgb(p.muted))
                                    .child("WHERE"),
                            )
                            .when(has_where && !disabled, |inp| {
                                inp.suffix(
                                    div()
                                        .id("compare-where-clear")
                                        .cursor_pointer()
                                        .text_color(rgb(p.muted))
                                        .hover(|s| s.text_color(rgb(p.text)))
                                        .on_click(cx.listener(
                                            |this, _: &ClickEvent, window, cx| {
                                                this.where_input.update(cx, |s, cx| {
                                                    s.set_value("", window, cx);
                                                });
                                                this.where_error = None;
                                                cx.notify();
                                            },
                                        ))
                                        .child(Icon::new(IconName::X).size(px(11.))),
                                )
                            }),
                    ),
            )
            .when_some(row_stats, |d, stats| {
                d.child(
                    div()
                        .flex_none()
                        .type_role(TypeRole::Secondary)
                        .text_color(rgb(p.muted))
                        .child(stats),
                )
            })
    }

    fn render_rows_grid(
        &self,
        diff: &RowDiffResult,
        filtered_len: usize,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mono = mono_font(cx);
        let mono_px = mono_font_size(cx);
        let m = current_ui_prefs(cx)
            .grid_density
            .metrics(mono_px, ui_scale_factor(cx));
        let widths = {
            let mut cache = self.row_col_widths.borrow_mut();
            let valid = cache.as_ref().is_some_and(|(cm, cw)| {
                *cm == m && cw.len() == self.row_display_order.len() + 2
            });
            if !valid {
                *cache = Some((m, compute_rows_col_widths(diff, &self.row_display_order, m)));
            }
            cache.as_ref().map(|(_, cw)| cw.clone()).unwrap_or_default()
        };
        let total_w: Pixels = widths.iter().copied().sum();
        let display_order = self.row_display_order.clone();
        let key_set: HashSet<usize> = diff.key_col_indices.iter().copied().collect();
        let applying = self.session.applying;
        let p_copy = *p;

        let header = div()
            .flex()
            .flex_none()
            .h(px(m.header_height))
            .bg(rgb(p.thead))
            .border_b_1()
            .border_color(rgb(p.border))
            .child(
                div()
                    .w(widths[0])
                    .h_full()
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .border_r_1()
                    .border_color(rgb(p.grid_line))
                    .type_role(TypeRole::ColHeader)
                    .text_color(rgb(p.text))
                    .child(tr("Sync")),
            )
            .child(
                div()
                    .w(widths[1])
                    .h_full()
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .border_r_1()
                    .border_color(rgb(p.grid_line))
                    .type_role(TypeRole::ColHeader)
                    .text_color(rgb(p.text))
                    .child("St"),
            )
            .children(display_order.iter().enumerate().map(|(pos, &col_idx)| {
                let col = &diff.compared_columns[col_idx];
                let is_key = key_set.contains(&col_idx);
                let w = widths[pos + 2];
                div()
                    .w(w)
                    .h_full()
                    .flex_none()
                    .px(px(m.cell_px))
                    .flex()
                    .items_center()
                    .gap_1()
                    .border_r_1()
                    .border_color(rgb(p.grid_line))
                    .overflow_hidden()
                    .when(is_key, |d| {
                        d.child(
                            Icon::new(IconName::Key)
                                .size(px(11.))
                                .flex_none()
                                .text_color(rgb(p.warning)),
                        )
                    })
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .type_role(TypeRole::ColHeader)
                            .text_color(rgb(p.text))
                            .child(col.target_info.name.clone()),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .truncate()
                            .type_role(TypeRole::Micro)
                            .text_color(rgb(p.muted))
                            .child(col.target_info.data_type.to_lowercase()),
                    )
            }));

        let list = uniform_list(
            "compare-rows-uniform-list",
            filtered_len,
            cx.processor(move |this, range: Range<usize>, _window, cx| {
                let Some(diff) = &this.session.row_diff else {
                    return Vec::new();
                };
                range
                    .filter_map(|display_i| {
                        let orig_idx = *this.row_filter_cache.indices().get(display_i)?;
                        let entry = diff.entries.get(orig_idx)?;
                        let row_bg = diff_status_row_bg(entry.status, &p_copy, display_i % 2 == 1);
                        let (st_fg, st_bg) = diff_status_badge_colors(entry.status, &p_copy);
                        let cb_disabled = applying || entry.status == DiffStatus::Identical;

                        let cells = display_order.iter().enumerate().map(|(pos, &col_idx)| {
                            let w = widths[pos + 2];
                            let is_changed = entry.status == DiffStatus::Different
                                && entry.changed_col_indices.contains(&col_idx);

                            let (display_text, tip) = match entry.status {
                                DiffStatus::OnlySource | DiffStatus::Identical => {
                                    let val = entry
                                        .source_values
                                        .get(col_idx)
                                        .unwrap_or(&Value::Null);
                                    let s = cell_preview(val);
                                    (s, None)
                                }
                                DiffStatus::OnlyTarget => {
                                    let val = entry
                                        .target_values
                                        .get(col_idx)
                                        .unwrap_or(&Value::Null);
                                    let s = cell_preview(val);
                                    (s, None)
                                }
                                DiffStatus::Different => {
                                    let src_val = entry
                                        .source_values
                                        .get(col_idx)
                                        .unwrap_or(&Value::Null);
                                    let tgt_val = entry
                                        .target_values
                                        .get(col_idx)
                                        .unwrap_or(&Value::Null);
                                    if is_changed {
                                        let tgt_s = cell_preview(tgt_val);
                                        let src_s = cell_preview(src_val);
                                        let full_tip = trf!("Target (current): {target}\nSource (incoming): {source}", target = tgt_val, source = src_val);
                                        (format!("{tgt_s} → {src_s}"), Some(full_tip))
                                    } else {
                                        (cell_preview(src_val), None)
                                    }
                                }
                            };

                            let cell_id = orig_idx * diff.compared_columns.len().max(1) + col_idx;
                            div()
                                .id(("cmp-row-cell", cell_id))
                                .w(w)
                                .h_full()
                                .flex_none()
                                .px(px(m.cell_px))
                                .flex()
                                .items_center()
                                .border_r_1()
                                .border_color(rgb(p_copy.grid_line))
                                .overflow_hidden()
                                .when(is_changed, |d| d.bg(rgb(changed_cell_bg(&p_copy))))
                                .when_some(tip, |d, tip| {
                                    d.tooltip(move |window, cx| {
                                        tooltip_sized(Tooltip::new(tip.clone())).build(window, cx)
                                    })
                                })
                                .child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .text_color(rgb(p_copy.text))
                                        .child(display_text),
                                )
                        });

                        Some(
                            div()
                                .id(("cmp-row-tr", orig_idx))
                                .w_full()
                                .h(px(m.row_height))
                                .flex()
                                .items_center()
                                .bg(rgb(row_bg))
                                .border_b_1()
                                .border_color(rgb(p_copy.grid_line))
                                .hover(|s| s.bg(rgb(p_copy.hover)))
                                .child(
                                    div()
                                        .w(widths[0])
                                        .h_full()
                                        .flex_none()
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .border_r_1()
                                        .border_color(rgb(p_copy.grid_line))
                                        .child(
                                            checkbox_sized(Checkbox::new(("cmp-row-cb", orig_idx)))
                                                .checked(entry.checked)
                                                .disabled(cb_disabled)
                                                .accessibility_label(trf!("Select row {key}", key = entry.key_display))
                                                .on_change(cx.listener(
                                                    move |this, _: &bool, _, cx| {
                                                        this.toggle_row_entry(orig_idx, cx);
                                                    },
                                                )),
                                        ),
                                )
                                .child(
                                    div()
                                        .w(widths[1])
                                        .h_full()
                                        .flex_none()
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .border_r_1()
                                        .border_color(rgb(p_copy.grid_line))
                                        .child(status_glyph_chip(entry.status, st_fg, st_bg)),
                                )
                                .children(cells)
                                .into_any_element(),
                        )
                    })
                    .collect()
            }),
        )
        .flex_1()
        .track_scroll(&self.rows_list_scroll)
        .map(|mut list| {
            list.style().restrict_scroll_to_axis = Some(true);
            list
        });

        div()
            .flex_1()
            .min_h_0()
            .w_full()
            .flex()
            .flex_col()
            .font_family(mono)
            .text_size(px(mono_px))
            .text_color(rgb(p.text))
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .child(
                        div()
                            .id("compare-rows-scroll-x")
                            .size_full()
                            .overflow_x_scroll()
                            .restrict_scroll_to_axis()
                            .track_scroll(&self.rows_h_scroll)
                            .child(
                                div()
                                    .h_full()
                                    .min_w_full()
                                    .w(total_w)
                                    .flex()
                                    .flex_col()
                                    .child(header)
                                    .child(list),
                            ),
                    )
                    .child(
                        div()
                            .absolute()
                            .top(px(m.header_height))
                            .right_0()
                            .bottom_0()
                            .w(Scrollbar::width())
                            .child(
                                Scrollbar::vertical(&self.rows_list_scroll).viewport_from_layout(),
                            ),
                    ),
            )
            .child(
                div()
                    .flex_none()
                    .w_full()
                    .h(Scrollbar::width())
                    .bg(rgb(p.panel))
                    .border_t_1()
                    .border_color(rgb(p.border))
                    .child(
                        Scrollbar::horizontal(&self.rows_h_scroll)
                            .mode(ScrollbarMode::Always)
                            .viewport_from_layout(),
                    ),
            )
            .into_any_element()
    }

    fn render_loading_diff(
        &self,
        message: &'static str,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap_3()
            .child(
                Icon::new(IconName::RefreshCw)
                    .size(px(24.))
                    .text_color(rgb(p.accent)),
            )
            .child(
                div()
                    .type_role(TypeRole::Body)
                    .text_color(rgb(p.muted))
                    .child(message),
            )
            .child(
                danger_button("compare-loading-cancel", tr("Cancel"), Some(IconName::Square))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.cancel_compare(cx);
                    })),
            )
            .into_any_element()
    }

    fn render_bottom_sql_pane(&self, p: &Palette, cx: &mut Context<Self>) -> Div {
        let script = self.session.cached_script.as_ref();
        let stmt_count = script.map_or(0, |s| s.statements.len());
        let destructive_count = script.map_or(0, |s| s.destructive_count);
        let note = script.map_or("", |s| s.note);
        let validation_issues = script.map(|s| s.validation_issues.as_slice()).unwrap_or(&[]);
        let dragging = self.splitter_drag.is_some();

        let splitter = (!self.sql_pane_collapsed).then(|| {
            div()
                .id("compare-sql-splitter")
                .flex_none()
                .w_full()
                .h(px(6.))
                .cursor(CursorStyle::ResizeUpDown)
                .flex()
                .items_center()
                .bg(rgb(p.panel))
                .hover(|s| s.bg(rgb(p.hover)))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, ev: &MouseDownEvent, _, cx| {
                        this.splitter_drag = Some(SplitterDrag {
                            start_y: f32::from(ev.position.y),
                            start_height: this.sql_pane_height,
                        });
                        cx.notify();
                    }),
                )
                .child(div().w_full().h(px(1.)).bg(rgb(if dragging {
                    p.accent
                } else {
                    p.border
                })))
        });

        let header = div()
            .flex_none()
            .w_full()
            .h(px(SQL_HEADER_H))
            .px_2p5()
            .bg(rgb(p.thead))
            .border_b_1()
            .border_color(rgb(p.border))
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .min_w_0()
                    .child(
                        icon_button(
                            "compare-sql-collapse",
                            if self.sql_pane_collapsed {
                                IconName::ChevronUp
                            } else {
                                IconName::ChevronDown
                            },
                            if self.sql_pane_collapsed {
                                tr("Expand Live SQL pane")
                            } else {
                                tr("Collapse Live SQL pane")
                            },
                        )
                        .size(ButtonSize::IconSm)
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.sql_pane_collapsed = !this.sql_pane_collapsed;
                            cx.notify();
                        })),
                    )
                    .child(
                        div()
                            .type_role(TypeRole::Body)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(p.text))
                            .whitespace_nowrap()
                            .child(trf!("Sync Script ({statements} statements)", statements = stmt_count)),
                    )
                    .when(destructive_count > 0, |d| {
                        let (dfg, dbg) = destructive_chip_colors(p);
                        d.child(compact_pill(
                            trf!("{n} destructive", n = destructive_count),
                            dfg,
                            dbg,
                        ))
                    })
                    .when(!validation_issues.is_empty(), |d| {
                        let (wfg, wbg) = warning_chip_colors(p);
                        d.child(compact_pill(
                            trf!("{n} conflict(s)", n = validation_issues.len()),
                            wfg,
                            wbg,
                        ))
                    })
                    .when(!note.is_empty(), |d| {
                        d.child(
                            div()
                                .min_w_0()
                                .truncate()
                                .type_role(TypeRole::Secondary)
                                .text_color(rgb(p.muted))
                                .child(note),
                        )
                    }),
            )
            .child(
                ghost_button(
                    "compare-copy-sql",
                    if self.copied_sql { tr("Copied") } else { tr("Copy SQL") },
                    Some(if self.copied_sql {
                        IconName::Check
                    } else {
                        IconName::Copy
                    }),
                )
                .flex_none()
                .disabled(stmt_count == 0)
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    this.copy_sql(cx);
                })),
            );

        let body = (!self.sql_pane_collapsed).then(|| {
            let validation_banner = (!validation_issues.is_empty()).then(|| {
                let (fg, border, bg) = danger_banner_colors(p);
                div()
                    .id("compare-sql-validation")
                    .flex_none()
                    .max_h(px(64.))
                    .overflow_y_scroll()
                    .px_3()
                    .py_1p5()
                    .bg(rgb(bg))
                    .border_b_1()
                    .border_color(rgb(border))
                    .flex()
                    .flex_col()
                    .gap_0p5()
                    .children(validation_issues.iter().map(|issue| {
                        div()
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .type_role(TypeRole::Secondary)
                            .child(
                                Icon::new(IconName::TriangleAlert)
                                    .size(px(11.))
                                    .flex_none()
                                    .text_color(rgb(fg)),
                            )
                            .child(div().text_color(rgb(p.text)).child(issue.clone()))
                    }))
            });

            let mono = mono_font(cx);
            let mono_px = mono_font_size(cx);
            let sql_content: AnyElement = match script {
                Some(sc) if !sc.is_empty() => {
                    let (preview, remaining) = sc.preview_sql(SQL_PREVIEW_MAX_STMTS);
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(div().whitespace_nowrap().child(highlighted_sql(preview, cx)))
                        .when(remaining > 0, |d| {
                            d.child(
                                div()
                                    .type_role(TypeRole::Secondary)
                                    .text_color(rgb(p.muted))
                                    .child(trf!("… {n} more statement(s) omitted from preview (Copy SQL, Open in Query, and Apply Sync use the full script).", n = remaining)),
                            )
                        })
                        .into_any_element()
                }
                Some(sc) if !sc.note.is_empty() && self.is_schema_cross_engine() => div()
                    .type_role(TypeRole::Secondary)
                    .text_color(rgb(p.muted))
                    .child(sc.note)
                    .into_any_element(),
                _ => div()
                    .type_role(TypeRole::Secondary)
                    .text_color(rgb(p.muted))
                    .child(tr("No statements selected — compare endpoints or adjust checkboxes above."))
                    .into_any_element(),
            };

            div()
                .flex_1()
                .min_h_0()
                .w_full()
                .flex()
                .flex_col()
                .overflow_hidden()
                .children(validation_banner)
                .child(
                    div()
                        .id("compare-sql-preview")
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .overflow_x_scroll()
                        .p_2p5()
                        .bg(rgb(p.bg))
                        .font_family(mono)
                        .text_size(px(mono_px))
                        .text_color(rgb(p.text))
                        .child(sql_content),
                )
        });

        div()
            .flex_none()
            .w_full()
            .flex()
            .flex_col()
            .bg(rgb(p.panel))
            .when(self.sql_pane_collapsed, |d| {
                d.border_t_1().border_color(rgb(p.border))
            })
            .when(!self.sql_pane_collapsed, |d| {
                d.h(px(clamp_sql_pane_height(self.sql_pane_height)))
            })
            .children(splitter)
            .child(header)
            .children(body)
    }

    fn render_footer(&self, p: &Palette, cx: &mut Context<Self>) -> Div {
        let selected_count = self.selected_count();
        let script = self.session.cached_script.as_ref();
        let stmt_count = script.map_or(0, |s| s.statements.len());
        let destructive_count = script.map_or(0, |s| s.destructive_count);
        let skipped = script.map_or(0, |s| s.skipped_unsupported);

        let summary = if skipped > 0 {
            trf!("{selected} selected · {statements} statements · {skipped} unsupported", selected = selected_count, statements = stmt_count, skipped = skipped)
        } else {
            trf!("{selected} selected · {statements} statements", selected = selected_count, statements = stmt_count)
        };

        let block_reason = self.apply_block();
        let open_enabled = can_open_in_query(
            self.session.target.spec.as_ref(),
            self.session.comparing,
            self.session.applying,
            script,
        );
        let apply_label = if self.session.applying {
            tr("Applying…")
        } else {
            tr("Apply Sync…")
        };
        let measured = f32::from(self.toolbar_width.get());
        let (open_in_menu, apply_in_menu) =
            compare_footer_folds(if measured > 0.0 { measured } else { 800.0 });
        let apply_label_menu = apply_label;
        let apply_blocked = block_reason.is_some();
        let weak_more = cx.entity().downgrade();
        let more_menu = icon_button("compare-footer-more", IconName::Ellipsis, tr("More actions"))
            .size(ButtonSize::IconSm)
            .flex_none()
            .dropdown_menu_with_anchor(Anchor::TopRight, move |mut menu, _, _| {
                if apply_in_menu {
                    let w = weak_more.clone();
                    menu = menu.item(
                        MenuItem::new(apply_label_menu)
                            .disabled(apply_blocked)
                            .on_click(move |_, window, cx| {
                                w.update(cx, |this, cx| this.open_confirm_overlay(window, cx))
                                    .ok();
                            }),
                    );
                }
                let w = weak_more.clone();
                menu.item(
                    MenuItem::new(tr("Open in Query"))
                        .icon(IconName::Code)
                        .disabled(!open_enabled)
                        .on_click(move |_, _, cx| {
                            w.update(cx, |this, cx| this.open_in_query(cx)).ok();
                        }),
                )
            });
        let apply_btn = if destructive_count > 0 {
            danger_button("compare-apply-sync", apply_label, Some(IconName::Play))
        } else {
            primary_button("compare-apply-sync", apply_label, Some(IconName::Play))
        }
        .size(ButtonSize::Compact)
        .disabled(block_reason.is_some())
        .when_some(block_reason, |b, reason| {
            b.tooltip(apply_block_message(reason))
        })
        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
            this.open_confirm_overlay(window, cx);
        }));

        pane_footer_frame(p)
            .w_full()
            .justify_between()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .min_w_0()
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_color(rgb(p.text))
                            .font_weight(FontWeight::MEDIUM)
                            .child(summary),
                    )
                    .when_some(block_reason, |d, reason| {
                        let color = match reason {
                            ApplyBlockReason::TargetReadOnly
                            | ApplyBlockReason::CrossEngineSchemaReadOnly
                            | ApplyBlockReason::RowsTruncated => p.warning,
                            ApplyBlockReason::ValidationIssues => p.danger,
                            _ => p.muted,
                        };
                        d.child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_color(rgb(color))
                                .child(apply_block_message(reason)),
                        )
                    }),
            )
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap_2()
                    .when(!open_in_menu, |d| {
                        d.child(
                            ghost_button("compare-open-query", tr("Open in Query"), Some(IconName::Code))
                                .size(ButtonSize::Compact)
                                .disabled(!open_enabled)
                                .tooltip(tr("Open generated SQL in a Query tab on Target"))
                                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                    this.open_in_query(cx);
                                })),
                        )
                    })
                    .when(!apply_in_menu, |d| d.child(apply_btn))
                    .when(open_in_menu, |d| d.child(more_menu)),
            )
    }

    fn selected_count(&self) -> usize {
        match self.session.mode {
            CompareMode::Schema => self.session.schema_diff.as_ref().map_or(0, |d| {
                let c = d.counts();
                d.tables
                    .iter()
                    .filter(|t| t.status != DiffStatus::Different && t.checked)
                    .count()
                    + c.selected_items
                    + c.selected_objects
            }),
            CompareMode::Rows => self
                .session
                .row_diff
                .as_ref()
                .map_or(0, |d| d.counts().selected),
        }
    }

    /// Renders the Apply-Sync confirmation modal for hoisting at `Shell::render` root.
    pub fn render_confirm_overlay(
        &self,
        entity: &Entity<Self>,
        window: &Window,
        cx: &App,
    ) -> Option<AnyElement> {
        if !self.session.confirm_open {
            return None;
        }
        let p = palette(cx);
        let tgt = self.session.target.spec.as_ref()?;
        let script = self.session.cached_script.as_ref()?;
        let is_prod = tgt.env_tag == EnvTag::Prod;
        let has_sql_preview = is_prod && script.statements.len() > 1;
        let (size, policy, allow_esc) =
            modal_spec(ModalKind::CompareSyncConfirm, self.session.applying, has_sql_preview);
        let expected_db = expected_prod_confirm_name(tgt);
        let typed = self.prod_confirm_input.read(cx).value().to_string();
        let can_confirm = !self.session.applying && can_confirm_prod_apply(tgt, &typed);

        let (env_fg, env_bg) = env_badge_colors(tgt.env_tag, &p);
        let target_display = match &tgt.schema {
            Some(s) => format!("{} · {}.{}", tgt.connection_name, tgt.database, s),
            None => format!("{} · {}", tgt.connection_name, tgt.database),
        };
        let mono = mono_font(cx);

        let weak_close = entity.downgrade();
        let weak_cancel = entity.downgrade();
        let weak_apply = entity.downgrade();

        let confirm_btn = if is_prod || script.destructive_count > 0 {
            danger_button("compare-confirm-apply", tr("Apply Sync"), Some(IconName::Play)).size(ButtonSize::Dialog)
        } else {
            primary_button("compare-confirm-apply", tr("Apply Sync"), Some(IconName::Play)).size(ButtonSize::Dialog)
        }
        .disabled(!can_confirm)
        .on_click(move |_, window, cx| {
            weak_apply
                .update(cx, |this, cx| this.execute_apply_sync(window, cx))
                .ok();
        });

        let body = div()
            .id("compare-confirm-body")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .p_4()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .p_2p5()
                    .corner_md()
                    .bg(rgb(p.bg))
                    .border_1()
                    .border_color(rgb(p.border))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .min_w_0()
                            .child(
                                div()
                                    .flex_none()
                                    .size(px(8.))
                                    .rounded_full()
                                    .bg(rgb(env_color(tgt.env_tag))),
                            )
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .font_family(mono.clone())
                                    .type_role(TypeRole::Body)
                                    .child(target_display),
                            ),
                    )
                    .child(compact_pill(
                        env_label(tgt.env_tag).to_ascii_uppercase(),
                        env_fg,
                        env_bg,
                    )),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .type_role(TypeRole::Body)
                    .child(
                        div()
                            .text_color(rgb(p.text))
                            .child(trf!("Statements to execute: {n}", n = script.statements.len())),
                    )
                    .child(
                        div()
                            .type_role(TypeRole::Secondary)
                            .text_color(rgb(p.muted))
                            .child(script.note),
                    ),
            )
            .when(has_sql_preview, |d| {
                d.child(
                    div()
                        .id("compare-confirm-sql-preview")
                        .max_h(px(160.))
                        .overflow_y_scroll()
                        .overflow_x_scroll()
                        .p_2p5()
                        .corner_md()
                        .bg(rgb(p.bg))
                        .border_1()
                        .border_color(rgb(p.border))
                        .font_family(mono.clone())
                        .text_size(px(mono_font_size(cx)))
                        .child(highlighted_sql(script.sql.clone(), cx)),
                )
            })
            .when(script.destructive_count > 0, |d| {
                let (fg, border, bg) = danger_banner_colors(&p);
                d.child(
                    div()
                        .p_2p5()
                        .corner_md()
                        .border_1()
                        .border_color(rgb(border))
                        .bg(rgb(bg))
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            Icon::new(IconName::ShieldAlert)
                                .size(px(14.))
                                .flex_none()
                                .text_color(rgb(fg)),
                        )
                        .child(
                            div()
                                .type_role(TypeRole::Body)
                                .text_color(rgb(p.text))
                                .child(trf!("Includes {n} destructive DROP/DELETE statement(s). Verify before applying.", n = script.destructive_count)),
                        ),
                )
            })
            .when(is_prod, |d| {
                let (fg, border, bg) = danger_banner_colors(&p);
                d.child(
                    div()
                        .p_2p5()
                        .corner_md()
                        .border_1()
                        .border_color(rgb(border))
                        .bg(rgb(bg))
                        .flex()
                        .flex_col()
                        .gap_1p5()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_1p5()
                                .type_role(TypeRole::Body)
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(fg))
                                .child(Icon::new(IconName::TriangleAlert).size(px(13.)))
                                .child(tr("Production target confirmation")),
                        )
                        .child(
                            div()
                                .type_role(TypeRole::Body)
                                .text_color(rgb(p.text))
                                .child(trf!("Type \"{database}\" to enable Apply Sync:", database = expected_db)),
                        )
                        .child(
                            div()
                                .font_family(mono)
                                .child(
                                    Input::new(&self.prod_confirm_input)
                                        .manta_input(InputSize::Regular),
                                ),
                        ),
                )
            });

        let footer_right = div()
            .flex()
            .items_center()
            .gap_2()
            .child(
                ghost_button("compare-confirm-cancel", tr("Cancel"), None)
                    .size(ButtonSize::Dialog)
                    .disabled(self.session.applying)
                    .track_focus(&self.confirm_cancel_focus)
                    .on_click(move |_, window, cx| {
                        weak_cancel
                            .update(cx, |this, cx| this.close_confirm_overlay(window, cx))
                            .ok();
                    }),
            )
            .child(confirm_btn);

        Some(
            modal_shell(
                "compare-confirm-panel",
                size,
                window.viewport_size(),
                policy,
                allow_esc,
                move |window, cx| {
                    if allow_esc {
                        weak_close
                            .update(cx, |this, cx| this.close_confirm_overlay(window, cx))
                            .ok();
                    }
                },
                tr("Apply Sync to Target?"),
                None,
                body,
                None,
                footer_right,
                cx,
            )
            .focus_trap("compare-confirm-trap", &self.confirm_trap_focus)
            .into_any_element(),
        )
    }

    fn render_toast(&self, p: &Palette, cx: &mut Context<Self>) -> Option<Stateful<Div>> {
        let toast = self.toast.as_ref()?;
        let (icon, icon_color, title, detail, show_recompare) = match toast {
            CompareToast::Applied {
                statements_executed,
                rows_affected,
                elapsed_ms,
            } => {
                let title = match (*statements_executed, *rows_affected) {
                    (1, 1) => trf!("Applied 1 statement (1 row) in {ms} ms", ms = elapsed_ms),
                    (1, rows) => trf!(
                        "Applied 1 statement ({rows} rows) in {ms} ms",
                        rows = rows,
                        ms = elapsed_ms
                    ),
                    (statements, 1) => trf!(
                        "Applied {statements} statements (1 row) in {ms} ms",
                        statements = statements,
                        ms = elapsed_ms
                    ),
                    (statements, rows) => trf!(
                        "Applied {statements} statements ({rows} rows) in {ms} ms",
                        statements = statements,
                        rows = rows,
                        ms = elapsed_ms
                    ),
                };
                (
                    IconName::CircleCheck,
                    p.success,
                    title,
                    None,
                    true,
                )
            }
            CompareToast::Failed {
                message,
                rolled_back,
                wrap_tx,
            } => {
                let rollback_note = if *rolled_back {
                    tr("Rolled back — no changes committed.")
                } else if !*wrap_tx {
                    tr("MySQL/MariaDB DDL commits implicitly per statement — earlier statements may have committed.")
                } else {
                    tr("Changes were not committed.")
                };
                (
                    IconName::CircleAlert,
                    p.danger,
                    tr("Sync failed").to_string(),
                    Some(format!("{message}\n{rollback_note}")),
                    false,
                )
            }
        };

        Some(
            div()
                .id("compare-sync-toast")
                .occlude()
                .absolute()
                .left(px(12.))
                .bottom(ui_rem(PANE_FOOTER_HEIGHT + 10.0))
                .w(px(360.))
                .max_w(relative(0.88))
                .px_3()
                .py_2()
                .corner_md()
                .border_1()
                .border_color(rgb(p.popover_border))
                .bg(rgb(p.popover))
                .shadow_lg()
                .flex()
                .items_start()
                .gap_2()
                .type_role(TypeRole::Body)
                .text_color(rgb(p.text))
                .child(
                    Icon::new(icon)
                        .flex_none()
                        .size_4()
                        .mt_0p5()
                        .text_color(rgb(icon_color)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap_0p5()
                        .child(div().font_weight(FontWeight::MEDIUM).child(title))
                        .when_some(detail, |d, msg| {
                            d.child(
                                div()
                                    .type_role(TypeRole::Secondary)
                                    .text_color(rgb(p.muted))
                                    .child(msg),
                            )
                        }),
                )
                .when(show_recompare, |d| {
                    d.child(
                        ghost_button("compare-toast-recompare", tr("Re-compare"), Some(IconName::RefreshCw))
                            .flex_none()
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.dismiss_toast(cx);
                                this.start_compare(cx);
                            })),
                    )
                })
                .child(
                    icon_button("compare-toast-close", IconName::Close, tr("Dismiss"))
                        .size(ButtonSize::IconSm)
                        .flex_none()
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.dismiss_toast(cx);
                        })),
                ),
        )
    }
}

/// Which footer actions fold into the footer's `⋯` at `width_px`: `(Open in Query, Apply Sync
/// too)`. The summary truncates first; Apply Sync stays visible down to 200px.
fn compare_footer_folds(width_px: f32) -> (bool, bool) {
    (width_px < 300.0, width_px < 200.0)
}

/// A control in the Compare & Sync pane header, in fold-last-first order.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum CompareControl {
    Compare,
    Mode,
    More,
}

/// Splits the header's controls into inline and folded ones for a pane `pane_px` wide (the
/// header keeps ~220px for its icon, title and close button); `⋯` is always inline and 28px.
fn compare_header_partition(pane_px: f32) -> (Vec<CompareControl>, Vec<CompareControl>) {
    let controls = [
        (CompareControl::Compare, 92.0, false),
        (CompareControl::Mode, 132.0, false),
        (CompareControl::More, 28.0, true),
    ];
    let spec: Vec<(f32, bool)> = controls.iter().map(|&(_, w, pin)| (w, pin)).collect();
    let (inline, overflow) = partition_toolbar_actions((pane_px - 220.0).max(0.0), &spec, 6.0, 0.0);
    let pick = |idx: Vec<usize>| idx.into_iter().map(|i| controls[i].0).collect();
    (pick(inline), pick(overflow))
}

impl Render for CompareSyncView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette(cx);
        div()
            .id("compare-sync-root")
            .key_context(COMPARE_SYNC)
            .track_focus(&self.focus)
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(p.bg))
            .text_color(rgb(p.text))
            .overflow_hidden()
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                this.handle_splitter_move(event, cx);
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _: &MouseUpEvent, _, cx| {
                    this.finish_splitter_drag(cx);
                }),
            )
            .on_action(cx.listener(|this, _: &CloseOverlay, window, cx| {
                this.handle_escape(window, cx);
            }))
            .on_action(cx.listener(|this, _: &Escape, window, cx| {
                this.handle_escape(window, cx);
            }))
            .child(width_probe(self.toolbar_width.clone(), cx.entity().downgrade()))
            .child(self.render_endpoints_strip(&p, cx))
            .when(self.saving_preset, |d| {
                let name_empty = self.preset_name_input.read(cx).value().trim().is_empty();
                d.child(
                    sub_strip_frame(&p)
                        .w_full()
                        .gap_2()
                        .child(
                            div()
                                .type_role(TypeRole::Secondary)
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(p.muted))
                                .child(tr("Save preset:")),
                        )
                        .child(div().w(px(260.)).child(
                            Input::new(&self.preset_name_input).manta_input(InputSize::Regular),
                        ))
                        .child(
                            primary_button("cmp-preset-save-ok", tr("Save"), Some(IconName::Check))
                                .disabled(name_empty)
                                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                    this.commit_save_preset(cx);
                                })),
                        )
                        .child(
                            ghost_button("cmp-preset-save-cancel", tr("Cancel"), None)
                                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                    this.saving_preset = false;
                                    this.focus.focus(window, cx);
                                    cx.notify();
                                })),
                        ),
                )
            })
            .child(self.render_filter_strip(&p, cx))
            .child(self.render_main_diff_pane(&p, cx))
            .child(self.render_bottom_sql_pane(&p, cx))
            .child(self.render_footer(&p, cx))
            .children(self.render_toast(&p, cx))
    }
}

fn compact_pill(label: impl Into<SharedString>, fg: u32, bg: u32) -> Div {
    div()
        .flex_none()
        .px_1p5()
        .py(px(1.))
        .corner_sm()
        .bg(rgb(bg))
        .type_role(TypeRole::Micro)
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(fg))
        .child(label.into())
}

fn status_glyph_chip(status: DiffStatus, fg: u32, bg: u32) -> Div {
    div()
        .flex_none()
        .w(px(18.))
        .h(px(16.))
        .corner_sm()
        .bg(rgb(bg))
        .flex()
        .items_center()
        .justify_center()
        .type_role(TypeRole::Micro)
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(fg))
        .child(status_glyph(status))
}

fn render_banner(
    icon: IconName,
    fg: u32,
    border: u32,
    bg: u32,
    message: impl Into<SharedString>,
    p: &Palette,
) -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap_2()
        .px_3()
        .py_1p5()
        .bg(rgb(bg))
        .border_b_1()
        .border_color(rgb(border))
        .child(Icon::new(icon).size(px(13.)).flex_none().text_color(rgb(fg)))
        .child(
            div()
                .type_role(TypeRole::Secondary)
                .text_color(rgb(p.text))
                .child(message.into()),
        )
}

fn table_checkbox_state(
    table: &TableSchemaDiff,
    cross_engine: bool,
    applying: bool,
) -> (bool, bool, bool) {
    let base_disabled =
        table.status == DiffStatus::Identical || table.unsupported_reason.is_some() || cross_engine || applying;
    if table.status == DiffStatus::Different {
        let supported: Vec<&SchemaDiffItem> = table
            .items
            .iter()
            .filter(|i| i.unsupported_reason.is_none())
            .collect();
        let checked_count = supported.iter().filter(|i| i.checked).count();
        let checked = checked_count > 0;
        let indeterminate = checked_count > 0 && checked_count < supported.len();
        (checked, indeterminate, base_disabled || supported.is_empty())
    } else {
        (table.checked, false, base_disabled)
    }
}

fn endpoint_tooltip(spec: &EndpointSpec) -> String {
    let loc = match &spec.schema {
        Some(s) if !spec.database.is_empty() => format!("{}.{}", spec.database, s),
        Some(s) => s.clone(),
        None => spec.database.clone(),
    };
    format!(
        "{} · {} ({} · {} · {})",
        spec.connection_name,
        loc,
        engine_label(spec.engine),
        env_label(spec.env_tag),
        access_mode_label(spec.access_mode)
    )
}

mod helpers {
    use super::*;

    pub(super) const PG_SCHEMA_LIST_SQL: &str =
        "SELECT nspname FROM pg_namespace WHERE nspname NOT LIKE 'pg_%' AND nspname <> 'information_schema' ORDER BY nspname";

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub(super) enum BulkSelectionKind {
        Safe,
        All,
        None,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub(super) enum ApplyBlockReason {
        CompareRunning,
        ApplyRunning,
        NoTarget,
        NoTargetDatabase,
        TargetReadOnly,
        CrossEngineSchemaReadOnly,
        RowsTruncated,
        ValidationIssues,
        NoStatements,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub(super) struct StatusFilters {
        pub(super) only_source: bool,
        pub(super) different: bool,
        pub(super) only_target: bool,
        pub(super) identical: bool,
    }

    impl Default for StatusFilters {
        fn default() -> Self {
            Self {
                only_source: true,
                different: true,
                only_target: true,
                identical: false,
            }
        }
    }

    impl StatusFilters {
        pub(super) fn matches(self, status: DiffStatus) -> bool {
            match status {
                DiffStatus::OnlySource => self.only_source,
                DiffStatus::Different => self.different,
                DiffStatus::OnlyTarget => self.only_target,
                DiffStatus::Identical => self.identical,
            }
        }

        pub(super) fn toggle(&mut self, status: DiffStatus) {
            match status {
                DiffStatus::OnlySource => self.only_source = !self.only_source,
                DiffStatus::Different => self.different = !self.different,
                DiffStatus::OnlyTarget => self.only_target = !self.only_target,
                DiffStatus::Identical => self.identical = !self.identical,
            }
        }
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    pub(super) struct CommonColumnInfo {
        pub(super) name: String,
        pub(super) data_type: String,
        pub(super) is_pk: bool,
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    pub(super) struct CommonTableInfo {
        pub(super) display_name: String,
        pub(super) source: ObjectSchema,
        pub(super) target: ObjectSchema,
        pub(super) common_columns: Vec<CommonColumnInfo>,
        pub(super) default_keys: Vec<String>,
    }

    #[derive(Debug, Clone, Default)]
    pub(super) struct EndpointSlot {
        pub(super) spec: Option<EndpointSpec>,
        pub(super) databases: Vec<String>,
        pub(super) pg_schemas: Vec<String>,
        pub(super) objects: Vec<ObjectSchema>,
        pub(super) objects_ready: bool,
        pub(super) meta_loading: bool,
        pub(super) meta_loading_objects: bool,
        pub(super) meta_error: Option<String>,
        pub(super) meta_job: Option<AbortHandle>,
        pub(super) meta_gen: u64,
    }

    impl EndpointSlot {
        pub(super) fn clear(&mut self) {
            if let Some(job) = self.meta_job.take() {
                job.abort();
            }
            self.meta_gen = self.meta_gen.wrapping_add(1);
            self.spec = None;
            self.databases.clear();
            self.pg_schemas.clear();
            self.objects.clear();
            self.objects_ready = false;
            self.meta_loading = false;
            self.meta_loading_objects = false;
            self.meta_error = None;
        }
    }

    #[derive(Debug, Default)]
    pub(super) struct CompareSessionState {
        pub(super) mode: CompareMode,
        pub(super) source: EndpointSlot,
        pub(super) target: EndpointSlot,
        pub(super) comparing: bool,
        pub(super) applying: bool,
        pub(super) compare_gen: u64,
        pub(super) compare_job: Option<AbortHandle>,
        pub(super) schema_diff: Option<SchemaDiff>,
        pub(super) selected_table_idx: Option<usize>,
        pub(super) selected_object_idx: Option<usize>,
        pub(super) row_diff: Option<RowDiffResult>,
        pub(super) cached_script: Option<CompiledSyncScript>,
        pub(super) compare_error: Option<String>,
        pub(super) confirm_open: bool,
        pub(super) common_tables: Vec<CommonTableInfo>,
        pub(super) selected_row_table: Option<String>,
        pub(super) selected_key_columns: Vec<String>,
    }

    impl CompareSessionState {
        pub(super) fn abort_all_jobs(&mut self) {
            if let Some(job) = self.compare_job.take() {
                job.abort();
            }
            if let Some(job) = self.source.meta_job.take() {
                job.abort();
            }
            if let Some(job) = self.target.meta_job.take() {
                job.abort();
            }
        }

        pub(super) fn cancel_compare(&mut self) {
            if let Some(job) = self.compare_job.take() {
                job.abort();
            }
            self.compare_gen = self.compare_gen.wrapping_add(1);
            self.comparing = false;
        }

        pub(super) fn clear_stale_compare_state(&mut self) {
            self.cancel_compare();
            self.schema_diff = None;
            self.selected_table_idx = None;
            self.selected_object_idx = None;
            self.row_diff = None;
            self.cached_script = None;
            self.compare_error = None;
            self.confirm_open = false;
        }

        pub(super) fn swap_endpoints(&mut self) {
            if let Some(job) = self.source.meta_job.take() {
                job.abort();
                self.source.meta_loading = false;
                self.source.meta_loading_objects = false;
            }
            if let Some(job) = self.target.meta_job.take() {
                job.abort();
                self.target.meta_loading = false;
                self.target.meta_loading_objects = false;
            }
            self.source.meta_gen = self.source.meta_gen.wrapping_add(1);
            self.target.meta_gen = self.target.meta_gen.wrapping_add(1);
            std::mem::swap(&mut self.source, &mut self.target);
            self.clear_stale_compare_state();
            self.refresh_common_tables();
        }

        pub(super) fn refresh_common_tables(&mut self) {
            let (Some(src), Some(tgt)) = (&self.source.spec, &self.target.spec) else {
                self.common_tables.clear();
                self.selected_row_table = None;
                self.selected_key_columns.clear();
                return;
            };
            if !self.source.objects_ready || !self.target.objects_ready {
                self.common_tables.clear();
                self.selected_row_table = None;
                self.selected_key_columns.clear();
                return;
            }
            self.common_tables = compute_common_tables(
                src.engine,
                src.schema.as_deref(),
                &self.source.objects,
                tgt.engine,
                tgt.schema.as_deref(),
                &self.target.objects,
            );
            let prev_name = self.selected_row_table.clone();
            if let Some(prev) = prev_name
                && let Some(tbl) = self
                    .common_tables
                    .iter()
                    .find(|t| t.display_name == prev)
                    .cloned()
            {
                let valid_existing: Vec<String> = self
                    .selected_key_columns
                    .iter()
                    .filter(|k| tbl.common_columns.iter().any(|c| &c.name == *k))
                    .cloned()
                    .collect();
                if !valid_existing.is_empty() {
                    self.selected_key_columns = valid_existing;
                } else {
                    self.selected_key_columns = tbl.default_keys;
                }
            } else if let Some(first) = self.common_tables.first().cloned() {
                self.selected_row_table = Some(first.display_name);
                self.selected_key_columns = first.default_keys;
            } else {
                self.selected_row_table = None;
                self.selected_key_columns.clear();
            }
        }

        pub(super) fn selected_common_table(&self) -> Option<&CommonTableInfo> {
            let name = self.selected_row_table.as_deref()?;
            self.common_tables.iter().find(|t| t.display_name == name)
        }

        pub(super) fn select_common_table(&mut self, table_name: &str) {
            let Some(tbl) = self
                .common_tables
                .iter()
                .find(|t| t.display_name == table_name)
                .cloned()
            else {
                return;
            };
            self.selected_row_table = Some(tbl.display_name);
            self.selected_key_columns = tbl.default_keys;
            self.row_diff = None;
            self.compare_error = None;
            if self.mode == CompareMode::Rows {
                self.cached_script = None;
            }
        }

        pub(super) fn toggle_key_column(&mut self, col_name: &str) {
            if let Some(pos) = self.selected_key_columns.iter().position(|c| c == col_name) {
                self.selected_key_columns.remove(pos);
            } else {
                self.selected_key_columns.push(col_name.to_string());
                if let Some(order) = self.selected_common_table().map(|tbl| {
                    tbl.common_columns
                        .iter()
                        .map(|c| c.name.clone())
                        .collect::<Vec<_>>()
                }) {
                    self.selected_key_columns.sort_by_key(|k| {
                        order.iter().position(|c| c == k).unwrap_or(usize::MAX)
                    });
                }
            }
            self.row_diff = None;
            self.compare_error = None;
            if self.mode == CompareMode::Rows {
                self.cached_script = None;
            }
        }

        pub(super) fn current_sync_capability(&self) -> Option<SyncCapability> {
            let src = self.source.spec.as_ref()?;
            let tgt = self.target.spec.as_ref()?;
            Some(sync_capability(self.mode, src, tgt))
        }

        pub(super) fn is_schema_cross_engine(&self) -> bool {
            matches!(
                self.current_sync_capability(),
                Some(SyncCapability::CrossEngineReadOnly)
            )
        }

        pub(super) fn bulk_selection_disabled(&self) -> bool {
            let has_diff = match self.mode {
                CompareMode::Schema => self.schema_diff.is_some(),
                CompareMode::Rows => self.row_diff.is_some(),
            };
            !has_diff
                || self.comparing
                || self.applying
                || (self.mode == CompareMode::Schema && self.is_schema_cross_engine())
        }

        pub(super) fn apply_bulk_selection(&mut self, kind: BulkSelectionKind) -> bool {
            if self.comparing
                || self.applying
                || (self.mode == CompareMode::Schema && self.is_schema_cross_engine())
            {
                return false;
            }
            match self.mode {
                CompareMode::Schema => {
                    if let Some(diff) = &mut self.schema_diff {
                        match kind {
                            BulkSelectionKind::Safe => diff.select_safe(),
                            BulkSelectionKind::All => diff.select_all(),
                            BulkSelectionKind::None => diff.clear_selection(),
                        }
                    }
                }
                CompareMode::Rows => {
                    if let Some(diff) = &mut self.row_diff {
                        match kind {
                            BulkSelectionKind::Safe => diff.select_safe(),
                            BulkSelectionKind::All => diff.select_all(),
                            BulkSelectionKind::None => diff.clear_selection(),
                        }
                    }
                }
            }
            self.recompile_script();
            true
        }

        pub(super) fn recompile_script(&mut self) {
            let Some(tgt) = self.target.spec.as_ref() else {
                self.cached_script = None;
                return;
            };
            self.cached_script = match self.mode {
                CompareMode::Schema => self
                    .schema_diff
                    .as_ref()
                    .map(|diff| compile_schema_sync(diff, tgt.engine, tgt.schema.as_deref())),
                CompareMode::Rows => self.row_diff.as_ref().map(|diff| {
                    let target_table_name = self
                        .selected_common_table()
                        .filter(|tbl| tbl.source.name == diff.table_name)
                        .or_else(|| {
                            self.common_tables
                                .iter()
                                .find(|tbl| tbl.source.name == diff.table_name)
                        })
                        .map_or(diff.table_name.as_str(), |tbl| tbl.target.name.as_str());
                    let tgt_ref = object_ref(
                        tgt.engine,
                        diff.target_schema.as_deref().or(tgt.schema.as_deref()),
                        target_table_name,
                    );
                    compile_row_sync(diff, tgt.engine, &tgt_ref)
                }),
            };
        }
    }

    /// After a swap, reload metadata when the database list is missing or a
    /// schema-namespaced endpoint has no schema list yet.
    pub(super) fn needs_endpoint_meta_reload(slot: &EndpointSlot, spec: &EndpointSpec) -> bool {
        !spec.connection_id.is_empty()
            && (slot.databases.is_empty()
                || (spec.engine.spec().uses_schema_namespace && slot.pg_schemas.is_empty()))
    }

    pub(super) fn should_fetch_rows_metadata(slot: &EndpointSlot) -> bool {
        slot.spec.is_some() && !slot.objects_ready && !slot.meta_loading_objects
    }

    pub(super) fn should_skip_pick_database(
        slot: &EndpointSlot,
        database: &str,
        mode: CompareMode,
    ) -> bool {
        let Some(spec) = &slot.spec else {
            return false;
        };
        if spec.database != database || slot.meta_loading || slot.meta_error.is_some() {
            return false;
        }
        let pg_ok = !spec.engine.spec().uses_schema_namespace || !slot.pg_schemas.is_empty();
        let objs_ok = mode != CompareMode::Rows || slot.objects_ready;
        pg_ok && objs_ok
    }

    pub(super) fn endpoint_from_config(cfg: &ConnectionConfig) -> EndpointSpec {
        let engine_spec = cfg.engine.spec();
        let database = cfg
            .default_database
            .clone()
            .filter(|d| !d.trim().is_empty())
            .unwrap_or_else(|| {
                if engine_spec.form_kind == ConnectionFormKind::File {
                    engine_spec
                        .implicit_default_database
                        .unwrap_or("main")
                        .to_string()
                } else {
                    String::new()
                }
            });
        let schema = engine_spec.uses_schema_namespace.then(|| {
            engine_spec
                .default_schema
                .unwrap_or("public")
                .to_string()
        });
        EndpointSpec {
            connection_id: cfg.id.clone(),
            connection_name: cfg.name.clone(),
            engine: cfg.engine,
            env_tag: cfg.env_tag,
            access_mode: cfg.access_mode,
            database,
            schema,
        }
    }

    pub(super) fn update_endpoint_from_config(spec: &mut EndpointSpec, cfg: &ConnectionConfig) {
        spec.connection_name = cfg.name.clone();
        spec.env_tag = cfg.env_tag;
        spec.access_mode = cfg.access_mode;
        spec.engine = cfg.engine;
        if spec.database.is_empty()
            && let Some(db) = cfg.default_database.as_deref().filter(|s| !s.trim().is_empty())
        {
            spec.database = db.to_string();
        }
    }

    pub(super) fn resolve_active_database(spec: &EndpointSpec, databases: &[String]) -> String {
        if !spec.database.trim().is_empty()
            && (databases.is_empty() || databases.iter().any(|d| d == &spec.database))
        {
            return spec.database.clone();
        }
        if let Some(default_db) = spec.engine.implicit_default_database()
            && let Some(pg) = databases.iter().find(|d| d.as_str() == default_db)
        {
            return pg.clone();
        }
        if spec
            .engine
            .spec()
            .sql
            .is_some_and(|s| s.parser_dialect == SqlParserDialectKind::MySql)
            && let Some(user_db) = databases.iter().find(|d| {
                !matches!(
                    d.as_str(),
                    "information_schema" | "mysql" | "performance_schema" | "sys"
                )
            })
        {
            return user_db.clone();
        }
        databases
            .first()
            .cloned()
            .unwrap_or_else(|| spec.database.clone())
    }

    pub(super) fn status_glyph(status: DiffStatus) -> &'static str {
        match status {
            DiffStatus::OnlySource => "+",
            DiffStatus::Different => "~",
            DiffStatus::OnlyTarget => "−",
            DiffStatus::Identical => "=",
        }
    }

    pub(super) fn status_label(status: DiffStatus) -> &'static str {
        match status {
            DiffStatus::OnlySource => tr("Only in Source"),
            DiffStatus::Different => tr("Different"),
            DiffStatus::OnlyTarget => tr("Only in Target"),
            DiffStatus::Identical => tr("Identical"),
        }
    }

    pub(super) fn diff_status_badge_colors(status: DiffStatus, p: &Palette) -> (u32, u32) {
        match status {
            DiffStatus::OnlySource => (p.success, composite(p.success, ACCESS_PILL_ALPHA, p.panel)),
            DiffStatus::Different => (p.warning, composite(p.warning, ACCESS_PILL_ALPHA, p.panel)),
            DiffStatus::OnlyTarget => (p.danger, composite(p.danger, ACCESS_PILL_ALPHA, p.panel)),
            DiffStatus::Identical => (p.muted, p.selected),
        }
    }

    pub(super) fn diff_status_row_bg(status: DiffStatus, p: &Palette, zebra: bool) -> u32 {
        match status {
            DiffStatus::OnlySource => composite(p.success, 0.08, p.panel),
            DiffStatus::OnlyTarget => composite(p.danger, 0.08, p.panel),
            DiffStatus::Different | DiffStatus::Identical => {
                if zebra {
                    p.zebra
                } else {
                    p.panel
                }
            }
        }
    }

    pub(super) fn changed_cell_bg(p: &Palette) -> u32 {
        composite(p.warning, 0.14, p.panel)
    }

    pub(super) fn env_badge_colors(tag: EnvTag, p: &Palette) -> (u32, u32) {
        let fg = match tag {
            EnvTag::Local => p.success,
            EnvTag::Staging => p.warning,
            EnvTag::Prod => p.danger,
        };
        (fg, composite(fg, ACCESS_PILL_ALPHA, p.panel))
    }

    pub(super) fn destructive_chip_colors(p: &Palette) -> (u32, u32) {
        (p.danger, composite(p.danger, ACCESS_PILL_ALPHA, p.panel))
    }

    pub(super) fn warning_chip_colors(p: &Palette) -> (u32, u32) {
        (p.warning, composite(p.warning, ACCESS_PILL_ALPHA, p.panel))
    }

    pub(super) fn warning_banner_colors(p: &Palette) -> (u32, u32, u32) {
        (
            p.warning,
            composite(p.warning, 0.45, p.border),
            composite(p.warning, 0.12, p.panel),
        )
    }

    pub(super) fn danger_banner_colors(p: &Palette) -> (u32, u32, u32) {
        (
            p.danger,
            composite(p.danger, 0.45, p.border),
            composite(p.danger, 0.10, p.panel),
        )
    }

    pub(super) fn readonly_badge_colors(p: &Palette) -> (u32, u32) {
        access_pill_colors(AccessMode::ReadOnly, p)
    }

    pub(super) fn filter_chip_colors(
        status: DiffStatus,
        active: bool,
        p: &Palette,
    ) -> (u32, u32, u32) {
        if !active {
            return (p.muted, p.border, p.bg);
        }
        if status == DiffStatus::Identical {
            return (p.text, p.popover_border, p.selected);
        }
        let (fg, bg) = diff_status_badge_colors(status, p);
        (fg, composite(fg, 0.45, p.border), bg)
    }

    pub(super) fn clamp_sql_pane_height(height: f32) -> f32 {
        height.clamp(SQL_PANE_MIN_H, SQL_PANE_MAX_H)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn apply_block_reason(
        mode: CompareMode,
        source: Option<&EndpointSpec>,
        target: Option<&EndpointSpec>,
        comparing: bool,
        applying: bool,
        rows_truncated: bool,
        script: Option<&CompiledSyncScript>,
    ) -> Option<ApplyBlockReason> {
        if comparing {
            return Some(ApplyBlockReason::CompareRunning);
        }
        if applying {
            return Some(ApplyBlockReason::ApplyRunning);
        }
        let Some(tgt) = target else {
            return Some(ApplyBlockReason::NoTarget);
        };
        if tgt.database.trim().is_empty() {
            return Some(ApplyBlockReason::NoTargetDatabase);
        }
        if tgt.access_mode == AccessMode::ReadOnly {
            return Some(ApplyBlockReason::TargetReadOnly);
        }
        if mode == CompareMode::Schema
            && source.is_some_and(|src| !engines_schema_sync_compatible(src.engine, tgt.engine))
        {
            return Some(ApplyBlockReason::CrossEngineSchemaReadOnly);
        }
        if mode == CompareMode::Rows && rows_truncated {
            return Some(ApplyBlockReason::RowsTruncated);
        }
        let Some(sc) = script else {
            return Some(ApplyBlockReason::NoStatements);
        };
        if !sc.validation_issues.is_empty() {
            return Some(ApplyBlockReason::ValidationIssues);
        }
        if sc.is_empty() {
            return Some(ApplyBlockReason::NoStatements);
        }
        None
    }

    pub(super) fn apply_block_message(reason: ApplyBlockReason) -> &'static str {
        match reason {
            ApplyBlockReason::CompareRunning => tr("Comparison in progress…"),
            ApplyBlockReason::ApplyRunning => tr("Applying sync…"),
            ApplyBlockReason::NoTarget => tr("Select a Target connection"),
            ApplyBlockReason::NoTargetDatabase => tr("Select a Target database"),
            ApplyBlockReason::TargetReadOnly => tr("Target is Read-Only"),
            ApplyBlockReason::CrossEngineSchemaReadOnly => tr("Cross-engine schema sync disabled"),
            ApplyBlockReason::RowsTruncated => {
                tr("Truncated at 50,000 rows — add a WHERE filter to apply sync")
            }
            ApplyBlockReason::ValidationIssues => {
                tr("Resolve validation conflicts before applying sync")
            }
            ApplyBlockReason::NoStatements => tr("No executable statements selected"),
        }
    }

    pub(super) fn can_open_in_query(
        target: Option<&EndpointSpec>,
        comparing: bool,
        applying: bool,
        script: Option<&CompiledSyncScript>,
    ) -> bool {
        !comparing
            && !applying
            && target.is_some_and(|t| !t.database.trim().is_empty())
            && script.is_some_and(|s| !s.is_empty())
    }

    pub(super) fn expected_prod_confirm_name(target: &EndpointSpec) -> &str {
        let db = target.database.trim();
        if db.is_empty() {
            target.connection_name.trim()
        } else {
            db
        }
    }

    pub(super) fn can_confirm_prod_apply(target: &EndpointSpec, typed_db_name: &str) -> bool {
        if target.env_tag != EnvTag::Prod {
            return true;
        }
        typed_db_name.trim() == expected_prod_confirm_name(target)
    }

    pub(super) fn parse_pg_schema_rows(result: &QueryResult) -> Vec<String> {
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for row in &result.rows {
            let Some(val) = row.first() else {
                continue;
            };
            let name = match val {
                Value::Null => continue,
                Value::Text(s) => s.trim().to_string(),
                other => other.to_string().trim().to_string(),
            };
            if !name.is_empty() && seen.insert(name.clone()) {
                out.push(name);
            }
        }
        out
    }

    pub(super) fn fallback_schemas(objects: &[ObjectSchema], default_schema: &str) -> Vec<String> {
        let mut set = BTreeSet::new();
        for obj in objects {
            if let Some(s) = obj.schema.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                set.insert(s.to_string());
            }
        }
        set.insert(default_schema.to_string());
        set.into_iter().collect()
    }

    pub(super) fn fallback_pg_schemas(objects: &[ObjectSchema]) -> Vec<String> {
        fallback_schemas(objects, "public")
    }

    pub(super) fn resolve_schema_selection(
        schemas: &[String],
        current: Option<&str>,
        default_schema: Option<&str>,
    ) -> Option<String> {
        if let Some(cur) = current
            && schemas.iter().any(|s| s == cur)
        {
            return Some(cur.to_string());
        }
        if let Some(default_sch) = default_schema
            && schemas.iter().any(|s| s == default_sch)
        {
            return Some(default_sch.to_string());
        }
        schemas.first().cloned()
    }

    pub(super) async fn fetch_endpoint_schemas(
        driver: &dyn DriverAdapter,
        engine: EngineKind,
        database: &str,
    ) -> Vec<String> {
        if engine
            .spec()
            .sql
            .is_some_and(|s| s.parser_dialect == SqlParserDialectKind::Postgres)
        {
            return fetch_pg_schemas(driver, database).await;
        }
        let default_schema = engine.spec().default_schema.unwrap_or("public");
        match driver.get_schema(database, None).await {
            Ok(summary) => fallback_schemas(&summary.objects, default_schema),
            Err(_) => vec![default_schema.to_string()],
        }
    }

    pub(super) async fn fetch_pg_schemas(
        driver: &dyn DriverAdapter,
        database: &str,
    ) -> Vec<String> {
        if check_execution(
            EngineKind::Postgres,
            AccessMode::ReadOnly,
            ExecutionIntent::Read,
            PG_SCHEMA_LIST_SQL,
        )
        .is_ok()
            && let Ok(res) = driver.execute_read(database, PG_SCHEMA_LIST_SQL, None).await
        {
            let parsed = parse_pg_schema_rows(&res);
            if !parsed.is_empty() {
                return parsed;
            }
        }

        match driver.get_schema(database, None).await {
            Ok(summary) => fallback_pg_schemas(&summary.objects),
            Err(_) => vec!["public".to_string()],
        }
    }

    fn ident_key(case_sensitive: bool, ident: &str) -> String {
        let trimmed = ident.trim();
        if case_sensitive {
            trimmed.to_string()
        } else {
            trimmed.to_ascii_lowercase()
        }
    }

    fn filter_tables_in_scope<'a>(
        objs: &'a [ObjectSchema],
        schema: Option<&str>,
    ) -> Vec<&'a ObjectSchema> {
        objs.iter()
            .filter(|o| o.kind.eq_ignore_ascii_case("table"))
            .filter(|o| match schema {
                Some(expected) => o.schema.as_deref() == Some(expected),
                None => true,
            })
            .collect()
    }

    pub(super) fn compute_common_tables(
        source_engine: EngineKind,
        source_schema: Option<&str>,
        source_objects: &[ObjectSchema],
        target_engine: EngineKind,
        target_schema: Option<&str>,
        target_objects: &[ObjectSchema],
    ) -> Vec<CommonTableInfo> {
        let case_sensitive = identifiers_case_sensitive(source_engine, target_engine);

        let src_tables = filter_tables_in_scope(source_objects, source_schema);
        let tgt_tables = filter_tables_in_scope(target_objects, target_schema);
        let mut matched_tgt = vec![false; tgt_tables.len()];
        let mut common = Vec::new();

        for src in src_tables {
            let key = ident_key(case_sensitive, &src.name);
            let Some(tgt_idx) = tgt_tables.iter().enumerate().position(|(i, t)| {
                !matched_tgt[i] && ident_key(case_sensitive, &t.name) == key
            }) else {
                continue;
            };
            matched_tgt[tgt_idx] = true;
            let tgt = tgt_tables[tgt_idx];

            let mut common_columns = Vec::new();
            let mut src_pks = Vec::new();
            let mut tgt_pks = Vec::new();

            for scol in &src.columns {
                let ckey = ident_key(case_sensitive, &scol.name);
                if let Some(tcol) = tgt
                    .columns
                    .iter()
                    .find(|tc| ident_key(case_sensitive, &tc.name) == ckey)
                {
                    let is_pk = tcol.is_primary_key || scol.is_primary_key;
                    if tcol.is_primary_key {
                        tgt_pks.push(scol.name.clone());
                    }
                    if scol.is_primary_key {
                        src_pks.push(scol.name.clone());
                    }
                    common_columns.push(CommonColumnInfo {
                        name: scol.name.clone(),
                        data_type: tcol.data_type.clone(),
                        is_pk,
                    });
                }
            }

            if common_columns.is_empty() {
                continue;
            }
            let default_keys = if !tgt_pks.is_empty() {
                tgt_pks
            } else {
                src_pks
            };

            common.push(CommonTableInfo {
                display_name: src.name.clone(),
                source: src.clone(),
                target: tgt.clone(),
                common_columns,
                default_keys,
            });
        }

        common.sort_by(|a, b| {
            a.display_name
                .to_ascii_lowercase()
                .cmp(&b.display_name.to_ascii_lowercase())
                .then_with(|| a.display_name.cmp(&b.display_name))
        });
        common
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
    pub(super) enum SchemaObjectFilter {
        #[default]
        All,
        Tables,
        Views,
        Routines,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub(super) enum MasterRow {
        GroupHeader { label: &'static str, count: usize },
        Table(usize),
        Object(usize),
    }

    pub(super) fn build_schema_master_rows(
        diff: &SchemaDiff,
        filters: StatusFilters,
        object_filter: SchemaObjectFilter,
        query: &str,
    ) -> Vec<MasterRow> {
        let q = query.trim().to_ascii_lowercase();
        let mut rows = Vec::new();

        if matches!(
            object_filter,
            SchemaObjectFilter::All | SchemaObjectFilter::Tables
        ) {
            let tbl_indices = filtered_schema_table_indices(diff, filters, query);
            if !tbl_indices.is_empty() {
                rows.push(MasterRow::GroupHeader {
                    label: tr("Tables"),
                    count: tbl_indices.len(),
                });
                rows.extend(tbl_indices.into_iter().map(MasterRow::Table));
            }
        }

        if matches!(
            object_filter,
            SchemaObjectFilter::All | SchemaObjectFilter::Views
        ) {
            let view_indices: Vec<usize> = diff
                .objects
                .iter()
                .enumerate()
                .filter(|(_, o)| o.kind == DdlObjectKind::View && filters.matches(o.status))
                .filter(|(_, o)| q.is_empty() || o.name.to_ascii_lowercase().contains(&q))
                .map(|(idx, _)| idx)
                .collect();
            if !view_indices.is_empty() {
                rows.push(MasterRow::GroupHeader {
                    label: tr("Views"),
                    count: view_indices.len(),
                });
                rows.extend(view_indices.into_iter().map(MasterRow::Object));
            }
        }

        if matches!(
            object_filter,
            SchemaObjectFilter::All | SchemaObjectFilter::Routines
        ) {
            let routine_indices: Vec<usize> = diff
                .objects
                .iter()
                .enumerate()
                .filter(|(_, o)| o.kind != DdlObjectKind::View && filters.matches(o.status))
                .filter(|(_, o)| q.is_empty() || o.name.to_ascii_lowercase().contains(&q))
                .map(|(idx, _)| idx)
                .collect();
            if !routine_indices.is_empty() {
                rows.push(MasterRow::GroupHeader {
                    label: tr("Routines & Triggers"),
                    count: routine_indices.len(),
                });
                rows.extend(routine_indices.into_iter().map(MasterRow::Object));
            }
        }

        rows
    }

    pub(super) fn apply_preset_to_session(
        session: &mut CompareSessionState,
        connections: &[ConnectionConfig],
        preset: &ComparePreset,
    ) -> Result<(), String> {
        let Some(src_cfg) = connections
            .iter()
            .find(|c| c.id == preset.source.connection_id)
        else {
            let msg = trf!("Preset \"{preset}\": Source connection no longer exists.", preset = preset.name);
            session.compare_error = Some(msg.clone());
            return Err(msg);
        };
        let Some(tgt_cfg) = connections
            .iter()
            .find(|c| c.id == preset.target.connection_id)
        else {
            let msg = trf!("Preset \"{preset}\": Target connection no longer exists.", preset = preset.name);
            session.compare_error = Some(msg.clone());
            return Err(msg);
        };

        session.clear_stale_compare_state();
        session.mode = preset.mode;

        let mut src_ep = endpoint_from_config(src_cfg);
        src_ep.database = preset.source.database.clone();
        src_ep.schema = preset.source.schema.clone();
        session.source.spec = Some(src_ep);
        session.source.objects.clear();
        session.source.objects_ready = false;

        let mut tgt_ep = endpoint_from_config(tgt_cfg);
        tgt_ep.database = preset.target.database.clone();
        tgt_ep.schema = preset.target.schema.clone();
        session.target.spec = Some(tgt_ep);
        session.target.objects.clear();
        session.target.objects_ready = false;

        session.selected_row_table = preset.row_table.clone();
        session.selected_key_columns = preset.key_columns.clone();
        Ok(())
    }

    pub(super) async fn fetch_endpoint_ddl_objects(
        drv: &dyn DriverAdapter,
        ep: &EndpointSpec,
        objs: &[ObjectSchema],
    ) -> Vec<DdlObjectInput> {
        let mut out = Vec::new();
        let pg_schema = ep
            .engine
            .spec()
            .uses_schema_namespace
            .then_some(ep.schema.as_deref())
            .flatten();

        for obj in objs {
            if !obj.kind.eq_ignore_ascii_case("view") {
                continue;
            }
            if let Some(target_sc) = pg_schema
                && obj.schema.as_deref() != Some(target_sc)
            {
                continue;
            }
            let view_schema = obj.schema.as_deref().or(ep.schema.as_deref());
            if let Ok(Some(ddl)) = drv.view_definition(&ep.database, view_schema, &obj.name).await {
                out.push(DdlObjectInput {
                    kind: DdlObjectKind::View,
                    name: obj.name.clone(),
                    schema: obj.schema.clone().or_else(|| ep.schema.clone()),
                    table: None,
                    ddl: Some(ddl),
                });
            }
        }

        if let Ok(routines) = drv.list_routines(&ep.database).await {
            for r in routines {
                let kind = match r.kind {
                    RoutineKind::Function => DdlObjectKind::Function,
                    RoutineKind::Procedure => DdlObjectKind::Procedure,
                    RoutineKind::Trigger => DdlObjectKind::Trigger,
                    _ => continue,
                };
                if let Some(target_sc) = pg_schema
                    && r.schema.as_deref() != Some(target_sc)
                {
                    continue;
                }
                let ddl = match drv.routine_definition(&ep.database, &r).await {
                    Ok(Some(def)) => def.ddl,
                    _ => None,
                };
                out.push(DdlObjectInput {
                    kind,
                    name: r.display_name(),
                    schema: r.schema.clone(),
                    table: r.table.clone(),
                    ddl,
                });
            }
        }

        out
    }

    pub(super) fn filtered_schema_table_indices(
        diff: &SchemaDiff,
        filters: StatusFilters,
        query: &str,
    ) -> Vec<usize> {
        let q = query.trim().to_ascii_lowercase();
        diff.tables
            .iter()
            .enumerate()
            .filter(|(_, table)| filters.matches(table.status))
            .filter(|(_, table)| {
                if q.is_empty() {
                    return true;
                }
                table.table_name.to_ascii_lowercase().contains(&q)
                    || table
                        .items
                        .iter()
                        .any(|item| item.name.to_ascii_lowercase().contains(&q))
            })
            .map(|(idx, _)| idx)
            .collect()
    }

    pub(super) fn filtered_row_entry_indices(
        diff: &RowDiffResult,
        filters: StatusFilters,
        query: &str,
    ) -> Vec<usize> {
        let q = query.trim().to_ascii_lowercase();
        diff.entries
            .iter()
            .enumerate()
            .filter(|(_, entry)| filters.matches(entry.status))
            .filter(|(_, entry)| {
                if q.is_empty() {
                    return true;
                }
                entry.key_display.to_ascii_lowercase().contains(&q)
                    || entry
                        .source_values
                        .iter()
                        .any(|v| v.to_string().to_ascii_lowercase().contains(&q))
                    || entry
                        .target_values
                        .iter()
                        .any(|v| v.to_string().to_ascii_lowercase().contains(&q))
            })
            .map(|(idx, _)| idx)
            .collect()
    }

    /// Memoized filtered row indices for the Rows grid; render only reads it.
    #[derive(Debug, Default)]
    pub(super) struct RowFilterCache {
        indices: Vec<usize>,
    }

    impl RowFilterCache {
        pub(super) fn recompute(
            &mut self,
            diff: Option<&RowDiffResult>,
            filters: StatusFilters,
            query: &str,
        ) {
            self.indices = diff
                .map(|d| filtered_row_entry_indices(d, filters, query))
                .unwrap_or_default();
        }

        pub(super) fn clear(&mut self) {
            self.indices.clear();
        }

        pub(super) fn indices(&self) -> &[usize] {
            &self.indices
        }
    }

    /// Both endpoints must have a non-empty database selected before comparing.
    pub(super) fn endpoints_have_databases(
        source: Option<&EndpointSpec>,
        target: Option<&EndpointSpec>,
    ) -> bool {
        matches!((source, target), (Some(s), Some(t))
            if !s.database.trim().is_empty() && !t.database.trim().is_empty())
    }

    pub(super) fn build_rows_display_order(diff: &RowDiffResult) -> Vec<usize> {
        let mut order = Vec::with_capacity(diff.compared_columns.len());
        let mut seen = vec![false; diff.compared_columns.len()];
        for &kidx in &diff.key_col_indices {
            if kidx < seen.len() && !seen[kidx] {
                seen[kidx] = true;
                order.push(kidx);
            }
        }
        for (idx, used) in seen.into_iter().enumerate() {
            if !used {
                order.push(idx);
            }
        }
        order
    }

    pub(super) fn compute_rows_col_widths(
        diff: &RowDiffResult,
        display_order: &[usize],
        m: GridMetrics,
    ) -> Vec<Pixels> {
        let mut widths = Vec::with_capacity(display_order.len() + 2);
        let ui_scale = (m.type_char_px / (11.0 * 0.56)).max(1.0);
        widths.push(px((38.0 * ui_scale).round()));
        widths.push(px((36.0 * ui_scale).round()));
        for &col_idx in display_order {
            let col = &diff.compared_columns[col_idx];
            let widest = diff
                .entries
                .iter()
                .take(50)
                .map(|entry| {
                    let s_len = entry
                        .source_values
                        .get(col_idx)
                        .map_or(0, |v| cell_preview(v).chars().count());
                    let t_len = entry
                        .target_values
                        .get(col_idx)
                        .map_or(0, |v| cell_preview(v).chars().count());
                    if entry.status == DiffStatus::Different
                        && entry.changed_col_indices.contains(&col_idx)
                    {
                        s_len + t_len + 3
                    } else {
                        s_len.max(t_len)
                    }
                })
                .max()
                .unwrap_or(0);
            let w = column_width_with_metrics(
                &col.target_info.name,
                &col.target_info.data_type,
                widest,
                m,
            )
            .clamp(100.0, 280.0);
            widths.push(px(w));
        }
        widths
    }
}

#[cfg(test)]
mod header_tests {
    use super::{CompareControl::*, compare_footer_folds, compare_header_partition};

    #[test]
    fn footer_folds_at_300_and_200() {
        assert_eq!(compare_footer_folds(300.0), (false, false));
        assert_eq!(compare_footer_folds(299.9), (true, false));
        assert_eq!(compare_footer_folds(200.0), (true, false));
        assert_eq!(compare_footer_folds(199.9), (true, true));
        assert_eq!(compare_footer_folds(140.0), (true, true));
    }

    #[test]
    fn header_folds_at_boundaries_and_keeps_more() {
        // 92 + 132 + 28 + 2 gaps of 6 = 264, plus 220 reserved.
        let (_, overflow) = compare_header_partition(484.0);
        assert!(overflow.is_empty());
        let (inline, overflow) = compare_header_partition(483.0);
        assert_eq!(overflow, vec![Mode]);
        assert_eq!(inline, vec![Compare, More]);
        for w in [0.0, 140.0, 300.0] {
            let (inline, overflow) = compare_header_partition(w);
            assert!(inline.contains(&More) && !overflow.contains(&More), "{w}");
        }
        let (inline, _) = compare_header_partition(140.0);
        assert_eq!(inline, vec![More]);
    }
}

#[cfg(test)]
mod tests {
    use std::future::Future;
    use std::pin::Pin;
    use std::time::Duration;

    use manta_app::compare::presets::{ComparePreset, PresetEndpoint};
    use manta_app::compare::row_diff::{AlignedColumn, RowDiffEntry, RowDiffResult};
    use manta_app::compare::schema_diff::{
        DdlObjectDiff, DdlObjectKind, SchemaDiff, TableSchemaDiff,
    };
    use manta_app::compare::schema_sql::CompiledSyncScript;
    use manta_app::compare::{CompareMode, DiffStatus, EndpointSpec};
    use manta_app::ui::tokens::{DARK, LIGHT, contrast};
    use manta_core::connection::{AccessMode, ConnectionConfig, EngineKind, EnvTag};
    use manta_core::driver::{
        CellEdit, ColumnInfo, DriverAdapter, DriverCapabilities, ObjectSchema, PageRequest,
        QueryResult, SchemaSummary, Value,
    };
    use manta_core::{MantaError, Result};

    use super::helpers::*;

    fn ep(
        id: &str,
        engine: EngineKind,
        env_tag: EnvTag,
        access_mode: AccessMode,
        db: &str,
        schema: Option<&str>,
    ) -> EndpointSpec {
        EndpointSpec {
            connection_id: id.to_string(),
            connection_name: id.to_string(),
            engine,
            env_tag,
            access_mode,
            database: db.to_string(),
            schema: schema.map(str::to_string),
        }
    }

    fn non_empty_script(validation_issues: Vec<String>) -> CompiledSyncScript {
        CompiledSyncScript {
            statements: vec!["CREATE TABLE t (id INT);".to_string()],
            sql: "CREATE TABLE t (id INT);".to_string(),
            wrap_tx: true,
            note: "Runs atomically in one transaction",
            destructive_count: 0,
            skipped_unsupported: 0,
            validation_issues,
        }
    }

    #[test]
    fn wcag_aa_contrast_on_all_compare_badges_and_rows() {
        for (theme_name, p) in [("dark", DARK), ("light", LIGHT)] {
            for status in [
                DiffStatus::OnlySource,
                DiffStatus::Different,
                DiffStatus::OnlyTarget,
                DiffStatus::Identical,
            ] {
                let (fg, bg) = diff_status_badge_colors(status, &p);
                let ratio = contrast(fg, bg);
                assert!(
                    ratio >= 4.5,
                    "{theme_name} badge {status:?}: #{fg:06x} on #{bg:06x} contrast {ratio:.2} < 4.5"
                );

                for active in [true, false] {
                    let (cfg, _, cbg) = filter_chip_colors(status, active, &p);
                    let r = contrast(cfg, cbg);
                    assert!(
                        r >= 4.5,
                        "{theme_name} filter_chip {status:?} active={active}: #{cfg:06x} on #{cbg:06x} contrast {r:.2} < 4.5"
                    );
                }

                for zebra in [false, true] {
                    let rbg = diff_status_row_bg(status, &p, zebra);
                    let r = contrast(p.text, rbg);
                    assert!(
                        r >= 4.5,
                        "{theme_name} row_text {status:?} zebra={zebra}: #{:06x} on #{rbg:06x} contrast {r:.2} < 4.5",
                        p.text
                    );
                    let mr = contrast(p.muted, rbg);
                    assert!(
                        mr >= 4.5,
                        "{theme_name} row_muted {status:?} zebra={zebra}: #{:06x} on #{rbg:06x} contrast {mr:.2} < 4.5",
                        p.muted
                    );
                }
            }

            let cell_bg = changed_cell_bg(&p);
            assert!(
                contrast(p.text, cell_bg) >= 4.5,
                "{theme_name} changed_cell_bg failed AA"
            );

            for tag in [EnvTag::Local, EnvTag::Staging, EnvTag::Prod] {
                let (fg, bg) = env_badge_colors(tag, &p);
                assert!(
                    contrast(fg, bg) >= 4.5,
                    "{theme_name} env_badge {tag:?}: #{fg:06x} on #{bg:06x} failed AA"
                );
            }

            let (ro_fg, ro_bg) = readonly_badge_colors(&p);
            assert!(
                contrast(ro_fg, ro_bg) >= 4.5,
                "{theme_name} readonly_badge failed AA"
            );

            let (des_fg, des_bg) = destructive_chip_colors(&p);
            assert!(
                contrast(des_fg, des_bg) >= 4.5,
                "{theme_name} destructive_chip failed AA"
            );

            let (warn_fg, warn_bg) = warning_chip_colors(&p);
            assert!(
                contrast(warn_fg, warn_bg) >= 4.5,
                "{theme_name} warning_chip failed AA"
            );

            let (w_fg, _, w_bg) = warning_banner_colors(&p);
            assert!(
                contrast(w_fg, w_bg) >= 4.5,
                "{theme_name} warning_banner icon failed AA"
            );
            assert!(
                contrast(p.text, w_bg) >= 4.5,
                "{theme_name} warning_banner text failed AA"
            );

            let (d_fg, _, d_bg) = danger_banner_colors(&p);
            assert!(
                contrast(d_fg, d_bg) >= 4.5,
                "{theme_name} danger_banner icon failed AA"
            );
            assert!(
                contrast(p.text, d_bg) >= 4.5,
                "{theme_name} danger_banner text failed AA"
            );
        }
    }

    #[test]
    fn apply_gate_blocks_readonly_cross_engine_truncated_and_validation_issues() {
        let src_pg = ep(
            "src",
            EngineKind::Postgres,
            EnvTag::Staging,
            AccessMode::ApprovalRequired,
            "app",
            Some("public"),
        );
        let tgt_pg_ro = ep(
            "tgt",
            EngineKind::Postgres,
            EnvTag::Prod,
            AccessMode::ReadOnly,
            "app",
            Some("public"),
        );
        let tgt_pg_rw = ep(
            "tgt",
            EngineKind::Postgres,
            EnvTag::Prod,
            AccessMode::ApprovalRequired,
            "app",
            Some("public"),
        );
        let tgt_mysql = ep(
            "tgt-my",
            EngineKind::MySql,
            EnvTag::Local,
            AccessMode::AutoApprove,
            "app",
            None,
        );
        let ok_script = non_empty_script(Vec::new());
        let invalid_script = non_empty_script(vec!["Unchecked parent table".to_string()]);
        let empty_script = CompiledSyncScript {
            statements: Vec::new(),
            sql: String::new(),
            wrap_tx: true,
            note: "",
            destructive_count: 0,
            skipped_unsupported: 0,
            validation_issues: Vec::new(),
        };

        assert_eq!(
            apply_block_reason(
                CompareMode::Schema,
                Some(&src_pg),
                Some(&tgt_pg_ro),
                false,
                false,
                false,
                Some(&ok_script),
            ),
            Some(ApplyBlockReason::TargetReadOnly)
        );
        assert_eq!(
            apply_block_reason(
                CompareMode::Schema,
                Some(&src_pg),
                Some(&tgt_mysql),
                false,
                false,
                false,
                Some(&empty_script),
            ),
            Some(ApplyBlockReason::CrossEngineSchemaReadOnly)
        );
        assert_eq!(
            apply_block_reason(
                CompareMode::Rows,
                Some(&src_pg),
                Some(&tgt_pg_rw),
                false,
                false,
                true,
                Some(&ok_script),
            ),
            Some(ApplyBlockReason::RowsTruncated)
        );
        assert!(can_open_in_query(
            Some(&tgt_pg_rw),
            false,
            false,
            Some(&ok_script),
        ));
        assert!(!can_open_in_query(
            Some(&tgt_pg_rw),
            false,
            false,
            Some(&empty_script),
        ));
        assert_eq!(
            apply_block_reason(
                CompareMode::Schema,
                Some(&src_pg),
                Some(&tgt_pg_rw),
                false,
                false,
                false,
                Some(&invalid_script),
            ),
            Some(ApplyBlockReason::ValidationIssues)
        );
        assert_eq!(
            apply_block_reason(
                CompareMode::Schema,
                Some(&src_pg),
                Some(&tgt_pg_rw),
                false,
                false,
                false,
                Some(&empty_script),
            ),
            Some(ApplyBlockReason::NoStatements)
        );
        assert_eq!(
            apply_block_reason(
                CompareMode::Schema,
                Some(&src_pg),
                Some(&tgt_pg_rw),
                true,
                false,
                false,
                Some(&ok_script),
            ),
            Some(ApplyBlockReason::CompareRunning)
        );
        assert_eq!(
            apply_block_reason(
                CompareMode::Schema,
                Some(&src_pg),
                Some(&tgt_pg_rw),
                false,
                true,
                false,
                Some(&ok_script),
            ),
            Some(ApplyBlockReason::ApplyRunning)
        );
        assert_eq!(
            apply_block_reason(
                CompareMode::Schema,
                Some(&src_pg),
                Some(&tgt_pg_rw),
                false,
                false,
                false,
                Some(&ok_script),
            ),
            None
        );

        assert!(!can_confirm_prod_apply(&tgt_pg_rw, "wrong"));
        assert!(can_confirm_prod_apply(&tgt_pg_rw, "app"));
        assert!(can_confirm_prod_apply(&tgt_mysql, ""));
        assert_eq!(clamp_sql_pane_height(10.0), super::SQL_PANE_MIN_H);
        assert_eq!(clamp_sql_pane_height(999.0), super::SQL_PANE_MAX_H);
    }

    struct MockPgDriver {
        fail_query: bool,
        observed_sql: std::sync::Mutex<Option<String>>,
        schemas_in_pg_namespace: Vec<String>,
        objects_in_get_schema: Vec<ObjectSchema>,
    }

    impl DriverAdapter for MockPgDriver {
        fn engine(&self) -> EngineKind {
            EngineKind::Postgres
        }
        fn capabilities(&self) -> DriverCapabilities {
            DriverCapabilities::default()
        }
        fn list_databases<'life0, 'async_trait>(
            &'life0 self,
        ) -> Pin<Box<dyn Future<Output = Result<Vec<String>>> + Send + 'async_trait>>
        where
            'life0: 'async_trait,
            Self: 'async_trait,
        {
            Box::pin(async { Ok(vec!["app".to_string()]) })
        }
        fn get_schema<'life0, 'life1, 'life2, 'async_trait>(
            &'life0 self,
            db: &'life1 str,
            _object: Option<&'life2 str>,
        ) -> Pin<Box<dyn Future<Output = Result<SchemaSummary>> + Send + 'async_trait>>
        where
            'life0: 'async_trait,
            'life1: 'async_trait,
            'life2: 'async_trait,
            Self: 'async_trait,
        {
            let database = db.to_string();
            let objects = self.objects_in_get_schema.clone();
            Box::pin(async move { Ok(SchemaSummary { database, objects }) })
        }
        fn fetch_page<'life0, 'life1, 'async_trait>(
            &'life0 self,
            _database: &'life1 str,
            _req: PageRequest,
        ) -> Pin<Box<dyn Future<Output = Result<QueryResult>> + Send + 'async_trait>>
        where
            'life0: 'async_trait,
            'life1: 'async_trait,
            Self: 'async_trait,
        {
            Box::pin(async { unimplemented!() })
        }
        fn execute_read<'life0, 'life1, 'life2, 'async_trait>(
            &'life0 self,
            _database: &'life1 str,
            query: &'life2 str,
            _limit: Option<usize>,
        ) -> Pin<Box<dyn Future<Output = Result<QueryResult>> + Send + 'async_trait>>
        where
            'life0: 'async_trait,
            'life1: 'async_trait,
            'life2: 'async_trait,
            Self: 'async_trait,
        {
            *self.observed_sql.lock().unwrap() = Some(query.to_string());
            let fail = self.fail_query;
            let schemas = self.schemas_in_pg_namespace.clone();
            Box::pin(async move {
                if fail {
                    return Err(MantaError::Driver("permission denied for pg_namespace".into()));
                }
                Ok(QueryResult {
                    columns: vec![ColumnInfo {
                        name: "nspname".into(),
                        data_type: "name".into(),
                        nullable: false,
                        is_primary_key: false,
                        default_value: None,
                        is_auto_generated: false,
                        origin: None,
                        is_generated: false,
                        on_update_expr: None,
                        enum_values: Vec::new(),
                    }],
                    rows: schemas
                        .into_iter()
                        .map(|s| vec![Value::Text(s)])
                        .collect(),
                    ..Default::default()
                })
            })
        }
        fn execute_write<'life0, 'life1, 'life2, 'async_trait>(
            &'life0 self,
            _database: &'life1 str,
            _statement: &'life2 str,
        ) -> Pin<Box<dyn Future<Output = Result<QueryResult>> + Send + 'async_trait>>
        where
            'life0: 'async_trait,
            'life1: 'async_trait,
            'life2: 'async_trait,
            Self: 'async_trait,
        {
            Box::pin(async { unimplemented!() })
        }
        fn apply_edits<'life0, 'life1, 'life2, 'life3, 'async_trait>(
            &'life0 self,
            _database: &'life1 str,
            _table: &'life2 str,
            _edits: &'life3 [CellEdit],
        ) -> Pin<Box<dyn Future<Output = Result<u64>> + Send + 'async_trait>>
        where
            'life0: 'async_trait,
            'life1: 'async_trait,
            'life2: 'async_trait,
            'life3: 'async_trait,
            Self: 'async_trait,
        {
            Box::pin(async { unimplemented!() })
        }
        fn close<'life0, 'async_trait>(
            &'life0 self,
        ) -> Pin<Box<dyn Future<Output = Result<()>> + Send + 'async_trait>>
        where
            'life0: 'async_trait,
            Self: 'async_trait,
        {
            Box::pin(async { Ok(()) })
        }
    }

    #[test]
    fn pg_schema_list_query_fallback_and_swap_state_reset() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            // 1. Primary path: pg_namespace includes empty target schemas like `v2`.
            let drv_ok = MockPgDriver {
                fail_query: false,
                observed_sql: std::sync::Mutex::new(None),
                schemas_in_pg_namespace: vec!["audit".into(), "public".into(), "v2".into()],
                objects_in_get_schema: vec![],
            };
            let got = fetch_pg_schemas(&drv_ok, "prod").await;
            assert_eq!(got, vec!["audit", "public", "v2"]);
            assert_eq!(
                drv_ok.observed_sql.lock().unwrap().as_deref(),
                Some(PG_SCHEMA_LIST_SQL)
            );

            // 2. Fallback path: pg_namespace fails -> falls back to get_schema + "public".
            let drv_err = MockPgDriver {
                fail_query: true,
                observed_sql: std::sync::Mutex::new(None),
                schemas_in_pg_namespace: vec![],
                objects_in_get_schema: vec![ObjectSchema {
                    name: "events".into(),
                    schema: Some("analytics".into()),
                    kind: "table".into(),
                    columns: vec![],
                    indexes: vec![],
                    foreign_keys: vec![],
                }],
            };
            let fallback = fetch_pg_schemas(&drv_err, "prod").await;
            assert_eq!(fallback, vec!["analytics", "public"]);

            // 3. Swap cancels in-flight compare AbortHandle and resets stale diffs/scripts/errors.
            let pending = tokio::spawn(async {
                tokio::time::sleep(Duration::from_secs(60)).await;
            });
            let abort_handle = pending.abort_handle();

            let mut session = CompareSessionState {
                mode: CompareMode::Schema,
                source: EndpointSlot {
                    spec: Some(ep(
                        "src",
                        EngineKind::Postgres,
                        EnvTag::Staging,
                        AccessMode::ApprovalRequired,
                        "db_a",
                        Some("public"),
                    )),
                    ..Default::default()
                },
                target: EndpointSlot {
                    spec: Some(ep(
                        "tgt",
                        EngineKind::Postgres,
                        EnvTag::Prod,
                        AccessMode::ReadOnly,
                        "db_b",
                        Some("v2"),
                    )),
                    ..Default::default()
                },
                comparing: true,
                applying: false,
                compare_gen: 3,
                compare_job: Some(abort_handle),
                schema_diff: Some(SchemaDiff {
                    source_engine: EngineKind::Postgres,
                    target_engine: EngineKind::Postgres,
                    source_schema: Some("public".into()),
                    target_schema: Some("v2".into()),
                    tables: vec![TableSchemaDiff {
                        table_name: "users".into(),
                        source: None,
                        target: None,
                        status: DiffStatus::OnlySource,
                        unsupported_reason: None,
                        checked: true,
                        items: vec![],
                    }],
                    objects: vec![],
                }),
                selected_table_idx: Some(0),
                row_diff: Some(RowDiffResult {
                    table_name: "users".into(),
                    source_engine: EngineKind::Postgres,
                    target_engine: EngineKind::Postgres,
                    source_schema: Some("public".into()),
                    target_schema: Some("v2".into()),
                    key_columns: vec!["id".into()],
                    key_col_indices: vec![0],
                    compared_columns: Vec::<AlignedColumn>::new(),
                    source_only_columns: vec![],
                    target_only_columns: vec![],
                    entries: Vec::<RowDiffEntry>::new(),
                    source_rows_read: 0,
                    target_rows_read: 0,
                    source_truncated: false,
                    target_truncated: false,
                    duplicate_source_keys: 0,
                    duplicate_target_keys: 0,
                }),
                cached_script: Some(non_empty_script(vec!["stale issue".into()])),
                compare_error: Some("stale error".into()),
                confirm_open: true,
                ..Default::default()
            };

            session.swap_endpoints();

            assert!(!session.comparing);
            assert!(session.compare_job.is_none());
            assert!(session.compare_gen > 3);
            assert!(session.schema_diff.is_none());
            assert!(session.selected_table_idx.is_none());
            assert!(session.row_diff.is_none());
            assert!(session.cached_script.is_none());
            assert!(session.compare_error.is_none());
            assert!(!session.confirm_open);
            assert_eq!(session.source.spec.as_ref().unwrap().connection_id, "tgt");
            assert_eq!(session.target.spec.as_ref().unwrap().connection_id, "src");
            let join_err = pending.await.unwrap_err();
            assert!(join_err.is_cancelled());
        });
    }

    #[test]
    fn cross_engine_bulk_selection_is_locked() {
        let mut session = CompareSessionState {
            mode: CompareMode::Schema,
            source: EndpointSlot {
                spec: Some(ep(
                    "src",
                    EngineKind::Postgres,
                    EnvTag::Local,
                    AccessMode::AutoApprove,
                    "app",
                    Some("public"),
                )),
                ..Default::default()
            },
            target: EndpointSlot {
                spec: Some(ep(
                    "tgt",
                    EngineKind::MySql,
                    EnvTag::Local,
                    AccessMode::AutoApprove,
                    "app",
                    None,
                )),
                ..Default::default()
            },
            schema_diff: Some(SchemaDiff {
                source_engine: EngineKind::Postgres,
                target_engine: EngineKind::MySql,
                source_schema: Some("public".into()),
                target_schema: None,
                tables: vec![TableSchemaDiff {
                    table_name: "legacy_tbl".into(),
                    source: None,
                    target: None,
                    status: DiffStatus::OnlyTarget,
                    unsupported_reason: None,
                    checked: false,
                    items: vec![],
                }],
                objects: vec![],
            }),
            ..Default::default()
        };

        assert!(session.bulk_selection_disabled());
        assert!(!session.apply_bulk_selection(BulkSelectionKind::All));
        assert!(!session.schema_diff.as_ref().unwrap().tables[0].checked);
        assert!(!session.apply_bulk_selection(BulkSelectionKind::Safe));
        assert!(!session.apply_bulk_selection(BulkSelectionKind::None));
    }

    #[test]
    fn rows_recompile_script_uses_target_table_casing() {
        let col_id = ColumnInfo {
            name: "id".into(),
            data_type: "int4".into(),
            nullable: false,
            is_primary_key: true,
            default_value: None,
            is_auto_generated: false,
            origin: None,
            is_generated: false,
            on_update_expr: None,
            enum_values: Vec::new(),
        };
        let col_name = ColumnInfo {
            name: "name".into(),
            data_type: "text".into(),
            nullable: false,
            is_primary_key: false,
            default_value: None,
            is_auto_generated: false,
            origin: None,
            is_generated: false,
            on_update_expr: None,
            enum_values: Vec::new(),
        };
        let src_obj = ObjectSchema {
            name: "Users".into(),
            schema: None,
            kind: "table".into(),
            columns: vec![col_id.clone(), col_name.clone()],
            indexes: vec![],
            foreign_keys: vec![],
        };
        let tgt_obj = ObjectSchema {
            name: "users".into(),
            schema: Some("public".into()),
            kind: "table".into(),
            columns: vec![col_id.clone(), col_name.clone()],
            indexes: vec![],
            foreign_keys: vec![],
        };

        let mut session = CompareSessionState {
            mode: CompareMode::Rows,
            source: EndpointSlot {
                spec: Some(ep(
                    "src",
                    EngineKind::MySql,
                    EnvTag::Local,
                    AccessMode::ReadOnly,
                    "app",
                    None,
                )),
                objects: vec![src_obj.clone()],
                objects_ready: true,
                ..Default::default()
            },
            target: EndpointSlot {
                spec: Some(ep(
                    "tgt",
                    EngineKind::Postgres,
                    EnvTag::Staging,
                    AccessMode::ApprovalRequired,
                    "app",
                    Some("public"),
                )),
                objects: vec![tgt_obj.clone()],
                objects_ready: true,
                ..Default::default()
            },
            row_diff: Some(RowDiffResult {
                table_name: "Users".into(),
                source_engine: EngineKind::MySql,
                target_engine: EngineKind::Postgres,
                source_schema: None,
                target_schema: Some("public".into()),
                key_columns: vec!["id".into()],
                key_col_indices: vec![0],
                compared_columns: vec![
                    AlignedColumn {
                        source_idx: 0,
                        target_idx: 0,
                        source_info: col_id.clone(),
                        target_info: col_id,
                        writable: true,
                    },
                    AlignedColumn {
                        source_idx: 1,
                        target_idx: 1,
                        source_info: col_name.clone(),
                        target_info: col_name,
                        writable: true,
                    },
                ],
                source_only_columns: vec![],
                target_only_columns: vec![],
                entries: vec![RowDiffEntry {
                    key_display: "1".into(),
                    status: DiffStatus::OnlySource,
                    checked: true,
                    source_values: vec![Value::Int(1), Value::Text("Alice".into())],
                    target_values: vec![],
                    changed_col_indices: vec![],
                }],
                source_rows_read: 1,
                target_rows_read: 0,
                source_truncated: false,
                target_truncated: false,
                duplicate_source_keys: 0,
                duplicate_target_keys: 0,
            }),
            ..Default::default()
        };

        session.refresh_common_tables();
        session.recompile_script();

        let sql = &session.cached_script.as_ref().unwrap().sql;
        assert!(
            sql.contains(r#"INSERT INTO "public"."users""#),
            "expected target table casing \"public\".\"users\", got: {sql}"
        );
        assert!(
            !sql.contains(r#""public"."Users""#),
            "unexpected source table casing \"public\".\"Users\" in: {sql}"
        );
    }

    #[test]
    fn rows_metadata_load_not_blocked_by_schema_load_and_same_db_repick_preserves_diff() {
        let mut slot = EndpointSlot {
            spec: Some(ep(
                "src",
                EngineKind::Postgres,
                EnvTag::Local,
                AccessMode::ApprovalRequired,
                "app",
                Some("public"),
            )),
            pg_schemas: vec!["public".into()],
            meta_loading: true,
            meta_loading_objects: false,
            objects_ready: false,
            ..Default::default()
        };

        // Switching to Rows while Schema-only metadata load is in flight must trigger objects load.
        assert!(should_fetch_rows_metadata(&slot));

        // Once object-loading job is active or objects are ready, avoid duplicate restart.
        slot.meta_loading_objects = true;
        assert!(!should_fetch_rows_metadata(&slot));

        slot.meta_loading = false;
        slot.meta_loading_objects = false;
        slot.objects_ready = true;
        assert!(!should_fetch_rows_metadata(&slot));

        // Re-picking the already-loaded DB should skip clearing stale diff state.
        assert!(should_skip_pick_database(&slot, "app", CompareMode::Schema));
        assert!(should_skip_pick_database(&slot, "app", CompareMode::Rows));
        assert!(!should_skip_pick_database(&slot, "other_db", CompareMode::Schema));

        // If an error is present, re-picking the same DB should retry.
        slot.meta_error = Some("transient failure".into());
        assert!(!should_skip_pick_database(&slot, "app", CompareMode::Schema));
    }

    #[test]
    fn missing_database_blocks_compare_and_apply_and_row_filter_cache_tracks_filters() {
        let src = ep("src", EngineKind::Postgres, EnvTag::Local, AccessMode::AutoApprove, "app", Some("public"));
        let tgt = ep("tgt", EngineKind::Postgres, EnvTag::Local, AccessMode::AutoApprove, "app", Some("public"));
        let tgt_no_db = ep("tgt", EngineKind::Postgres, EnvTag::Local, AccessMode::AutoApprove, "  ", Some("public"));

        assert!(endpoints_have_databases(Some(&src), Some(&tgt)));
        assert!(!endpoints_have_databases(Some(&src), Some(&tgt_no_db)));
        assert!(!endpoints_have_databases(None, Some(&tgt)));

        let script = non_empty_script(Vec::new());
        assert_eq!(
            apply_block_reason(CompareMode::Schema, Some(&src), Some(&tgt_no_db), false, false, false, Some(&script)),
            Some(ApplyBlockReason::NoTargetDatabase)
        );
        assert!(!can_open_in_query(Some(&tgt_no_db), false, false, Some(&script)));
        assert!(can_open_in_query(Some(&tgt), false, false, Some(&script)));

        // Swap reload: PG endpoint with databases but no schema list must reload.
        let mut slot = EndpointSlot { databases: vec!["app".into()], ..Default::default() };
        assert!(needs_endpoint_meta_reload(&slot, &src));
        slot.pg_schemas = vec!["public".into()];
        assert!(!needs_endpoint_meta_reload(&slot, &src));
        let my = ep("my", EngineKind::MySql, EnvTag::Local, AccessMode::AutoApprove, "app", None);
        assert!(!needs_endpoint_meta_reload(&EndpointSlot { databases: vec!["app".into()], ..Default::default() }, &my));

        let entry = |key: &str, status: DiffStatus| RowDiffEntry {
            key_display: key.into(),
            status,
            checked: true,
            source_values: vec![],
            target_values: vec![],
            changed_col_indices: vec![],
        };
        let diff = RowDiffResult {
            table_name: "users".into(),
            source_engine: EngineKind::Postgres,
            target_engine: EngineKind::Postgres,
            source_schema: None,
            target_schema: None,
            key_columns: vec!["id".into()],
            key_col_indices: vec![0],
            compared_columns: Vec::<AlignedColumn>::new(),
            source_only_columns: vec![],
            target_only_columns: vec![],
            entries: vec![
                entry("1", DiffStatus::OnlySource),
                entry("2", DiffStatus::Identical),
                entry("12", DiffStatus::Different),
            ],
            source_rows_read: 3,
            target_rows_read: 2,
            source_truncated: false,
            target_truncated: false,
            duplicate_source_keys: 0,
            duplicate_target_keys: 0,
        };
        let mut cache = RowFilterCache::default();
        cache.recompute(Some(&diff), StatusFilters::default(), "");
        assert_eq!(cache.indices(), &[0, 2]);
        cache.recompute(Some(&diff), StatusFilters::default(), "12");
        assert_eq!(cache.indices(), &[2]);
        cache.clear();
        assert!(cache.indices().is_empty());
        cache.recompute(None, StatusFilters::default(), "");
        assert!(cache.indices().is_empty());
    }

    #[test]
    fn load_preset_missing_connection_sets_error_without_panicking() {
        let mut session = CompareSessionState::default();
        let mut cfg = ConnectionConfig::new("src-db", EngineKind::Postgres, EnvTag::Local);
        cfg.id = "src-1".into();
        let preset = ComparePreset {
            id: "p1".into(),
            name: "Staging → Prod".into(),
            mode: CompareMode::Schema,
            source: PresetEndpoint {
                connection_id: "src-1".into(),
                database: "app".into(),
                schema: Some("public".into()),
            },
            target: PresetEndpoint {
                connection_id: "deleted-tgt".into(),
                database: "app".into(),
                schema: Some("public".into()),
            },
            row_table: None,
            key_columns: vec![],
        };
        let err = apply_preset_to_session(&mut session, &[cfg], &preset).unwrap_err();
        assert!(err.contains("Target connection no longer exists"), "{err}");
        assert_eq!(session.compare_error.as_deref(), Some(err.as_str()));
    }

    #[test]
    fn grouped_master_rows_filter_by_object_kind_and_search() {
        let diff = SchemaDiff {
            source_engine: EngineKind::Postgres,
            target_engine: EngineKind::Postgres,
            source_schema: Some("public".into()),
            target_schema: Some("public".into()),
            tables: vec![TableSchemaDiff {
                table_name: "orders".into(),
                source: None,
                target: None,
                status: DiffStatus::OnlySource,
                unsupported_reason: None,
                checked: true,
                items: vec![],
            }],
            objects: vec![
                DdlObjectDiff {
                    kind: DdlObjectKind::View,
                    name: "v_active_orders".into(),
                    schema: Some("public".into()),
                    table: None,
                    status: DiffStatus::Different,
                    source_ddl: Some("CREATE VIEW v_active_orders AS SELECT 1".into()),
                    target_ddl: Some("CREATE VIEW v_active_orders AS SELECT 2".into()),
                    destructive: false,
                    unsupported_reason: None,
                    checked: true,
                },
                DdlObjectDiff {
                    kind: DdlObjectKind::Trigger,
                    name: "trg_audit".into(),
                    schema: Some("public".into()),
                    table: Some("orders".into()),
                    status: DiffStatus::OnlySource,
                    source_ddl: Some("CREATE TRIGGER trg_audit".into()),
                    target_ddl: None,
                    destructive: false,
                    unsupported_reason: None,
                    checked: true,
                },
            ],
        };

        let all = build_schema_master_rows(
            &diff,
            StatusFilters::default(),
            SchemaObjectFilter::All,
            "",
        );
        assert_eq!(
            all,
            vec![
                MasterRow::GroupHeader {
                    label: "Tables",
                    count: 1
                },
                MasterRow::Table(0),
                MasterRow::GroupHeader {
                    label: "Views",
                    count: 1
                },
                MasterRow::Object(0),
                MasterRow::GroupHeader {
                    label: "Routines & Triggers",
                    count: 1
                },
                MasterRow::Object(1),
            ]
        );

        let views_only = build_schema_master_rows(
            &diff,
            StatusFilters::default(),
            SchemaObjectFilter::Views,
            "active",
        );
        assert_eq!(
            views_only,
            vec![
                MasterRow::GroupHeader {
                    label: "Views",
                    count: 1
                },
                MasterRow::Object(0),
            ]
        );
    }

    #[test]
    fn compute_rows_col_widths_scales_with_grid_metrics() {
        use gpui_kit::px;
        use manta_app::ui::tokens::GridDensity;

        let diff = RowDiffResult {
            table_name: "items".into(),
            source_engine: EngineKind::Postgres,
            target_engine: EngineKind::Postgres,
            source_schema: None,
            target_schema: None,
            key_columns: vec![],
            key_col_indices: vec![],
            compared_columns: vec![AlignedColumn {
                source_idx: 0,
                target_idx: 0,
                target_info: ColumnInfo {
                    name: "description".into(),
                    data_type: "varchar".into(),
                    nullable: true,
                    is_primary_key: false,
                    default_value: None,
                    is_auto_generated: false,
                    origin: None,
                    is_generated: false,
                    on_update_expr: None,
                    enum_values: Vec::new(),
                },
                source_info: ColumnInfo {
                    name: "description".into(),
                    data_type: "varchar".into(),
                    nullable: true,
                    is_primary_key: false,
                    default_value: None,
                    is_auto_generated: false,
                    origin: None,
                    is_generated: false,
                    on_update_expr: None,
                    enum_values: Vec::new(),
                },
                writable: true,
            }],
            source_only_columns: vec![],
            target_only_columns: vec![],
            entries: vec![RowDiffEntry {
                status: DiffStatus::OnlySource,
                key_display: "1".into(),
                source_values: vec![Value::Text("x".repeat(26))],
                target_values: vec![],
                changed_col_indices: vec![],
                checked: true,
            }],
            source_rows_read: 1,
            target_rows_read: 0,
            source_truncated: false,
            target_truncated: false,
            duplicate_source_keys: 0,
            duplicate_target_keys: 0,
        };
        let order = vec![0];
        let m13 = GridDensity::Standard.metrics(13.0, 1.0);
        let m18 = GridDensity::Standard.metrics(18.0, 1.0);
        let m13_scaled = GridDensity::Standard.metrics(13.0, 1.3);

        let w13 = compute_rows_col_widths(&diff, &order, m13);
        let w18 = compute_rows_col_widths(&diff, &order, m18);
        let w13_scaled = compute_rows_col_widths(&diff, &order, m13_scaled);

        assert_eq!(w13[0], px(38.0));
        assert_eq!(w13[1], px(36.0));
        assert!(f32::from(w13_scaled[0]) > f32::from(w13[0]));
        assert!(f32::from(w13_scaled[1]) > f32::from(w13[1]));
        assert!(
            f32::from(w18[2]) > f32::from(w13[2]),
            "expected 18px mono width {:?} > 13px {:?}",
            w18[2],
            w13[2]
        );
    }

    #[test]
    fn mssql_endpoint_uses_dbo_schema_and_reloads_when_schemas_empty() {
        let mut cfg = ConnectionConfig::new("ms", EngineKind::MsSql, EnvTag::Local);
        cfg.id = "ms-1".into();
        cfg.default_database = Some("app_db".into());
        let ep = endpoint_from_config(&cfg);
        assert_eq!(ep.schema.as_deref(), Some("dbo"));

        let slot = EndpointSlot {
            databases: vec!["app_db".into()],
            ..Default::default()
        };
        assert!(needs_endpoint_meta_reload(&slot, &ep));
        assert_eq!(
            resolve_schema_selection(
                &["audit".into(), "dbo".into()],
                None,
                EngineKind::MsSql.spec().default_schema,
            ),
            Some("dbo".into())
        );
    }
}
