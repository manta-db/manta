//! Standalone `DocumentView` GPUI entity for `DataModel::Document` collections.
//!
//! Hosts 4 sub-tabs (`Documents`, `Indexes`, `Schema`, `Aggregations`), filter/projection/sort
//! bar with saved filters (`TablePrefsHandle`), `Table | Tree | JSON` view modes, staged
//! field-level `$set`/`$unset` mutations, `CellInspector` right-dock sync, and `ExportController`.

use manta_app::i18n::tr;
use manta_app::trf;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Instant;

use gpui_kit::assets::IconName;
use gpui_kit::base::FocusTrapElement as _;
use gpui_kit::component::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_kit::component::Sizable as _;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use manta_app::document::bson_view::{
    BsonDisplayKind, canonical_to_relaxed, format_bson_badge,
};
use manta_app::document::indexes::{IndexKeyDir, build_create_index_mql, build_drop_index_mql};
use manta_app::document::schema::analyze_documents;
use manta_app::document::table::{
    DocCellState, FlattenedDocumentPage, StagedDocumentChanges, flatten_document_page,
};
use manta_app::document::{DocumentSubTab, DocumentViewMode, format_mql_collection_ref};
use manta_app::export::dialog::ExportOrigin;
use manta_app::history::{NewRun, Outcome, Source};
use manta_app::state::now_ms;
use manta_app::table_prefs::{
    SavedFilter, SavedFilterBody, TablePrefsHandle, table_prefs_key,
};
use manta_app::ui::button::{ButtonSize, MantaButton};
use manta_app::ui::chrome::{
    CornerExt as _, ModalKind, TypeStyleExt as _, empty_state, modal_shell, modal_spec,
    pane_footer_frame, prod_safety_strip, section_tab_item, segmented_switch, sub_strip_frame,
    ui_rem,
};
use manta_app::ui::components::{
    InputSize, MantaInputExt as _, danger_button, ghost_button, icon_button, pill, primary_button,
};
use manta_app::ui::shortcuts::CloseOverlay;
use manta_app::ui::theme_runtime::{
    current_ui_prefs, mono_font, mono_font_size, palette, ui_scale_factor, with_alpha,
};
use manta_app::ui::tokens::{GridMetrics, Palette, TypeRole};
use manta_core::classifier::mql_relax::normalize_relaxed_mql_json;
use manta_core::connection::{AccessMode, ConnectionConfig, EngineKind, EnvTag, WorktreeKey};
use manta_core::driver::{
    DriverProvider as _, ObjectSchema, PageRequest, QueryResult, SortDirection, SortSpec, Value,
};
use manta_drivers::manager::ConnectionManager;
use serde_json::Value as JsonValue;
use tokio::runtime::Handle;
use tokio::task::AbortHandle;

use crate::Services;
use crate::run_history::RunHistory;
use crate::views::HoistedModalChanged;
use crate::views::cell_inspector::{
    CellInspector, CellInspectorEvent, FieldState, InspectorSnapshot, InspectorTarget,
    ReferencingSnapshot,
};
use crate::views::data_grid::{
    self, BodyCellOptions, GridFrameState, PinnedGridZone, RowNumberGutter, WheelGlide,
};
use crate::views::document_agg::{AggSubTabState, render_agg_tab};
use crate::views::document_indexes::{IndexesSubTabState, render_indexes_tab};
use crate::views::document_schema::{SchemaSubTabState, render_schema_tab};
use crate::views::document_tree::{
    TreeAddFieldState, TreeEditState, bson_kind_color, editable_bson_leaf_text, next_bson_kind,
    parse_tree_leaf_value, render_bson_badge, render_document_tree_view,
};
use crate::views::export_controller::{ExportController, ExportSource};
use crate::views::export_dialog::ExportDialog;
use crate::views::tabular_grid::{RequestCompactDensity, RequestInspectorToggle};

const DEFAULT_PAGE_LIMIT: usize = 50;
const DEFAULT_COL_CAP: usize = 24;
const PREVIEW_DOC_CAP: usize = 20;

/// Events emitted by [`DocumentView`] to [`crate::panes::Shell`].
pub enum DocumentViewEvent {
    OpenInQuery(String),
    OpenExplain(String),
    CollectionSchemaChanged,
    OpenImportData(String),
    SampledFields(String, Vec<String>),
}

/// Standalone Document collection workspace tab (`TabKind::Document`).
pub struct DocumentView {
    key: WorktreeKey,
    connection_name: String,
    engine: EngineKind,
    access: AccessMode,
    env_tag: EnvTag,
    object: String,
    runtime: Handle,
    manager: Arc<ConnectionManager>,
    table_prefs: TablePrefsHandle,
    history: Entity<RunHistory>,
    focus: FocusHandle,

    // Navigation
    sub_tab: DocumentSubTab,
    view_mode: DocumentViewMode,
    relaxed_json: bool,

    // Documents sub-tab query inputs & pagination
    filter_input: Entity<InputState>,
    projection_input: Entity<InputState>,
    sort_input: Entity<InputState>,
    skip_input: Entity<InputState>,
    limit_input: Entity<InputState>,
    options_open: bool,
    saved_filters_open: bool,
    save_filter_name_input: Entity<InputState>,
    saved_filters: Vec<SavedFilter>,
    active_filter: Option<String>,
    active_projection: Option<String>,
    active_sort: Vec<SortSpec>,
    page_offset: u64,
    page_limit: usize,

    // Loaded page & flattened representation
    loading: bool,
    error: Option<String>,
    status: Option<(String, bool)>,
    raw_result: Option<QueryResult>,
    page: Option<FlattenedDocumentPage>,
    schema_cache: Option<ObjectSchema>,
    total_count: Option<u64>,
    execution_time_ms: Option<u64>,
    fetch_generation: u64,
    fetch_abort: Option<AbortHandle>,

    // Selection & staged edits
    selected_row: Option<usize>,
    selected_col: usize,
    staged: StagedDocumentChanges,
    confirm_delete_commit: bool,
    committing: bool,
    commit_abort: Option<AbortHandle>,

    // Table Mode grid handles
    list_scroll: UniformListScrollHandle,
    pinned_scroll: UniformListScrollHandle,
    h_scroll: ScrollHandle,
    wheel: WheelGlide,

    // Tree Mode UI state
    tree_collapsed_cards: HashSet<usize>,
    tree_collapsed_nodes: HashSet<String>,
    tree_edit: Option<TreeEditState>,
    tree_add_field: Option<TreeAddFieldState>,

    // JSON Mode editor state
    json_doc_input: Entity<TextareaState>,
    json_doc_synced_row: Option<usize>,
    json_doc_error: Option<String>,

    // Insert / Duplicate modal
    insert_modal_open: bool,
    insert_modal_title: String,
    insert_modal_input: Entity<TextareaState>,
    insert_modal_error: Option<String>,
    insert_modal_focus: FocusHandle,

    // Inspector & Export
    inspector: Entity<CellInspector>,
    inspector_open: bool,
    inspector_dirty: bool,
    export: ExportController<Self>,

    // Sub-tab states
    indexes_state: IndexesSubTabState,
    indexes_abort: Option<AbortHandle>,
    schema_state: SchemaSubTabState,
    schema_abort: Option<AbortHandle>,
    agg_state: AggSubTabState,
    agg_abort: Option<AbortHandle>,

    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<DocumentViewEvent> for DocumentView {}
impl EventEmitter<RequestInspectorToggle> for DocumentView {}
impl EventEmitter<RequestCompactDensity> for DocumentView {}
impl EventEmitter<HoistedModalChanged> for DocumentView {}

impl Focusable for DocumentView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Drop for DocumentView {
    fn drop(&mut self) {
        if let Some(h) = self.fetch_abort.take() {
            h.abort();
        }
        if let Some(h) = self.commit_abort.take() {
            h.abort();
        }
        if let Some(h) = self.indexes_abort.take() {
            h.abort();
        }
        if let Some(h) = self.schema_abort.take() {
            h.abort();
        }
        if let Some(h) = self.agg_abort.take() {
            h.abort();
        }
    }
}

impl DocumentView {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        key: WorktreeKey,
        connection: &ConnectionConfig,
        object: String,
        initial_filter: Option<String>,
        history: Entity<RunHistory>,
        services: &Services,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let initial_filter_text = initial_filter.clone().unwrap_or_default();
        let filter_input = cx.new(|cx| {
            let mut s = InputState::new(window, cx)
                .placeholder(r#"Filter JSON, e.g. { "status": "active" }"#);
            if !initial_filter_text.is_empty() {
                s = s.default_value(initial_filter_text.clone());
            }
            s
        });
        let projection_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(r#"Projection, e.g. { "name": 1, "email": 1 }"#)
        });
        let sort_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(r#"Sort, e.g. { "createdAt": -1 }"#)
        });
        let skip_input = cx.new(|cx| InputState::new(window, cx).placeholder("0"));
        let limit_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("50")
                .default_value(DEFAULT_PAGE_LIMIT.to_string())
        });
        let save_filter_name_input =
            cx.new(|cx| InputState::new(window, cx).placeholder(tr("Preset name")));
        let json_doc_input = cx.new(|cx| {
            TextareaState::new(window, cx).placeholder(tr("Select a document to view or edit JSON"))
        });
        let insert_modal_input = cx.new(|cx| {
            TextareaState::new(window, cx).placeholder("{\n  \"name\": \"example\"\n}")
        });

        let inspector = cx.new(|cx| CellInspector::new(window, cx));
        let mut subscriptions = Vec::new();

        for input in [
            &filter_input,
            &projection_input,
            &sort_input,
            &skip_input,
            &limit_input,
        ] {
            subscriptions.push(cx.subscribe_in(
                input,
                window,
                |this, _, event: &InputEvent, window, cx| {
                    if matches!(event, InputEvent::PressEnter { .. }) {
                        this.apply_query_bar(window, cx);
                    }
                },
            ));
        }

        subscriptions.push(cx.subscribe_in(
            &inspector,
            window,
            |this, _, event: &CellInspectorEvent, window, cx| {
                this.handle_inspector_event(event, window, cx);
            },
        ));

        let prefs_key = table_prefs_key(&key.connection_id, &key.database, &object);
        let saved_filters = services.table_prefs.get(&prefs_key).saved_filters;

        let indexes_state = IndexesSubTabState::new(window, cx);
        let agg_state = AggSubTabState::new(window, cx);

        let active_filter = initial_filter.filter(|f| !f.trim().is_empty());

        let mut view = Self {
            key,
            connection_name: connection.name.clone(),
            engine: connection.engine,
            access: connection.access_mode,
            env_tag: connection.env_tag,
            object,
            runtime: services.runtime.clone(),
            manager: services.manager.clone(),
            table_prefs: services.table_prefs.clone(),
            history,
            focus: cx.focus_handle(),
            sub_tab: DocumentSubTab::Documents,
            view_mode: DocumentViewMode::Table,
            relaxed_json: false,
            filter_input,
            projection_input,
            sort_input,
            skip_input,
            limit_input,
            options_open: false,
            saved_filters_open: false,
            save_filter_name_input,
            saved_filters,
            active_filter,
            active_projection: None,
            active_sort: Vec::new(),
            page_offset: 0,
            page_limit: DEFAULT_PAGE_LIMIT,
            loading: false,
            error: None,
            status: None,
            raw_result: None,
            page: None,
            schema_cache: None,
            total_count: None,
            execution_time_ms: None,
            fetch_generation: 0,
            fetch_abort: None,
            selected_row: None,
            selected_col: 0,
            staged: StagedDocumentChanges::new(),
            confirm_delete_commit: false,
            committing: false,
            commit_abort: None,
            list_scroll: UniformListScrollHandle::new(),
            pinned_scroll: UniformListScrollHandle::new(),
            h_scroll: ScrollHandle::new(),
            wheel: WheelGlide::default(),
            tree_collapsed_cards: HashSet::new(),
            tree_collapsed_nodes: HashSet::new(),
            tree_edit: None,
            tree_add_field: None,
            json_doc_input,
            json_doc_synced_row: None,
            json_doc_error: None,
            insert_modal_open: false,
            insert_modal_title: tr("Insert Document").into(),
            insert_modal_input,
            insert_modal_error: None,
            insert_modal_focus: cx.focus_handle(),
            inspector,
            inspector_open: false,
            inspector_dirty: true,
            export: ExportController::new(|v| &mut v.export, Self::export_source),
            indexes_state,
            indexes_abort: None,
            schema_state: SchemaSubTabState::default(),
            schema_abort: None,
            agg_state,
            agg_abort: None,
            _subscriptions: subscriptions,
        };

        view.fetch_page(cx);
        view
    }

    // -------------------------------------------------------------------------
    // Public Shell Integration Surface
    // -------------------------------------------------------------------------

    pub fn object(&self) -> &str {
        &self.object
    }

    pub fn is_read_only(&self) -> bool {
        self.access == AccessMode::ReadOnly
    }

    pub fn env_tag(&self) -> EnvTag {
        self.env_tag
    }

    pub fn page(&self) -> Option<&FlattenedDocumentPage> {
        self.page.as_ref()
    }

    pub fn selected_row(&self) -> Option<usize> {
        self.selected_row
    }

    pub fn staged(&self) -> &StagedDocumentChanges {
        &self.staged
    }

    pub fn tree_collapsed_cards(&self) -> &HashSet<usize> {
        &self.tree_collapsed_cards
    }

    pub fn tree_collapsed_nodes(&self) -> &HashSet<String> {
        &self.tree_collapsed_nodes
    }

    pub fn tree_edit(&self) -> Option<&TreeEditState> {
        self.tree_edit.as_ref()
    }

    pub fn tree_add_field(&self) -> Option<&TreeAddFieldState> {
        self.tree_add_field.as_ref()
    }

    pub fn indexes_state(&self) -> &IndexesSubTabState {
        &self.indexes_state
    }

    pub fn schema_state(&self) -> &SchemaSubTabState {
        &self.schema_state
    }

    pub fn agg_state(&self) -> &AggSubTabState {
        &self.agg_state
    }

    pub fn header_subtitle(&self) -> Option<String> {
        match self.total_count {
            Some(total) => Some(trf!("{count} docs", count = total)),
            None => self
                .page
                .as_ref()
                .map(|p| trf!("{count} docs", count = p.raw_docs.len())),
        }
    }

    pub fn set_sub_tab(
        &mut self,
        tab: DocumentSubTab,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.sub_tab = tab;
        if tab == DocumentSubTab::Indexes && !self.indexes_state.loaded && !self.indexes_state.loading
        {
            self.load_indexes(cx);
        }
        cx.notify();
    }

    pub fn rename_object(&mut self, next: String, cx: &mut Context<Self>) {
        self.object = next;
        let prefs_key = table_prefs_key(&self.key.connection_id, &self.key.database, &self.object);
        self.saved_filters = self.table_prefs.get(&prefs_key).saved_filters;
        self.indexes_state.loaded = false;
        self.fetch_page(cx);
    }

    pub fn set_connection(&mut self, connection: &ConnectionConfig, cx: &mut Context<Self>) {
        self.connection_name = connection.name.clone();
        self.access = connection.access_mode;
        self.env_tag = connection.env_tag;
        // What is staged or typed stays: only the commit is refused.
        if self.access == AccessMode::ReadOnly {
            self.confirm_delete_commit = false;
            self.indexes_state.drawer_open = false;
            self.indexes_state.dropping = None;
            self.agg_state.confirm_write_open = false;
            if self.insert_modal_open {
                self.insert_modal_open = false;
                self.insert_modal_error = None;
                cx.emit(HoistedModalChanged);
            }
        }
        self.inspector_dirty = true;
        cx.notify();
    }

    pub fn has_staged_changes(&self) -> bool {
        !self.staged.is_empty()
    }

    pub fn reload_after_truncate(&mut self, cx: &mut Context<Self>) {
        self.staged.clear();
        self.confirm_delete_commit = false;
        self.page_offset = 0;
        self.fetch_page(cx);
    }

    pub fn reload_after_import(&mut self, cx: &mut Context<Self>) {
        self.fetch_page(cx);
    }

    pub fn inspector(&self) -> &Entity<CellInspector> {
        &self.inspector
    }

    pub fn is_inspector_open(&self) -> bool {
        self.inspector_open
    }

    pub fn set_inspector_open(&mut self, open: bool, cx: &mut Context<Self>) {
        self.inspector_open = open;
        if open {
            self.inspector_dirty = true;
        }
        cx.notify();
    }

    pub fn sync_inspector_if_needed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.inspector_open || !self.inspector_dirty {
            return;
        }
        self.inspector_dirty = false;
        let snapshot = self.build_inspector_snapshot();
        self.inspector.update(cx, |insp, cx| {
            insp.set_snapshot(snapshot, window, cx);
        });
    }

    pub fn can_export(&self) -> bool {
        self.raw_result.is_some() && !self.loading && !self.export.running()
    }

    pub fn exporting(&self) -> bool {
        self.export.running()
    }

    pub fn request_export(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let src = self.export_source();
        self.export.open(src, window, cx);
    }

    pub fn export_dialog(&self) -> Option<Entity<ExportDialog>> {
        self.export.dialog()
    }

    pub fn has_insert_modal(&self) -> bool {
        self.insert_modal_open
    }

    pub fn focus_insert_modal(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.insert_modal_input
            .update(cx, |s, cx| s.focus(window, cx));
    }

    pub fn has_modal_open(&self) -> bool {
        self.insert_modal_open || self.export.dialog().is_some()
    }

    pub fn set_status(&mut self, msg: impl Into<String>, is_error: bool, cx: &mut Context<Self>) {
        self.status = Some((msg.into(), is_error));
        cx.notify();
    }

    fn projection_active(&self) -> bool {
        self.active_projection
            .as_deref()
            .is_some_and(|p| !p.trim().is_empty())
    }

    fn export_source(&self) -> Option<ExportSource> {
        let res = self.raw_result.as_ref()?;
        let subtitle = format!(
            "{} · {} ({})",
            self.object,
            self.connection_name,
            self.engine.spec().label
        );
        Some(ExportSource {
            origin: ExportOrigin::Table {
                object: self.object.clone(),
                qualified: self.object.clone(),
                filter: self.active_filter.clone(),
                sort: self.active_sort.clone(),
                total: self.total_count,
                page_rows: res.rows.len(),
                page_start: self.page_offset + 1,
                staged_edits: self.staged.change_count(),
            },
            engine: self.engine,
            subtitle,
            columns: res.columns.clone(),
            rows: res.rows.clone(),
            structure: self.schema_cache.clone(),
            manager: self.manager.clone(),
            connection_id: self.key.connection_id.clone(),
            database: self.key.database.clone(),
            runtime: self.runtime.clone(),
        })
    }

    /// Pane header right-side controls: Insert, Import, Export, Refresh, Inspector toggle.
    pub fn header_controls(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let read_only = self.is_read_only();
        let can_export = self.can_export();
        let loading = self.loading;
        let inspector_open = self.inspector_open;

        div()
            .flex()
            .items_center()
            .gap_1()
            .child(
                icon_button("doc-hdr-insert", IconName::Plus, tr("Insert Document…"))
                    .size(ButtonSize::IconSm)
                    .disabled(read_only)
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.open_insert_modal(window, cx);
                    })),
            )
            .child(
                icon_button("doc-hdr-import", IconName::Upload, tr("Import Data…"))
                    .size(ButtonSize::IconSm)
                    .disabled(read_only)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        cx.emit(DocumentViewEvent::OpenImportData(this.object.clone()));
                    })),
            )
            .child(
                icon_button("doc-hdr-export", IconName::Download, tr("Export Collection…"))
                    .size(ButtonSize::IconSm)
                    .disabled(!can_export)
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.request_export(window, cx);
                    })),
            )
            .child(
                icon_button("doc-hdr-refresh", IconName::RefreshCw, tr("Refresh"))
                    .size(ButtonSize::IconSm)
                    .disabled(loading)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.fetch_page(cx);
                    })),
            )
            .child(
                icon_button("doc-hdr-insp", IconName::PanelRight, tr("Toggle Inspector"))
                    .size(ButtonSize::IconSm)
                    .selected(inspector_open)
                    .on_click(cx.listener(|_, _: &ClickEvent, _, cx| {
                        cx.emit(RequestInspectorToggle::Toggle);
                    })),
            )
            .into_any_element()
    }

    // -------------------------------------------------------------------------
    // Documents Sub-Tab Fetching & Query Bar
    // -------------------------------------------------------------------------

    fn build_find_mql(&self) -> String {
        let coll = format_mql_collection_ref(&self.object);
        let filter = self
            .active_filter
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("{}");
        let mut mql = match self
            .active_projection
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(proj) => format!("{coll}.find({filter}, {proj})"),
            None => format!("{coll}.find({filter})"),
        };
        if !self.active_sort.is_empty() {
            let parts: Vec<String> = self
                .active_sort
                .iter()
                .map(|s| {
                    let k = serde_json::to_string(&s.column)
                        .unwrap_or_else(|_| format!("\"{}\"", s.column));
                    let dir = match s.direction {
                        SortDirection::Asc => 1,
                        SortDirection::Desc => -1,
                    };
                    format!("{k}: {dir}")
                })
                .collect();
            mql.push_str(&format!(".sort({{ {} }})", parts.join(", ")));
        }
        if self.page_offset > 0 {
            mql.push_str(&format!(".skip({})", self.page_offset));
        }
        mql.push_str(&format!(".limit({})", self.page_limit));
        mql
    }

    pub fn apply_query_bar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.staged.is_empty() {
            self.set_status(
                tr("Commit or discard staged changes before changing filter, projection, sort, or page."),
                true,
                cx,
            );
            return;
        }
        let filter_raw = self.filter_input.read(cx).value().trim().to_string();
        let proj_raw = self.projection_input.read(cx).value().trim().to_string();
        let sort_raw = self.sort_input.read(cx).value().trim().to_string();
        let skip_raw = self.skip_input.read(cx).value().trim().to_string();
        let limit_raw = self.limit_input.read(cx).value().trim().to_string();

        // Parse sort JSON if provided
        let parsed_sort = if sort_raw.is_empty() {
            Vec::new()
        } else {
            match parse_sort_json(&sort_raw) {
                Ok(specs) => specs,
                Err(err) => {
                    self.error = Some(trf!("Invalid Sort specification: {err}", err = err));
                    cx.notify();
                    return;
                }
            }
        };

        let parsed_skip = if skip_raw.is_empty() {
            0
        } else {
            match skip_raw.parse::<u64>() {
                Ok(n) => n,
                Err(_) => {
                    self.error = Some(tr("Skip must be a non-negative integer.").into());
                    cx.notify();
                    return;
                }
            }
        };

        let parsed_limit = if limit_raw.is_empty() {
            DEFAULT_PAGE_LIMIT
        } else {
            match limit_raw.parse::<usize>() {
                Ok(n) if n > 0 => n.min(1000),
                _ => {
                    self.error = Some(tr("Limit must be between 1 and 1000.").into());
                    cx.notify();
                    return;
                }
            }
        };

        self.active_filter = (!filter_raw.is_empty()).then_some(filter_raw);
        self.active_projection = (!proj_raw.is_empty()).then_some(proj_raw);
        self.active_sort = parsed_sort;
        self.page_offset = parsed_skip;
        self.page_limit = parsed_limit;
        self.error = None;
        let _ = window;
        self.fetch_page(cx);
    }

    fn clear_query_bar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.staged.is_empty() {
            self.set_status(
                tr("Commit or discard staged changes before resetting filter, projection, or sort."),
                true,
                cx,
            );
            return;
        }
        self.filter_input
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.projection_input
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.sort_input
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.skip_input
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.limit_input.update(cx, |s, cx| {
            s.set_value(DEFAULT_PAGE_LIMIT.to_string(), window, cx)
        });
        self.active_filter = None;
        self.active_projection = None;
        self.active_sort.clear();
        self.page_offset = 0;
        self.page_limit = DEFAULT_PAGE_LIMIT;
        self.error = None;
        self.fetch_page(cx);
    }

    pub fn apply_schema_filter(
        &mut self,
        filter_json: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.filter_input
            .update(cx, |s, cx| s.set_value(filter_json.clone(), window, cx));
        self.active_filter = Some(filter_json);
        self.page_offset = 0;
        self.sub_tab = DocumentSubTab::Documents;
        self.fetch_page(cx);
    }

    fn fetch_page(&mut self, cx: &mut Context<Self>) {
        if let Some(h) = self.fetch_abort.take() {
            h.abort();
        }
        self.fetch_generation = self.fetch_generation.wrapping_add(1);
        let generation = self.fetch_generation;
        self.loading = true;
        self.error = None;
        self.staged.clear();
        self.confirm_delete_commit = false;
        self.tree_edit = None;
        self.tree_add_field = None;
        self.json_doc_synced_row = None;
        self.json_doc_error = None;

        let req = PageRequest {
            object: self.object.clone(),
            limit: self.page_limit,
            offset: self.page_offset,
            sort: self.active_sort.clone(),
            filter: self.active_filter.clone(),
            include_row_id: false,
            projection: self.active_projection.clone(),
            canonical_extjson: true,
        };
        let manager = self.manager.clone();
        let conn_id = self.key.connection_id.clone();
        let db = self.key.database.clone();

        let job = self.runtime.spawn(async move {
            let driver = manager.driver(&conn_id).await.map_err(|e| e.to_string())?;
            driver.fetch_page(&db, req).await.map_err(|e| e.to_string())
        });
        self.fetch_abort = Some(job.abort_handle());

        cx.spawn(async move |this, cx| {
            let res = match job.await {
                Ok(r) => r,
                Err(e) if e.is_cancelled() => return,
                Err(e) => Err(trf!("Background fetch failed: {err}", err = e)),
            };
            this.update(cx, |view, cx| {
                if view.fetch_generation != generation {
                    return;
                }
                view.fetch_abort = None;
                view.loading = false;
                match res {
                    Ok(qr) => {
                        let flattened = flatten_document_page(&qr, DEFAULT_COL_CAP);
                        view.total_count = qr.total_count;
                        view.execution_time_ms = Some(qr.execution_time_ms);
                        view.selected_row = (!flattened.raw_docs.is_empty()).then_some(0);
                        view.selected_col = 0;
                        view.page = Some(flattened);
                        view.raw_result = Some(qr);
                        view.error = None;
                        view.inspector_dirty = true;
                    }
                    Err(err) => {
                        view.error = Some(err);
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn toggle_column_sort(&mut self, col_name: String, cx: &mut Context<Self>) {
        if !self.staged.is_empty() {
            self.set_status(
                tr("Commit or discard staged changes before changing sort order."),
                true,
                cx,
            );
            return;
        }
        if let Some(pos) = self.active_sort.iter().position(|s| s.column == col_name) {
            match self.active_sort[pos].direction {
                SortDirection::Asc => self.active_sort[pos].direction = SortDirection::Desc,
                SortDirection::Desc => {
                    self.active_sort.remove(pos);
                }
            }
        } else {
            self.active_sort = vec![SortSpec {
                column: col_name,
                direction: SortDirection::Asc,
            }];
        }
        self.page_offset = 0;
        self.fetch_page(cx);
    }

    fn prev_page(&mut self, cx: &mut Context<Self>) {
        if self.page_offset == 0 || self.loading {
            return;
        }
        if !self.staged.is_empty() {
            self.set_status(
                tr("Commit or discard staged changes before changing page."),
                true,
                cx,
            );
            return;
        }
        self.page_offset = self.page_offset.saturating_sub(self.page_limit as u64);
        self.fetch_page(cx);
    }

    fn next_page(&mut self, cx: &mut Context<Self>) {
        if self.loading {
            return;
        }
        if !self.staged.is_empty() {
            self.set_status(
                tr("Commit or discard staged changes before changing page."),
                true,
                cx,
            );
            return;
        }
        let page_len = self.page.as_ref().map_or(0, |p| p.raw_docs.len());
        if page_len < self.page_limit {
            return;
        }
        self.page_offset = self.page_offset.saturating_add(self.page_limit as u64);
        self.fetch_page(cx);
    }

    // -------------------------------------------------------------------------
    // Saved Filters (`TablePrefsHandle`)
    // -------------------------------------------------------------------------

    fn save_current_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self
            .save_filter_name_input
            .read(cx)
            .value()
            .trim()
            .to_string();
        let filter_sql = self.filter_input.read(cx).value().trim().to_string();
        if name.is_empty() || filter_sql.is_empty() {
            return;
        }
        let preset = SavedFilter {
            id: uuid::Uuid::new_v4().to_string(),
            name,
            body: SavedFilterBody::RawSql { sql: filter_sql },
        };
        let prefs_key = table_prefs_key(&self.key.connection_id, &self.key.database, &self.object);
        self.table_prefs.update(&prefs_key, |prefs| {
            prefs.saved_filters.push(preset.clone());
        });
        self.saved_filters.push(preset);
        self.save_filter_name_input
            .update(cx, |s, cx| s.set_value("", window, cx));
        cx.notify();
    }

    fn delete_saved_filter(&mut self, id: &str, cx: &mut Context<Self>) {
        let prefs_key = table_prefs_key(&self.key.connection_id, &self.key.database, &self.object);
        self.table_prefs.update(&prefs_key, |prefs| {
            prefs.saved_filters.retain(|f| f.id != id);
        });
        self.saved_filters.retain(|f| f.id != id);
        cx.notify();
    }

    fn apply_saved_filter(&mut self, sql: String, window: &mut Window, cx: &mut Context<Self>) {
        self.filter_input
            .update(cx, |s, cx| s.set_value(sql.clone(), window, cx));
        self.saved_filters_open = false;
        self.active_filter = Some(sql);
        self.page_offset = 0;
        self.fetch_page(cx);
    }

    // -------------------------------------------------------------------------
    // Selection, Effective Document & Staged Mutations
    // -------------------------------------------------------------------------

    pub fn select_row_col(
        &mut self,
        row: usize,
        col: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.selected_row = Some(row);
        self.selected_col = col;
        self.inspector_dirty = true;
        if self.view_mode == DocumentViewMode::Json {
            self.sync_json_editor_to_selected(window, cx);
        }
        self.sync_inspector_if_needed(window, cx);
        cx.notify();
    }

    /// Returns the document at `row_idx` with any staged full-replace or field `$set`/`$unset`
    /// patches overlaid for live visual preview.
    pub fn effective_doc_for_row(&self, row_idx: usize) -> JsonValue {
        if let Some(replaced) = self.staged.full_replace_for(row_idx) {
            return replaced.clone();
        }
        let mut doc = self
            .page
            .as_ref()
            .and_then(|p| p.raw_docs.get(row_idx))
            .cloned()
            .unwrap_or_else(|| serde_json::json!({}));

        if let Some(patch) = self.staged.field_patch_for(row_idx) {
            for (path, val) in &patch.sets {
                apply_dot_path_set(&mut doc, path, val.clone());
            }
            for path in &patch.unsets {
                apply_dot_path_unset(&mut doc, path);
            }
        }
        doc
    }

    fn row_id(&self, row_idx: usize) -> Option<Value> {
        self.page.as_ref()?.ids.get(row_idx).cloned()
    }

    pub fn toggle_tree_card_collapsed(&mut self, row_idx: usize, cx: &mut Context<Self>) {
        if !self.tree_collapsed_cards.remove(&row_idx) {
            self.tree_collapsed_cards.insert(row_idx);
        }
        cx.notify();
    }

    pub fn toggle_tree_node_collapsed(&mut self, key: String, cx: &mut Context<Self>) {
        if !self.tree_collapsed_nodes.remove(&key) {
            self.tree_collapsed_nodes.insert(key);
        }
        cx.notify();
    }

    pub fn start_tree_edit(
        &mut self,
        row_idx: usize,
        field_path: String,
        kind: BsonDisplayKind,
        val: &JsonValue,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.is_read_only() {
            return;
        }
        let text = editable_bson_leaf_text(kind, val);
        let input = cx.new(|cx| InputState::new(window, cx).default_value(text));
        input.update(cx, |s, cx| s.focus(window, cx));
        self.tree_add_field = None;
        self.tree_edit = Some(TreeEditState {
            row_idx,
            field_path,
            kind,
            input,
            error: None,
        });
        cx.notify();
    }

    pub fn cycle_tree_edit_kind(&mut self, cx: &mut Context<Self>) {
        if let Some(edit) = self.tree_edit.as_mut() {
            edit.kind = next_bson_kind(edit.kind);
            edit.error = None;
            cx.notify();
        }
    }

    pub fn commit_tree_edit(&mut self, cx: &mut Context<Self>) {
        let Some(edit) = self.tree_edit.as_ref() else {
            return;
        };
        let row_idx = edit.row_idx;
        let field_path = edit.field_path.clone();
        let kind = edit.kind;
        let raw = edit.input.read(cx).value().to_string();

        match parse_tree_leaf_value(kind, &raw) {
            Ok(parsed) => {
                let Some(id) = self.row_id(row_idx) else {
                    return;
                };
                match self.staged.stage_field_set(row_idx, id, field_path, parsed) {
                    Ok(()) => {
                        self.tree_edit = None;
                        self.inspector_dirty = true;
                    }
                    Err(err) => {
                        if let Some(edit) = self.tree_edit.as_mut() {
                            edit.error = Some(err);
                        }
                    }
                }
            }
            Err(err) => {
                if let Some(edit) = self.tree_edit.as_mut() {
                    edit.error = Some(err);
                }
            }
        }
        cx.notify();
    }

    pub fn cancel_tree_edit(&mut self, cx: &mut Context<Self>) {
        self.tree_edit = None;
        cx.notify();
    }

    pub fn start_tree_add_field(
        &mut self,
        row_idx: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.is_read_only() {
            return;
        }
        let key_input =
            cx.new(|cx| InputState::new(window, cx).placeholder(tr("field or nested.path")));
        let value_input = cx.new(|cx| InputState::new(window, cx).placeholder(tr("value")));
        key_input.update(cx, |s, cx| s.focus(window, cx));
        self.tree_edit = None;
        self.tree_add_field = Some(TreeAddFieldState {
            row_idx,
            key_input,
            value_input,
            kind: BsonDisplayKind::String,
            error: None,
        });
        cx.notify();
    }

    pub fn cycle_tree_add_kind(&mut self, cx: &mut Context<Self>) {
        if let Some(add) = self.tree_add_field.as_mut() {
            add.kind = next_bson_kind(add.kind);
            add.error = None;
            cx.notify();
        }
    }

    pub fn commit_tree_add_field(&mut self, cx: &mut Context<Self>) {
        let Some(add) = self.tree_add_field.as_ref() else {
            return;
        };
        let row_idx = add.row_idx;
        let path = add.key_input.read(cx).value().trim().to_string();
        let raw = add.value_input.read(cx).value().to_string();
        let kind = add.kind;

        match parse_tree_leaf_value(kind, &raw) {
            Ok(parsed) => {
                let Some(id) = self.row_id(row_idx) else {
                    return;
                };
                match self.staged.stage_field_set(row_idx, id, path, parsed) {
                    Ok(()) => {
                        self.tree_add_field = None;
                        self.inspector_dirty = true;
                    }
                    Err(err) => {
                        if let Some(add) = self.tree_add_field.as_mut() {
                            add.error = Some(err);
                        }
                    }
                }
            }
            Err(err) => {
                if let Some(add) = self.tree_add_field.as_mut() {
                    add.error = Some(err);
                }
            }
        }
        cx.notify();
    }

    pub fn cancel_tree_add_field(&mut self, cx: &mut Context<Self>) {
        self.tree_add_field = None;
        cx.notify();
    }

    pub fn stage_unset_field(&mut self, row_idx: usize, path: String, cx: &mut Context<Self>) {
        if self.is_read_only() {
            return;
        }
        let Some(id) = self.row_id(row_idx) else {
            return;
        };
        match self.staged.stage_field_unset(row_idx, id, path) {
            Ok(()) => {
                self.inspector_dirty = true;
            }
            Err(err) => {
                self.set_status(err, true, cx);
                return;
            }
        }
        cx.notify();
    }

    pub fn toggle_delete_row(&mut self, row_idx: usize, cx: &mut Context<Self>) {
        if self.is_read_only() {
            return;
        }
        let Some(id) = self.row_id(row_idx) else {
            return;
        };
        self.staged.toggle_delete(row_idx, id);
        if self.staged.deletes_is_empty() {
            self.confirm_delete_commit = false;
        }
        self.inspector_dirty = true;
        cx.notify();
    }

    // -------------------------------------------------------------------------
    // JSON Mode Editor
    // -------------------------------------------------------------------------

    fn sync_json_editor_to_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(row_idx) = self.selected_row else {
            self.json_doc_synced_row = None;
            return;
        };
        let doc = self.effective_doc_for_row(row_idx);
        let displayed = if self.relaxed_json {
            canonical_to_relaxed(&doc)
        } else {
            doc
        };
        let formatted = serde_json::to_string_pretty(&displayed).unwrap_or_default();
        self.json_doc_synced_row = Some(row_idx);
        self.json_doc_error = None;
        self.json_doc_input
            .update(cx, |s, cx| s.set_value(formatted, window, cx));
    }

    fn stage_json_mode_replace(&mut self, cx: &mut Context<Self>) {
        if self.is_read_only() {
            return;
        }
        if self.relaxed_json {
            self.json_doc_error = Some(
                tr("Relaxed JSON is read-only. Switch to Canonical Extended JSON to edit safely without losing BSON types.")
                    .into(),
            );
            cx.notify();
            return;
        }
        if self.projection_active() {
            self.json_doc_error = Some(
                tr("Full-document replacement is blocked while a Projection is active. Clear the projection or edit fields in Table/Tree mode.")
                    .into(),
            );
            cx.notify();
            return;
        }
        let Some(row_idx) = self.selected_row else {
            return;
        };
        let Some(id) = self.row_id(row_idx) else {
            return;
        };
        let raw = self.json_doc_input.read(cx).value().to_string();
        let normalized = match normalize_relaxed_mql_json(raw.trim()) {
            Ok(s) => s,
            Err(err) => {
                self.json_doc_error = Some(err);
                cx.notify();
                return;
            }
        };
        let parsed: JsonValue = match serde_json::from_str(&normalized) {
            Ok(v) => v,
            Err(err) => {
                self.json_doc_error = Some(trf!("Invalid JSON: {err}", err = err));
                cx.notify();
                return;
            }
        };
        match self.staged.stage_full_replace(row_idx, id, parsed) {
            Ok(()) => {
                self.json_doc_error = None;
                self.inspector_dirty = true;
                self.set_status(tr("Staged full-document replacement"), false, cx);
            }
            Err(err) => {
                self.json_doc_error = Some(err);
                cx.notify();
            }
        }
    }

    // -------------------------------------------------------------------------
    // Insert / Duplicate Modal
    // -------------------------------------------------------------------------

    pub fn open_insert_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_read_only() {
            return;
        }
        self.insert_modal_title = trf!("Insert Document into \"{collection}\"", collection = self.object);
        self.insert_modal_error = None;
        self.insert_modal_open = true;
        self.insert_modal_input
            .update(cx, |s, cx| s.set_value("{\n  \n}", window, cx));
        self.insert_modal_input
            .update(cx, |s, cx| s.focus(window, cx));
        cx.emit(HoistedModalChanged);
        cx.notify();
    }

    pub fn open_duplicate_modal(
        &mut self,
        doc: &JsonValue,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.is_read_only() {
            return;
        }
        let mut cloned = doc.clone();
        if let Some(obj) = cloned.as_object_mut() {
            obj.remove("_id");
        }
        let pretty = serde_json::to_string_pretty(&cloned).unwrap_or_else(|_| "{}".into());
        self.insert_modal_title = trf!("Duplicate Document into \"{collection}\"", collection = self.object);
        self.insert_modal_error = None;
        self.insert_modal_open = true;
        self.insert_modal_input
            .update(cx, |s, cx| s.set_value(pretty, window, cx));
        self.insert_modal_input
            .update(cx, |s, cx| s.focus(window, cx));
        cx.emit(HoistedModalChanged);
        cx.notify();
    }

    pub fn close_insert_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.insert_modal_open = false;
        self.insert_modal_error = None;
        self.focus.focus(window, cx);
        cx.emit(HoistedModalChanged);
        cx.notify();
    }

    fn confirm_insert_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let raw = self.insert_modal_input.read(cx).value().to_string();
        let normalized = match normalize_relaxed_mql_json(raw.trim()) {
            Ok(s) => s,
            Err(err) => {
                self.insert_modal_error = Some(err);
                cx.notify();
                return;
            }
        };
        let parsed: JsonValue = match serde_json::from_str(&normalized) {
            Ok(v) => v,
            Err(err) => {
                self.insert_modal_error = Some(trf!("Invalid JSON: {err}", err = err));
                cx.notify();
                return;
            }
        };
        match self.staged.stage_insert(parsed) {
            Ok(_) => {
                self.close_insert_modal(window, cx);
                self.set_status(tr("Staged 1 document insert (commit to apply)"), false, cx);
            }
            Err(err) => {
                self.insert_modal_error = Some(err);
                cx.notify();
            }
        }
    }

    // -------------------------------------------------------------------------
    // Commit / Discard / Undo Staged Mutations (NO SQL Data Rewind)
    // -------------------------------------------------------------------------

    fn request_commit_staged(&mut self, cx: &mut Context<Self>) {
        if self.is_read_only() || self.committing || self.staged.is_empty() {
            return;
        }
        if !self.staged.deletes_is_empty() {
            self.confirm_delete_commit = true;
            cx.notify();
            return;
        }
        self.commit_staged(cx);
    }

    fn cancel_delete_commit(&mut self, cx: &mut Context<Self>) {
        self.confirm_delete_commit = false;
        cx.notify();
    }

    fn commit_staged(&mut self, cx: &mut Context<Self>) {
        if self.is_read_only() || self.committing || self.staged.is_empty() {
            return;
        }
        self.confirm_delete_commit = false;
        let mutations = match self.staged.to_mutations(self.projection_active()) {
            Ok(m) => m,
            Err(err) => {
                self.set_status(err, true, cx);
                return;
            }
        };
        if mutations.is_empty() {
            self.staged.clear();
            cx.notify();
            return;
        }

        self.committing = true;
        self.status = None;
        let manager = self.manager.clone();
        let conn_id = self.key.connection_id.clone();
        let conn_name = self.connection_name.clone();
        let db = self.key.database.clone();
        let object = self.object.clone();
        let mut_count = mutations.len();
        let at_ms = now_ms();
        let started = Instant::now();

        let job = self.runtime.spawn(async move {
            let driver = manager.driver(&conn_id).await.map_err(|e| e.to_string())?;
            driver
                .apply_mutations(&db, &object, &mutations)
                .await
                .map_err(|e| e.to_string())
        });
        if let Some(prev) = self.commit_abort.replace(job.abort_handle()) {
            prev.abort();
        }

        cx.spawn(async move |this, cx| {
            let result = match job.await {
                Ok(r) => r,
                Err(e) if e.is_cancelled() => return,
                Err(e) => Err(trf!("Commit task failed: {err}", err = e)),
            };
            this.update(cx, |view, cx| {
                view.commit_abort = None;
                view.committing = false;
                let duration_ms = started.elapsed().as_millis() as u64;
                let summary_mql = format!(
                    "{} // {mut_count} staged document mutations",
                    format_mql_collection_ref(&view.object)
                );
                let outcome = match &result {
                    Ok(affected) => Outcome::Affected(*affected),
                    Err(err) => Outcome::Error(err.clone()),
                };
                view.history.update(cx, |h, cx| {
                    h.record(
                        NewRun {
                            connection_id: view.key.connection_id.clone(),
                            connection_name: conn_name,
                            database: view.key.database.clone(),
                            source: Source::Query,
                            sql: summary_mql,
                            at_ms,
                            duration_ms,
                            outcome,
                        },
                        cx,
                    );
                });
                match result {
                    Ok(affected) => {
                        view.staged.clear();
                        view.set_status(trf!("Committed ({count} affected)", count = affected), false, cx);
                        view.fetch_page(cx);
                    }
                    Err(err) => {
                        view.set_status(trf!("Commit failed: {err}", err = err), true, cx);
                    }
                }
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    // -------------------------------------------------------------------------
    // Right-Dock `CellInspector` Integration
    // -------------------------------------------------------------------------

    fn build_inspector_snapshot(&self) -> Option<InspectorSnapshot> {
        let page = self.page.as_ref()?;
        let row_idx = self.selected_row?;
        if row_idx >= page.raw_docs.len() {
            return None;
        }
        let doc = self.effective_doc_for_row(row_idx);
        let patch = self.staged.field_patch_for(row_idx);

        let mut fields = Vec::with_capacity(page.columns.len());
        for col in &page.columns {
            let cur_val = doc
                .as_object()
                .and_then(|m| m.get(&col.name))
                .cloned()
                .map(Value::Json)
                .unwrap_or(Value::Null);
            let is_staged = patch.is_some_and(|p| {
                p.sets.contains_key(&col.name) || p.unsets.contains(&col.name)
            });
            let state = FieldState::Value(cur_val);
            let mut col_info = col.clone();
            // Present Document fields as JSON so CellInspector uses its BSON-aware Tree/Raw viewer!
            col_info.data_type = "json".to_string();
            fields.push((col_info, state, is_staged));
        }

        let active_col = self.selected_col.min(fields.len().saturating_sub(1));
        let target = if self.is_read_only() {
            InspectorTarget::ReadOnly(row_idx)
        } else {
            InspectorTarget::Loaded(row_idx)
        };

        Some(InspectorSnapshot {
            target,
            row_label: trf!("Document #{number}", number = self.page_offset as usize + row_idx + 1),
            active_col,
            engine: self.engine,
            access: self.access,
            database: self.key.database.clone(),
            schema: self.schema_cache.clone(),
            fields,
            locked_key_columns: vec!["_id".into()],
            edit_blocked: self.is_read_only().then_some(tr("Connection is read-only.")),
            insert_blocked: self.is_read_only().then_some(tr("Connection is read-only.")),
            committing: self.committing,
            deleted: self.staged.is_deleted(row_idx),
            peek_states: HashMap::new(),
            referencing: ReferencingSnapshot::Ready(Vec::new()),
        })
    }

    fn handle_inspector_event(
        &mut self,
        event: &CellInspectorEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            CellInspectorEvent::Close => cx.emit(RequestInspectorToggle::Close),
            CellInspectorEvent::FocusColumn(col) => {
                self.selected_col = *col;
                self.inspector_dirty = true;
                self.sync_inspector_if_needed(window, cx);
                cx.notify();
            }
            CellInspectorEvent::StageValue { col, value } => {
                if let Some(row_idx) = self.selected_row
                    && let Some(id) = self.row_id(row_idx)
                {
                    let json_val = match value {
                        Value::Json(v) => v.clone(),
                        Value::Null => JsonValue::Null,
                        Value::Bool(b) => JsonValue::Bool(*b),
                        Value::Int(i) => serde_json::json!({ "$numberLong": i.to_string() }),
                        Value::Float(f) => serde_json::json!({ "$numberDouble": f.to_string() }),
                        Value::Text(s) => serde_json::from_str(s)
                            .unwrap_or_else(|_| JsonValue::String(s.clone())),
                        Value::Bytes(b) => JsonValue::String(format!("<{} bytes>", b.len())),
                    };
                    if let Err(err) = self
                        .staged
                        .stage_field_set(row_idx, id, col.clone(), json_val)
                    {
                        self.set_status(err, true, cx);
                    } else {
                        self.inspector_dirty = true;
                        self.sync_inspector_if_needed(window, cx);
                        cx.notify();
                    }
                }
            }
            CellInspectorEvent::RevertCell { col } => {
                if let Some(row_idx) = self.selected_row
                    && self.staged.revert_field(row_idx, col)
                {
                    self.inspector_dirty = true;
                    self.sync_inspector_if_needed(window, cx);
                    cx.notify();
                }
            }
            CellInspectorEvent::DuplicateRow => {
                if let Some(row_idx) = self.selected_row {
                    let doc = self.effective_doc_for_row(row_idx);
                    self.open_duplicate_modal(&doc, window, cx);
                }
            }
            CellInspectorEvent::ToggleDeleteRow => {
                if let Some(row_idx) = self.selected_row {
                    self.toggle_delete_row(row_idx, cx);
                    self.sync_inspector_if_needed(window, cx);
                }
            }
            CellInspectorEvent::CommitStaged => {
                self.commit_staged(cx);
            }
            CellInspectorEvent::CopyRow(_) => {
                if let Some(row_idx) = self.selected_row {
                    let doc = self.effective_doc_for_row(row_idx);
                    if let Ok(pretty) = serde_json::to_string_pretty(&doc) {
                        cx.write_to_clipboard(ClipboardItem::new_string(pretty));
                        self.set_status(tr("Copied document JSON"), false, cx);
                    }
                }
            }
            _ => {}
        }
    }

    // -------------------------------------------------------------------------
    // Indexes Sub-Tab Operations
    // -------------------------------------------------------------------------

    pub fn load_indexes(&mut self, cx: &mut Context<Self>) {
        if let Some(h) = self.indexes_abort.take() {
            h.abort();
        }
        self.indexes_state.loading = true;
        self.indexes_state.error = None;

        let manager = self.manager.clone();
        let conn_id = self.key.connection_id.clone();
        let db = self.key.database.clone();
        let object = self.object.clone();

        let job = self.runtime.spawn(async move {
            let driver = manager.driver(&conn_id).await.map_err(|e| e.to_string())?;
            let summary = driver
                .get_schema(&db, Some(&object))
                .await
                .map_err(|e| e.to_string())?;
            Ok::<_, String>(summary.objects.into_iter().next())
        });
        self.indexes_abort = Some(job.abort_handle());

        cx.spawn(async move |this, cx| {
            let res = match job.await {
                Ok(r) => r,
                Err(e) if e.is_cancelled() => return,
                Err(e) => Err(trf!("Failed to load indexes: {err}", err = e)),
            };
            this.update(cx, |view, cx| {
                view.indexes_abort = None;
                view.indexes_state.loading = false;
                view.indexes_state.loaded = true;
                match res {
                    Ok(Some(schema)) => {
                        view.indexes_state.indexes = schema.indexes.clone();
                        view.schema_cache = Some(schema);
                    }
                    Ok(None) => {
                        view.indexes_state.indexes.clear();
                    }
                    Err(err) => {
                        view.indexes_state.error = Some(err);
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    pub fn toggle_create_index_drawer(&mut self, cx: &mut Context<Self>) {
        self.indexes_state.drawer_open = !self.indexes_state.drawer_open;
        self.indexes_state.action_error = None;
        cx.notify();
    }

    pub fn add_index_key_row(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let input =
            cx.new(|cx| InputState::new(window, cx).placeholder(tr("Field path (e.g. createdAt)")));
        let sub = cx.subscribe(&input, |_, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        });
        self.indexes_state.key_inputs.push(input);
        self.indexes_state.key_subs.push(sub);
        self.indexes_state
            .draft
            .keys
            .push((String::new(), IndexKeyDir::Asc));
        cx.notify();
    }

    pub fn remove_index_key_row(&mut self, idx: usize, cx: &mut Context<Self>) {
        if self.indexes_state.key_inputs.len() <= 1 || idx >= self.indexes_state.key_inputs.len() {
            return;
        }
        self.indexes_state.key_inputs.remove(idx);
        if idx < self.indexes_state.key_subs.len() {
            let _ = self.indexes_state.key_subs.remove(idx);
        }
        self.indexes_state.draft.keys.remove(idx);
        cx.notify();
    }

    pub fn set_index_key_dir(&mut self, idx: usize, dir: IndexKeyDir, cx: &mut Context<Self>) {
        if let Some(entry) = self.indexes_state.draft.keys.get_mut(idx) {
            entry.1 = dir;
            cx.notify();
        }
    }

    pub fn toggle_index_unique(&mut self, cx: &mut Context<Self>) {
        self.indexes_state.draft.unique = !self.indexes_state.draft.unique;
        cx.notify();
    }

    pub fn toggle_index_sparse(&mut self, cx: &mut Context<Self>) {
        self.indexes_state.draft.sparse = !self.indexes_state.draft.sparse;
        cx.notify();
    }

    pub fn submit_create_index(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_read_only() || self.indexes_state.creating {
            return;
        }
        let (draft, ttl_err) = self.indexes_state.current_draft(cx);
        if let Some(err) = ttl_err {
            self.indexes_state.action_error = Some(err);
            cx.notify();
            return;
        }
        let mql = match build_create_index_mql(&self.object, &draft) {
            Ok(s) => s,
            Err(errs) => {
                self.indexes_state.action_error = Some(errs.join(" "));
                cx.notify();
                return;
            }
        };

        self.indexes_state.creating = true;
        self.indexes_state.action_error = None;
        let manager = self.manager.clone();
        let conn_id = self.key.connection_id.clone();
        let conn_name = self.connection_name.clone();
        let db = self.key.database.clone();
        let exec_mql = mql.clone();
        let at_ms = now_ms();
        let started = Instant::now();

        let job = self.runtime.spawn(async move {
            let driver = manager.driver(&conn_id).await.map_err(|e| e.to_string())?;
            driver
                .execute_write(&db, &exec_mql)
                .await
                .map_err(|e| e.to_string())
        });

        cx.spawn_in(window, async move |this, cx| {
            let res = match job.await {
                Ok(r) => r,
                Err(e) => Err(trf!("Create index failed: {err}", err = e)),
            };
            this.update_in(cx, |view, window, cx| {
                view.indexes_state.creating = false;
                let duration_ms = started.elapsed().as_millis() as u64;
                let outcome = match &res {
                    Ok(qr) => Outcome::Affected(qr.rows_affected),
                    Err(err) => Outcome::Error(err.clone()),
                };
                view.history.update(cx, |h, cx| {
                    h.record(
                        NewRun {
                            connection_id: view.key.connection_id.clone(),
                            connection_name: conn_name,
                            database: view.key.database.clone(),
                            source: Source::Schema,
                            sql: mql,
                            at_ms,
                            duration_ms,
                            outcome,
                        },
                        cx,
                    );
                });
                match res {
                    Ok(_) => {
                        view.indexes_state.drawer_open = false;
                        view.indexes_state.reset_create_drawer(window, cx);
                        view.load_indexes(cx);
                        cx.emit(DocumentViewEvent::CollectionSchemaChanged);
                    }
                    Err(err) => {
                        view.indexes_state.action_error = Some(err);
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    pub fn prompt_drop_index(
        &mut self,
        index_name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.is_read_only() {
            return;
        }
        self.indexes_state.dropping = Some(index_name);
        self.indexes_state.action_error = None;
        self.indexes_state
            .drop_confirm_input
            .update(cx, |s, cx| s.set_value("", window, cx));
        cx.notify();
    }

    pub fn cancel_drop_index(&mut self, cx: &mut Context<Self>) {
        self.indexes_state.dropping = None;
        self.indexes_state.action_error = None;
        cx.notify();
    }

    pub fn confirm_drop_index(&mut self, index_name: String, cx: &mut Context<Self>) {
        if self.is_read_only() || self.indexes_state.drop_running {
            return;
        }
        if self.env_tag == EnvTag::Prod {
            let typed = self
                .indexes_state
                .drop_confirm_input
                .read(cx)
                .value()
                .trim()
                .to_string();
            if typed != index_name {
                return;
            }
        }
        let mql = build_drop_index_mql(&self.object, &index_name);
        self.indexes_state.drop_running = true;
        self.indexes_state.action_error = None;

        let manager = self.manager.clone();
        let conn_id = self.key.connection_id.clone();
        let conn_name = self.connection_name.clone();
        let db = self.key.database.clone();
        let exec_mql = mql.clone();
        let at_ms = now_ms();
        let started = Instant::now();

        let job = self.runtime.spawn(async move {
            let driver = manager.driver(&conn_id).await.map_err(|e| e.to_string())?;
            driver
                .execute_write(&db, &exec_mql)
                .await
                .map_err(|e| e.to_string())
        });

        cx.spawn(async move |this, cx| {
            let res = match job.await {
                Ok(r) => r,
                Err(e) => Err(trf!("Drop index failed: {err}", err = e)),
            };
            this.update(cx, |view, cx| {
                view.indexes_state.drop_running = false;
                let duration_ms = started.elapsed().as_millis() as u64;
                let outcome = match &res {
                    Ok(qr) => Outcome::Affected(qr.rows_affected),
                    Err(err) => Outcome::Error(err.clone()),
                };
                view.history.update(cx, |h, cx| {
                    h.record(
                        NewRun {
                            connection_id: view.key.connection_id.clone(),
                            connection_name: conn_name,
                            database: view.key.database.clone(),
                            source: Source::Schema,
                            sql: mql,
                            at_ms,
                            duration_ms,
                            outcome,
                        },
                        cx,
                    );
                });
                match res {
                    Ok(_) => {
                        view.indexes_state.dropping = None;
                        view.load_indexes(cx);
                        cx.emit(DocumentViewEvent::CollectionSchemaChanged);
                    }
                    Err(err) => {
                        view.indexes_state.action_error = Some(err);
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    // -------------------------------------------------------------------------
    // Schema Sampling Sub-Tab Operations
    // -------------------------------------------------------------------------

    pub fn set_schema_sample_size(&mut self, size: usize, cx: &mut Context<Self>) {
        self.schema_state.sample_size = size;
        cx.notify();
    }

    pub fn run_schema_sample(&mut self, cx: &mut Context<Self>) {
        if let Some(h) = self.schema_abort.take() {
            h.abort();
        }
        self.schema_state.loading = true;
        self.schema_state.error = None;

        let sample_size = self.schema_state.sample_size;
        let query = format!(
            "{}.aggregate([{{\"$sample\":{{\"size\":{sample_size}}}}}])",
            format_mql_collection_ref(&self.object)
        );
        let manager = self.manager.clone();
        let conn_id = self.key.connection_id.clone();
        let db = self.key.database.clone();

        let job = self.runtime.spawn(async move {
            let driver = manager.driver(&conn_id).await.map_err(|e| e.to_string())?;
            driver
                .execute_read(&db, &query, Some(sample_size))
                .await
                .map_err(|e| e.to_string())
        });
        self.schema_abort = Some(job.abort_handle());

        cx.spawn(async move |this, cx| {
            let res = match job.await {
                Ok(r) => r,
                Err(e) if e.is_cancelled() => return,
                Err(e) => Err(trf!("Schema sampling failed: {err}", err = e)),
            };
            this.update(cx, |view, cx| {
                view.schema_abort = None;
                view.schema_state.loading = false;
                match res {
                    Ok(qr) => {
                        let flat = flatten_document_page(&qr, 0);
                        let analysis = analyze_documents(&flat.raw_docs);
                        let field_names = analysis.field_names.clone();
                        view.schema_state.analysis = Some(analysis);
                        cx.emit(DocumentViewEvent::SampledFields(
                            view.object.clone(),
                            field_names,
                        ));
                    }
                    Err(err) => {
                        view.schema_state.error = Some(err);
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    // -------------------------------------------------------------------------
    // Aggregations Sub-Tab Operations
    // -------------------------------------------------------------------------

    fn bind_agg_stage_input(
        &mut self,
        stage_id: u64,
        body: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ta = cx.new(|cx| TextareaState::new(window, cx).default_value(body));
        let sub = cx.subscribe(&ta, move |this, input, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                let text = input.read(cx).value().to_string();
                if let Some(st) = this
                    .agg_state
                    .pipeline
                    .stages
                    .iter_mut()
                    .find(|s| s.id == stage_id)
                {
                    st.body_json = text;
                }
            }
        });
        self.agg_state.stage_inputs.insert(stage_id, ta);
        self.agg_state.stage_subs.insert(stage_id, sub);
    }

    pub fn toggle_agg_template_picker(&mut self, cx: &mut Context<Self>) {
        self.agg_state.template_picker_open = !self.agg_state.template_picker_open;
        cx.notify();
    }

    pub fn add_agg_stage(
        &mut self,
        operator: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id = self.agg_state.pipeline.add_stage(operator);
        let body = self
            .agg_state
            .pipeline
            .stages
            .last()
            .map(|s| s.body_json.clone())
            .unwrap_or_else(|| "{}".into());
        self.bind_agg_stage_input(id, body, window, cx);
        self.agg_state.template_picker_open = false;
        cx.notify();
    }

    pub fn duplicate_agg_stage(
        &mut self,
        idx: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(new_id) = self.agg_state.pipeline.duplicate_stage(idx)
            && let Some(st) = self.agg_state.pipeline.stages.get(idx + 1)
        {
            let body = st.body_json.clone();
            self.bind_agg_stage_input(new_id, body, window, cx);
            cx.notify();
        }
    }

    pub fn remove_agg_stage(&mut self, idx: usize, cx: &mut Context<Self>) {
        if let Some(removed) = self.agg_state.pipeline.remove_stage(idx) {
            self.agg_state.stage_inputs.remove(&removed.id);
            self.agg_state.stage_subs.remove(&removed.id);
            cx.notify();
        }
    }

    pub fn move_agg_stage(&mut self, from: usize, to: usize, cx: &mut Context<Self>) {
        if self.agg_state.pipeline.move_stage(from, to) {
            cx.notify();
        }
    }

    pub fn toggle_agg_stage(&mut self, idx: usize, cx: &mut Context<Self>) {
        self.agg_state.pipeline.toggle_stage(idx);
        cx.notify();
    }

    pub fn toggle_agg_import(&mut self, cx: &mut Context<Self>) {
        self.agg_state.import_open = !self.agg_state.import_open;
        self.agg_state.import_error = None;
        cx.notify();
    }

    pub fn apply_agg_import(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let raw = self.agg_state.import_input.read(cx).value().to_string();
        match self.agg_state.pipeline.import_json(&raw) {
            Ok(_) => {
                self.agg_state.stage_inputs.clear();
                self.agg_state.stage_subs.clear();
                let stages: Vec<(u64, String)> = self
                    .agg_state
                    .pipeline
                    .stages
                    .iter()
                    .map(|s| (s.id, s.body_json.clone()))
                    .collect();
                for (id, body) in stages {
                    self.bind_agg_stage_input(id, body, window, cx);
                }
                self.agg_state.import_open = false;
                self.agg_state.import_error = None;
                cx.notify();
            }
            Err(err) => {
                self.agg_state.import_error = Some(err);
                cx.notify();
            }
        }
    }

    pub fn export_agg_json(&mut self, cx: &mut Context<Self>) {
        match self.agg_state.pipeline.export_json() {
            Ok(json) => {
                cx.write_to_clipboard(ClipboardItem::new_string(json));
                self.set_status(tr("Copied aggregation pipeline JSON"), false, cx);
            }
            Err(err) => {
                self.agg_state.preview_error = Some(err);
                cx.notify();
            }
        }
    }

    pub fn open_agg_in_query(&mut self, cx: &mut Context<Self>) {
        match self.agg_state.pipeline.full_pipeline_mql(&self.object) {
            Ok(mql) => cx.emit(DocumentViewEvent::OpenInQuery(mql)),
            Err(err) => {
                self.agg_state.preview_error = Some(err);
                cx.notify();
            }
        }
    }

    pub fn explain_agg_pipeline(&mut self, cx: &mut Context<Self>) {
        if self.agg_state.pipeline.has_write_stage() {
            return;
        }
        match self.agg_state.pipeline.full_pipeline_mql(&self.object) {
            Ok(mql) => cx.emit(DocumentViewEvent::OpenExplain(mql)),
            Err(err) => {
                self.agg_state.preview_error = Some(err);
                cx.notify();
            }
        }
    }

    pub fn preview_agg_stage(&mut self, idx: usize, cx: &mut Context<Self>) {
        if let Some(h) = self.agg_abort.take() {
            h.abort();
        }
        let preview_json = match self
            .agg_state
            .pipeline
            .preview_pipeline_up_to(idx, PREVIEW_DOC_CAP)
        {
            Ok(Some(json)) => json,
            Ok(None) => {
                self.agg_state.preview_stage_idx = Some(idx);
                self.agg_state.preview_is_full_run = false;
                self.agg_state.preview_result = None;
                self.agg_state.preview_error = Some(
                    tr("Preview skipped: no enabled read-only stages precede this stage ($out / $merge are never executed during preview).")
                        .into(),
                );
                cx.notify();
                return;
            }
            Err(err) => {
                self.agg_state.preview_error = Some(err);
                cx.notify();
                return;
            }
        };

        let mql = format!(
            "{}.aggregate({preview_json})",
            format_mql_collection_ref(&self.object)
        );
        self.agg_state.preview_stage_idx = Some(idx);
        self.agg_state.preview_is_full_run = false;
        self.agg_state.preview_loading = true;
        self.agg_state.preview_error = None;

        let manager = self.manager.clone();
        let conn_id = self.key.connection_id.clone();
        let db = self.key.database.clone();

        let job = self.runtime.spawn(async move {
            let driver = manager.driver(&conn_id).await.map_err(|e| e.to_string())?;
            driver
                .execute_read(&db, &mql, Some(PREVIEW_DOC_CAP))
                .await
                .map_err(|e| e.to_string())
        });
        self.agg_abort = Some(job.abort_handle());

        cx.spawn(async move |this, cx| {
            let res = match job.await {
                Ok(r) => r,
                Err(e) if e.is_cancelled() => return,
                Err(e) => Err(trf!("Stage preview failed: {err}", err = e)),
            };
            this.update(cx, |view, cx| {
                view.agg_abort = None;
                view.agg_state.preview_loading = false;
                match res {
                    Ok(qr) => view.agg_state.preview_result = Some(qr),
                    Err(err) => view.agg_state.preview_error = Some(err),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    pub fn request_run_full_agg_pipeline(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let is_write = self.agg_state.pipeline.has_write_stage();
        if is_write && self.is_read_only() {
            self.agg_state.preview_error = Some(
                tr("Connection is read-only: pipelines with $out or $merge cannot run.").into(),
            );
            cx.notify();
            return;
        }
        if is_write && self.env_tag == EnvTag::Prod {
            self.agg_state.confirm_write_open = true;
            self.agg_state.preview_error = None;
            self.agg_state
                .write_confirm_input
                .update(cx, |s, cx| {
                    s.set_value("", window, cx);
                    s.focus(window, cx);
                });
            cx.notify();
            return;
        }
        self.run_full_agg_pipeline(cx);
    }

    pub fn cancel_agg_write_confirm(&mut self, cx: &mut Context<Self>) {
        self.agg_state.confirm_write_open = false;
        cx.notify();
    }

    pub fn confirm_agg_write_pipeline(&mut self, cx: &mut Context<Self>) {
        if self.is_read_only() || self.agg_state.preview_loading {
            return;
        }
        let typed = self
            .agg_state
            .write_confirm_input
            .read(cx)
            .value()
            .trim()
            .to_string();
        if typed != self.object {
            return;
        }
        self.agg_state.confirm_write_open = false;
        self.run_full_agg_pipeline(cx);
    }

    pub fn run_full_agg_pipeline(&mut self, cx: &mut Context<Self>) {
        if let Some(h) = self.agg_abort.take() {
            h.abort();
        }
        let is_write = self.agg_state.pipeline.has_write_stage();
        if is_write && self.is_read_only() {
            self.agg_state.preview_error = Some(
                tr("Connection is read-only: pipelines with $out or $merge cannot run.").into(),
            );
            cx.notify();
            return;
        }
        let mql = match self.agg_state.pipeline.full_pipeline_mql(&self.object) {
            Ok(s) => s,
            Err(err) => {
                self.agg_state.preview_error = Some(err);
                cx.notify();
                return;
            }
        };

        self.agg_state.preview_is_full_run = true;
        self.agg_state.preview_loading = true;
        self.agg_state.preview_error = None;

        let manager = self.manager.clone();
        let conn_id = self.key.connection_id.clone();
        let conn_name = self.connection_name.clone();
        let db = self.key.database.clone();
        let exec_mql = mql.clone();
        let at_ms = now_ms();
        let started = Instant::now();

        let job = self.runtime.spawn(async move {
            let driver = manager.driver(&conn_id).await.map_err(|e| e.to_string())?;
            if is_write {
                driver
                    .execute_write(&db, &exec_mql)
                    .await
                    .map_err(|e| e.to_string())
            } else {
                driver
                    .execute_read(&db, &exec_mql, Some(100))
                    .await
                    .map_err(|e| e.to_string())
            }
        });
        self.agg_abort = Some(job.abort_handle());

        cx.spawn(async move |this, cx| {
            let res = match job.await {
                Ok(r) => r,
                Err(e) if e.is_cancelled() => return,
                Err(e) => Err(trf!("Pipeline failed: {err}", err = e)),
            };
            this.update(cx, |view, cx| {
                view.agg_abort = None;
                view.agg_state.preview_loading = false;
                let duration_ms = started.elapsed().as_millis() as u64;
                let outcome = match &res {
                    Ok(qr) if is_write => Outcome::Affected(qr.rows_affected),
                    Ok(qr) => Outcome::Rows(qr.rows.len() as u64),
                    Err(err) => Outcome::Error(err.clone()),
                };
                view.history.update(cx, |h, cx| {
                    h.record(
                        NewRun {
                            connection_id: view.key.connection_id.clone(),
                            connection_name: conn_name,
                            database: view.key.database.clone(),
                            source: Source::Query,
                            sql: mql,
                            at_ms,
                            duration_ms,
                            outcome,
                        },
                        cx,
                    );
                });
                match res {
                    Ok(qr) => {
                        view.agg_state.preview_result = Some(qr);
                        if is_write {
                            cx.emit(DocumentViewEvent::CollectionSchemaChanged);
                        }
                    }
                    Err(err) => view.agg_state.preview_error = Some(err),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    pub fn toggle_agg_preview_collapsed(&mut self, key: String, cx: &mut Context<Self>) {
        if !self.agg_state.preview_collapsed.remove(&key) {
            self.agg_state.preview_collapsed.insert(key);
        }
        cx.notify();
    }

    // -------------------------------------------------------------------------
    // Rendering
    // -------------------------------------------------------------------------

    fn render_sub_tab_strip(&self, p: &Palette, cx: &mut Context<Self>) -> Div {
        let doc_count = self.total_count.map(|n| n as usize);
        let idx_count = self
            .indexes_state
            .loaded
            .then_some(self.indexes_state.indexes.len());
        let stage_count = (!self.agg_state.pipeline.stages.is_empty())
            .then_some(self.agg_state.pipeline.stages.len());

        let mode_switch = (self.sub_tab == DocumentSubTab::Documents).then(|| {
            segmented_switch(
                p,
                [
                    (DocumentViewMode::Table, tr("Table")),
                    (DocumentViewMode::Tree, tr("Tree")),
                    (DocumentViewMode::Json, "JSON"),
                ]
                .into_iter()
                .map(|(mode, label)| {
                    MantaButton::new(("doc-mode", mode as usize))
                        .label(label)
                        .ghost()
                        .selected(self.view_mode == mode)
                        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                            this.view_mode = mode;
                            if mode == DocumentViewMode::Json {
                                this.sync_json_editor_to_selected(window, cx);
                            }
                            cx.notify();
                        }))
                }),
            )
        });

        sub_strip_frame(p)
            .w_full()
            .min_w_0()
            .child(
                section_tab_item(
                    "doc-sub-documents",
                    tr("Documents"),
                    doc_count,
                    false,
                    self.sub_tab == DocumentSubTab::Documents,
                    false,
                    p,
                )
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                    this.set_sub_tab(DocumentSubTab::Documents, window, cx);
                })),
            )
            .child(
                section_tab_item(
                    "doc-sub-indexes",
                    tr("Indexes"),
                    idx_count,
                    false,
                    self.sub_tab == DocumentSubTab::Indexes,
                    false,
                    p,
                )
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                    this.set_sub_tab(DocumentSubTab::Indexes, window, cx);
                })),
            )
            .child(
                section_tab_item(
                    "doc-sub-schema",
                    tr("Schema"),
                    None,
                    self.schema_state.analysis.is_some(),
                    self.sub_tab == DocumentSubTab::Schema,
                    false,
                    p,
                )
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                    this.set_sub_tab(DocumentSubTab::Schema, window, cx);
                })),
            )
            .child(
                section_tab_item(
                    "doc-sub-agg",
                    tr("Aggregations"),
                    stage_count,
                    false,
                    self.sub_tab == DocumentSubTab::Aggregations,
                    false,
                    p,
                )
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                    this.set_sub_tab(DocumentSubTab::Aggregations, window, cx);
                })),
            )
            .child(div().flex_1().min_w_0())
            .children(mode_switch)
    }

    fn render_query_bar(&self, p: &Palette, cx: &mut Context<Self>) -> Div {
        let mono = mono_font(cx);
        let has_options = self.projection_active()
            || !self.active_sort.is_empty()
            || self.page_offset > 0
            || self.page_limit != DEFAULT_PAGE_LIMIT;
        let has_any_filter = self.active_filter.is_some() || has_options;

        let main_row = div()
            .px_3()
            .py_1p5()
            .border_b_1()
            .border_color(rgb(p.border))
            .bg(rgb(p.sidebar))
            .flex()
            .items_center()
            .gap_1p5()
            .child(
                div()
                    .type_role(TypeRole::Micro)
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(p.muted))
                    .child(tr("Filter")),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .font_family(mono.clone())
                    .child(Input::new(&self.filter_input).manta_input(InputSize::Regular)),
            )
            .child(
                primary_button("doc-filter-apply", tr("Find"), Some(IconName::Play))
                    .disabled(self.loading)
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.apply_query_bar(window, cx);
                    })),
            )
            .when(has_any_filter, |d| {
                d.child(
                    ghost_button("doc-filter-clear", tr("Reset"), Some(IconName::X)).on_click(
                        cx.listener(|this, _: &ClickEvent, window, cx| {
                            this.clear_query_bar(window, cx);
                        }),
                    ),
                )
            })
            .child(
                ghost_button("doc-opts-toggle", tr("Options"), Some(IconName::Funnel))
                    .selected(self.options_open || has_options)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.options_open = !this.options_open;
                        cx.notify();
                    })),
            )
            .child(
                ghost_button(
                    "doc-saved-filters-toggle",
                    trf!("Saved ({count})", count = self.saved_filters.len()),
                    Some(IconName::Pin),
                )
                .selected(self.saved_filters_open)
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    this.saved_filters_open = !this.saved_filters_open;
                    cx.notify();
                })),
            )
            .child(
                icon_button("doc-open-query", IconName::SquareCode, tr("Open in Query Editor"))
                    .size(ButtonSize::IconSm)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        let mql = this.build_find_mql();
                        cx.emit(DocumentViewEvent::OpenInQuery(mql));
                    })),
            )
            .child(
                icon_button("doc-open-explain", IconName::Search, tr("Explain Find Query"))
                    .size(ButtonSize::IconSm)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        let mql = this.build_find_mql();
                        cx.emit(DocumentViewEvent::OpenExplain(mql));
                    })),
            );

        let options_drawer = self.options_open.then(|| {
            div()
                .px_3()
                .py_2()
                .border_b_1()
                .border_color(rgb(p.border))
                .bg(rgb(p.bg))
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .flex_1()
                        .min_w(ui_rem(200.))
                        .flex()
                        .items_center()
                        .gap_1p5()
                        .child(
                            div()
                                .type_role(TypeRole::Micro)
                                .text_color(rgb(p.muted))
                                .child(tr("Project")),
                        )
                        .child(
                            div().flex_1().min_w_0().font_family(mono.clone()).child(
                                Input::new(&self.projection_input)
                                    .manta_input(InputSize::Regular),
                            ),
                        ),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(ui_rem(180.))
                        .flex()
                        .items_center()
                        .gap_1p5()
                        .child(
                            div()
                                .type_role(TypeRole::Micro)
                                .text_color(rgb(p.muted))
                                .child(tr("Sort")),
                        )
                        .child(
                            div().flex_1().min_w_0().font_family(mono.clone()).child(
                                Input::new(&self.sort_input).manta_input(InputSize::Regular),
                            ),
                        ),
                )
                .child(
                    div()
                        .w(ui_rem(110.))
                        .flex()
                        .items_center()
                        .gap_1()
                        .child(
                            div()
                                .type_role(TypeRole::Micro)
                                .text_color(rgb(p.muted))
                                .child(tr("Skip")),
                        )
                        .child(
                            div().flex_1().min_w_0().font_family(mono.clone()).child(
                                Input::new(&self.skip_input).manta_input(InputSize::Regular),
                            ),
                        ),
                )
                .child(
                    div()
                        .w(ui_rem(110.))
                        .flex()
                        .items_center()
                        .gap_1()
                        .child(
                            div()
                                .type_role(TypeRole::Micro)
                                .text_color(rgb(p.muted))
                                .child(tr("Limit")),
                        )
                        .child(
                            div().flex_1().min_w_0().font_family(mono.clone()).child(
                                Input::new(&self.limit_input).manta_input(InputSize::Regular),
                            ),
                        ),
                )
        });

        let saved_drawer = self.saved_filters_open.then(|| {
            div()
                .px_3()
                .py_2()
                .border_b_1()
                .border_color(rgb(p.border))
                .bg(rgb(p.bg))
                .flex()
                .flex_col()
                .gap_1p5()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1p5()
                        .child(
                            div().w(ui_rem(220.)).child(
                                Input::new(&self.save_filter_name_input)
                                    .manta_input(InputSize::Regular),
                            ),
                        )
                        .child(
                            ghost_button("doc-save-filter-btn", tr("Save Current Filter"), Some(IconName::Plus))
                                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                    this.save_current_filter(window, cx);
                                })),
                        ),
                )
                .when(!self.saved_filters.is_empty(), |d| {
                    d.child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_1()
                            .children(self.saved_filters.iter().enumerate().map(|(i, sf)| {
                                let sql = match &sf.body {
                                    SavedFilterBody::RawSql { sql } => sql.clone(),
                                    SavedFilterBody::Visual { .. } => "{}".to_string(),
                                };
                                let del_id = sf.id.clone();
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_0p5()
                                    .px_1p5()
                                    .py_0p5()
                                    .corner_sm()
                                    .border_1()
                                    .border_color(rgb(p.border))
                                    .bg(rgb(p.sidebar))
                                    .child(
                                        ghost_button(("doc-sf-apply", i), sf.name.clone(), None)
                                            .on_click(cx.listener(
                                                move |this, _: &ClickEvent, window, cx| {
                                                    this.apply_saved_filter(sql.clone(), window, cx);
                                                },
                                            )),
                                    )
                                    .child(
                                        icon_button(
                                            ("doc-sf-del", i),
                                            IconName::X,
                                            tr("Delete saved filter"),
                                        )
                                        .size(ButtonSize::IconSm)
                                        .on_click(cx.listener(
                                            move |this, _: &ClickEvent, _, cx| {
                                                this.delete_saved_filter(&del_id, cx);
                                            },
                                        )),
                                    )
                            })),
                    )
                })
        });

        div()
            .flex_none()
            .flex()
            .flex_col()
            .child(main_row)
            .children(options_drawer)
            .children(saved_drawer)
    }

    fn render_documents_table_mode(&self, cx: &mut Context<Self>) -> AnyElement {
        let p = palette(cx);
        let Some(page) = self.page.as_ref() else {
            return if self.loading {
                empty_state(&p, tr("Loading documents…")).into_any_element()
            } else {
                empty_state(&p, tr("No documents loaded")).into_any_element()
            };
        };
        if page.raw_docs.is_empty() {
            return empty_state(&p, tr("No matching documents")).into_any_element();
        }

        let metrics: GridMetrics = current_ui_prefs(cx)
            .grid_density
            .metrics(mono_font_size(cx), ui_scale_factor(cx));
        let mono = mono_font(cx);

        let col_widths: Vec<Pixels> = page
            .columns
            .iter()
            .map(|c| {
                let chars = c.name.chars().count().max(12).min(28);
                px((chars as f32 * metrics.char_px + 48.0).clamp(110.0, 260.0))
            })
            .collect();

        let has_pinned_id = page.columns.first().is_some_and(|c| c.name == "_id");
        let pinned_count = usize::from(has_pinned_id);
        let scroll_cols: Vec<usize> = (pinned_count..page.columns.len()).collect();

        let sort_icon_for = |name: &str| {
            self.active_sort.iter().position(|s| s.column == name).map(|pos| {
                let icon = match self.active_sort[pos].direction {
                    SortDirection::Asc => IconName::ArrowUp,
                    SortDirection::Desc => IconName::ArrowDown,
                };
                (icon, (self.active_sort.len() > 1).then_some(pos + 1))
            })
        };

        let build_header_cell = |c: usize, cx: &mut Context<Self>| {
            let col = &page.columns[c];
            let col_name = col.name.clone();
            data_grid::header_cell_with_metrics(
                &p,
                metrics,
                c,
                col_widths[c],
                col,
                col.is_primary_key,
                sort_icon_for(&col.name),
            )
            .cursor_pointer()
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                this.toggle_column_sort(col_name.clone(), cx);
            }))
        };

        let pinned_width = if has_pinned_id { col_widths[0] } else { px(0.) };
        let scroll_total_width: Pixels = scroll_cols.iter().map(|&c| col_widths[c]).fold(px(0.), |a, b| a + b);

        let pinned_header = div()
            .flex()
            .h(px(metrics.header_height))
            .when(has_pinned_id, |d| d.child(build_header_cell(0, cx)));

        let scroll_header = div()
            .flex()
            .h(px(metrics.header_height))
            .children(scroll_cols.iter().map(|&c| build_header_cell(c, cx)));

        let row_count = page.raw_docs.len();
        let col_widths_pinned = col_widths.clone();
        let col_widths_scroll = col_widths.clone();
        let scroll_cols_for_rows = scroll_cols.clone();
        let mono_p = mono.clone();
        let mono_s = mono.clone();

        let pinned_rows = uniform_list(
            "doc-grid-pinned",
            row_count,
            cx.processor(move |this, range: std::ops::Range<usize>, _window, cx| {
                let p = palette(cx);
                let mut items = Vec::with_capacity(range.len());
                for r in range {
                    items.push(this.render_table_row_slice(
                        r,
                        &[0],
                        &col_widths_pinned,
                        metrics,
                        &p,
                        mono_p.clone(),
                        cx,
                    ));
                }
                items
            }),
        );

        let scroll_rows = uniform_list(
            "doc-grid-scroll",
            row_count,
            cx.processor(move |this, range: std::ops::Range<usize>, _window, cx| {
                let p = palette(cx);
                let mut items = Vec::with_capacity(range.len());
                for r in range {
                    items.push(this.render_table_row_slice(
                        r,
                        &scroll_cols_for_rows,
                        &col_widths_scroll,
                        metrics,
                        &p,
                        mono_s.clone(),
                        cx,
                    ));
                }
                items
            }),
        );

        let pinned_zone = has_pinned_id.then_some(PinnedGridZone {
            header: pinned_header,
            rows: pinned_rows,
            list_scroll: &self.pinned_scroll,
            width: pinned_width,
        });

        let mut gutter = RowNumberGutter::simple(row_count);
        gutter.start_number = self.page_offset + 1;

        data_grid::frame_resolved(
            cx,
            scroll_header,
            scroll_rows,
            pinned_zone,
            GridFrameState {
                metrics,
                scroll_total_width,
                list_scroll: &self.list_scroll,
                h_scroll: &self.h_scroll,
                wheel: &self.wheel,
                gutter,
                body_menu: None,
                range_drag: None,
            },
        )
        .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn render_table_row_slice(
        &self,
        r: usize,
        cols: &[usize],
        col_widths: &[Pixels],
        metrics: GridMetrics,
        p: &Palette,
        mono: SharedString,
        cx: &mut Context<Self>,
    ) -> Div {
        let is_selected_row = self.selected_row == Some(r);
        let is_deleted = self.staged.is_deleted(r);
        let patch = self.staged.field_patch_for(r);
        let effective = self.effective_doc_for_row(r);
        let row_bg = if is_deleted {
            with_alpha(p.danger, 0.14)
        } else if is_selected_row {
            rgb(p.selected).into()
        } else if r % 2 == 1 {
            rgb(p.zebra).into()
        } else {
            rgb(p.bg).into()
        };

        let mut row_div = div()
            .flex()
            .items_center()
            .h(px(metrics.row_height))
            .bg(row_bg)
            .border_b_1()
            .border_color(rgb(p.grid_line));

        let Some(page) = self.page.as_ref() else {
            return row_div;
        };

        for &c in cols {
            let Some(col) = page.columns.get(c) else {
                continue;
            };
            let cell_staged = patch.is_some_and(|rp| {
                rp.sets.contains_key(&col.name) || rp.unsets.contains(&col.name)
            });
            let cell_state = match effective.as_object().and_then(|m| m.get(&col.name)) {
                Some(v) => DocCellState::Value(v.clone()),
                None => DocCellState::Missing,
            };
            let selected_cell = is_selected_row && self.selected_col == c;
            let val_for_opts = match &cell_state {
                DocCellState::Value(v) => Value::Json(v.clone()),
                DocCellState::Missing => Value::Null,
            };
            let cell_id = r * 1024 + c;
            let cell = data_grid::body_cell_with_metrics(
                p,
                cell_id,
                col_widths[c],
                &val_for_opts,
                BodyCellOptions {
                    staged: cell_staged,
                    selected_cell,
                    highlight_bg: None,
                    cell_px: metrics.cell_px,
                    in_range: false,
                },
            )
            .cursor_pointer()
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                this.select_row_col(r, c, window, cx);
            }));

            let content: AnyElement = match cell_state {
                DocCellState::Missing => div()
                    .truncate()
                    .font_family(mono.clone())
                    .text_size(px(metrics.mono_px))
                    .italic()
                    .text_color(rgb(p.muted))
                    .opacity(0.65)
                    .child("—")
                    .into_any_element(),
                DocCellState::Value(v) => {
                    let (kind, text) = format_bson_badge(&v);
                    let color = bson_kind_color(kind, p);
                    let show_badge = matches!(
                        kind,
                        BsonDisplayKind::ObjectId
                            | BsonDisplayKind::Date
                            | BsonDisplayKind::Decimal128
                            | BsonDisplayKind::Uuid
                            | BsonDisplayKind::Binary
                            | BsonDisplayKind::Object
                            | BsonDisplayKind::Array
                    );
                    div()
                        .w_full()
                        .min_w_0()
                        .flex()
                        .items_center()
                        .gap_1()
                        .when(show_badge, |d| d.child(render_bson_badge(kind, p)))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .font_family(mono.clone())
                                .text_size(px(metrics.mono_px))
                                .text_color(rgb(color))
                                .when(kind == BsonDisplayKind::Null, |d| d.italic())
                                .when(is_deleted, |d| d.line_through())
                                .child(text),
                        )
                        .into_any_element()
                }
            };

            row_div = row_div.child(cell.child(content));
        }
        row_div
    }

    fn render_documents_json_mode(&self, cx: &mut Context<Self>) -> AnyElement {
        let p = palette(cx);
        let mono = mono_font(cx);
        let mono_px = mono_font_size(cx);

        let Some(page) = self.page.as_ref() else {
            return empty_state(&p, tr("No documents loaded")).into_any_element();
        };
        if page.raw_docs.is_empty() {
            return empty_state(&p, tr("No matching documents")).into_any_element();
        }

        let read_only = self.is_read_only();
        let proj_active = self.projection_active();
        let can_replace =
            !read_only && !proj_active && !self.relaxed_json && self.selected_row.is_some();

        let format_switch = segmented_switch(
            &p,
            [(false, tr("Canonical")), (true, tr("Relaxed"))].into_iter().map(
                |(relaxed, label)| {
                    MantaButton::new(("doc-json-fmt", usize::from(relaxed)))
                        .label(label)
                        .ghost()
                        .selected(self.relaxed_json == relaxed)
                        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                            this.relaxed_json = relaxed;
                            this.sync_json_editor_to_selected(window, cx);
                            cx.notify();
                        }))
                },
            ),
        );

        let doc_list = div()
            .id("doc-json-sidebar")
            .w(ui_rem(240.))
            .flex_none()
            .h_full()
            .border_r_1()
            .border_color(rgb(p.border))
            .bg(rgb(p.sidebar))
            .overflow_y_scroll()
            .p_1p5()
            .flex()
            .flex_col()
            .gap_0p5()
            .children(page.raw_docs.iter().enumerate().map(|(i, doc)| {
                let selected = self.selected_row == Some(i);
                let deleted = self.staged.is_deleted(i);
                let edited = self.staged.full_replace_for(i).is_some()
                    || self.staged.field_patch_for(i).is_some();
                let label = doc
                    .get("_id")
                    .map(|v| format_bson_badge(v).1)
                    .unwrap_or_else(|| trf!("Document #{number}", number = i + 1));

                div()
                    .id(("doc-json-row", i))
                    .px_2()
                    .py_1()
                    .corner_sm()
                    .cursor_pointer()
                    .when(selected, |d| d.bg(rgb(p.selected)))
                    .hover(|s| s.bg(rgb(p.hover)))
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        this.select_row_col(i, 0, window, cx);
                    }))
                    .child(
                        div()
                            .type_role(TypeRole::Micro)
                            .text_color(rgb(p.muted))
                            .child(format!("#{}", self.page_offset as usize + i + 1)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_family(mono.clone())
                            .text_size(px(mono_px))
                            .text_color(rgb(if deleted {
                                p.danger
                            } else if edited {
                                p.staged
                            } else {
                                p.text
                            }))
                            .when(deleted, |d| d.line_through())
                            .child(label),
                    )
            }));

        let editor_pane = div()
            .flex_1()
            .min_w_0()
            .h_full()
            .p_3()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(format_switch)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .child(
                                ghost_button("doc-json-copy", tr("Copy JSON"), Some(IconName::Copy))
                                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                        let txt = this.json_doc_input.read(cx).value().to_string();
                                        cx.write_to_clipboard(ClipboardItem::new_string(txt));
                                        this.set_status(tr("Copied JSON"), false, cx);
                                    })),
                            )
                            .child(
                                primary_button(
                                    "doc-json-stage-replace",
                                    tr("Stage Replacement"),
                                    Some(IconName::Check),
                                )
                                .disabled(!can_replace)
                                .when(self.relaxed_json, |b| {
                                    b.tooltip(
                                        tr("Switch to Canonical Extended JSON to edit safely without losing BSON types"),
                                    )
                                })
                                .when(!self.relaxed_json && proj_active, |b| {
                                    b.tooltip(
                                        tr("Full-document replace is locked while Projection is active"),
                                    )
                                })
                                .when(!self.relaxed_json && !proj_active && read_only, |b| {
                                    b.tooltip(tr("Connection is read-only"))
                                })
                                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                    this.stage_json_mode_replace(cx);
                                })),
                            ),
                    ),
            )
            .when(self.relaxed_json && !proj_active, |d| {
                d.child(
                    div()
                        .p_2()
                        .corner_sm()
                        .bg(with_alpha(p.accent, 0.1))
                        .border_1()
                        .border_color(with_alpha(p.accent, 0.35))
                        .type_role(TypeRole::Secondary)
                        .text_color(rgb(p.text))
                        .child(
                            tr("Relaxed JSON is read-only — switch to Canonical Extended JSON to edit safely without losing BSON types."),
                        ),
                )
            })
            .when(proj_active, |d| {
                d.child(
                    div()
                        .p_2()
                        .corner_sm()
                        .bg(with_alpha(p.warning, 0.12))
                        .border_1()
                        .border_color(with_alpha(p.warning, 0.35))
                        .type_role(TypeRole::Secondary)
                        .text_color(rgb(p.warning))
                        .child(
                            tr("Projection is active: full-document JSON replacement is locked to protect omitted fields. Clear Projection or use Table / Tree mode for $set/$unset field edits."),
                        ),
                )
            })
            .when_some(self.json_doc_error.clone(), |d, err| {
                d.child(
                    div()
                        .p_2()
                        .corner_sm()
                        .bg(with_alpha(p.danger, 0.12))
                        .border_1()
                        .border_color(with_alpha(p.danger, 0.35))
                        .type_role(TypeRole::Secondary)
                        .text_color(rgb(p.danger))
                        .child(err),
                )
            })
            .child(
                div().flex_1().min_h_0().font_family(mono).child(
                    Textarea::new(&self.json_doc_input)
                        .h_full()
                        .readonly(!can_replace),
                ),
            );

        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_row()
            .overflow_hidden()
            .child(doc_list)
            .child(editor_pane)
            .into_any_element()
    }

    fn render_footer(&self, p: &Palette, cx: &mut Context<Self>) -> Div {
        let change_count = self.staged.change_count();
        let page_len = self.page.as_ref().map_or(0, |pg| pg.raw_docs.len());
        let start = if page_len == 0 { 0 } else { self.page_offset + 1 };
        let end = self.page_offset + page_len as u64;
        let range_text = match self.total_count {
            Some(total) => trf!("{start}–{end} of {total}", start = start, end = end, total = total),
            None => format!("{start}–{end}"),
        };
        let can_prev = self.page_offset > 0 && !self.loading;
        let can_next = page_len >= self.page_limit && !self.loading;

        pane_footer_frame(p)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .child(
                        icon_button("doc-pg-prev", IconName::ChevronLeft, tr("Previous page"))
                            .size(ButtonSize::IconSm)
                            .disabled(!can_prev)
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.prev_page(cx);
                            })),
                    )
                    .child(
                        div()
                            .type_role(TypeRole::Secondary)
                            .text_color(rgb(p.muted))
                            .child(range_text),
                    )
                    .child(
                        icon_button("doc-pg-next", IconName::ChevronRight, tr("Next page"))
                            .size(ButtonSize::IconSm)
                            .disabled(!can_next)
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.next_page(cx);
                            })),
                    )
                    .when_some(self.execution_time_ms, |d, ms| {
                        d.child(
                            div()
                                .type_role(TypeRole::Micro)
                                .text_color(rgb(p.muted))
                                .child(format!("{ms} ms")),
                        )
                    }),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .when_some(self.status.clone(), |d, (msg, is_err)| {
                        d.child(
                            div()
                                .truncate()
                                .type_role(TypeRole::Secondary)
                                .text_color(rgb(if is_err { p.danger } else { p.muted }))
                                .child(msg),
                        )
                    }),
            )
            .when(change_count > 0, |d| {
                let label = if self.committing {
                    tr("Committing…").to_string()
                } else if change_count == 1 {
                    tr("Commit 1 change").to_string()
                } else {
                    trf!("Commit {count} changes", count = change_count)
                };
                d.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .child(pill(
                            trf!("{count} staged", count = change_count),
                            None,
                            p.staged,
                            with_alpha(p.staged, 0.16),
                        ))
                        .child(
                            ghost_button("doc-stage-undo", tr("Undo"), Some(IconName::RotateCcw))
                                .disabled(self.committing)
                                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                    this.staged.undo();
                                    if this.staged.deletes_is_empty() {
                                        this.confirm_delete_commit = false;
                                    }
                                    this.inspector_dirty = true;
                                    cx.notify();
                                })),
                        )
                        .child(
                            ghost_button("doc-stage-discard", tr("Discard"), None)
                                .disabled(self.committing)
                                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                    this.staged.clear();
                                    this.confirm_delete_commit = false;
                                    this.inspector_dirty = true;
                                    cx.notify();
                                })),
                        )
                        .child(
                            primary_button("doc-stage-commit", label, Some(IconName::Check))
                                .disabled(self.committing || self.is_read_only())
                                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                    this.request_commit_staged(cx);
                                })),
                        ),
                )
            })
    }

    fn render_delete_confirm_banner(
        &self,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.confirm_delete_commit || self.staged.deletes_is_empty() || self.is_read_only() {
            return None;
        }
        let delete_count = self.staged.delete_count();
        let total_changes = self.staged.change_count();
        let is_prod = self.env_tag == EnvTag::Prod;
        let title = if delete_count == 1 {
            tr("Confirm deletion of 1 document").to_string()
        } else {
            trf!("Confirm deletion of {count} documents", count = delete_count)
        };
        let other_changes = total_changes.saturating_sub(delete_count);
        let collection = &self.object;
        let detail = match (delete_count, other_changes) {
            (1, 0) => trf!(
                "Permanently deletes 1 document from \"{collection}\". This action cannot be undone.",
                collection = collection
            ),
            (_, 0) => trf!(
                "Permanently deletes {count} documents from \"{collection}\". This action cannot be undone.",
                count = delete_count,
                collection = collection
            ),
            (1, 1) => trf!(
                "Permanently deletes 1 document from \"{collection}\" and applies 1 other staged change. This action cannot be undone.",
                collection = collection
            ),
            (1, _) => trf!(
                "Permanently deletes 1 document from \"{collection}\" and applies {changes} other staged changes. This action cannot be undone.",
                collection = collection,
                changes = other_changes
            ),
            (_, 1) => trf!(
                "Permanently deletes {count} documents from \"{collection}\" and applies 1 other staged change. This action cannot be undone.",
                count = delete_count,
                collection = collection
            ),
            _ => trf!(
                "Permanently deletes {count} documents from \"{collection}\" and applies {changes} other staged changes. This action cannot be undone.",
                count = delete_count,
                collection = collection,
                changes = other_changes
            ),
        };
        let border_color = if is_prod {
            rgb(p.danger)
        } else {
            with_alpha(p.danger, 0.45)
        };
        let bg_color = if is_prod {
            with_alpha(p.danger, 0.10)
        } else {
            with_alpha(p.danger, 0.06)
        };

        Some(
            div()
                .flex_none()
                .border_t_1()
                .border_color(border_color)
                .bg(bg_color)
                .overflow_hidden()
                .children(prod_safety_strip(self.env_tag))
                .child(
                    div()
                        .px_3()
                        .py_2()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_3()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .items_center()
                                .gap_2()
                                .when(is_prod, |d| {
                                    d.child(pill(
                                        tr("PRODUCTION"),
                                        None,
                                        p.danger,
                                        with_alpha(p.danger, 0.16),
                                    ))
                                })
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .flex()
                                        .flex_col()
                                        .gap_0p5()
                                        .child(
                                            div()
                                                .type_role(TypeRole::Body)
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(rgb(p.text))
                                                .child(title),
                                        )
                                        .child(
                                            div()
                                                .type_role(TypeRole::Secondary)
                                                .text_color(rgb(p.muted))
                                                .child(detail),
                                        ),
                                ),
                        )
                        .child(
                            div()
                                .flex_none()
                                .flex()
                                .items_center()
                                .gap_1p5()
                                .child(
                                    ghost_button("doc-delete-confirm-cancel", tr("Cancel"), None)
                                        .disabled(self.committing)
                                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                            this.cancel_delete_commit(cx);
                                        })),
                                )
                                .child(
                                    danger_button(
                                        "doc-delete-confirm-commit",
                                        tr("Confirm Delete & Commit"),
                                        Some(IconName::Trash),
                                    )
                                    .disabled(self.committing || self.is_read_only())
                                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                        this.commit_staged(cx);
                                    })),
                                ),
                        ),
                )
                .into_any_element(),
        )
    }

    /// Renders the Insert / Duplicate modal for hoisting at `Shell::render` root.
    pub fn render_insert_modal(
        &self,
        entity: &Entity<Self>,
        window: &Window,
        cx: &App,
    ) -> Option<AnyElement> {
        if !self.insert_modal_open {
            return None;
        }
        let p = palette(cx);
        let mono = mono_font(cx);
        let (size, policy, allow_esc) = modal_spec(ModalKind::Confirm, false, false);
        let weak_close = entity.downgrade();
        let weak_cancel = entity.downgrade();
        let weak_confirm = entity.downgrade();

        let body = div()
            .p(ui_rem(18.))
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .type_role(TypeRole::Secondary)
                    .text_color(rgb(p.muted))
                    .child(
                        tr("Enter a JSON or relaxed Extended JSON document (supports ObjectId(), ISODate(), NumberDecimal(), unquoted keys)."),
                    ),
            )
            .child(
                div().font_family(mono).child(
                    Textarea::new(&self.insert_modal_input)
                        .small()
                        .h(px(240.)),
                ),
            )
            .when_some(self.insert_modal_error.clone(), |d, err| {
                d.child(
                    div()
                        .p_2()
                        .corner_sm()
                        .bg(with_alpha(p.danger, 0.12))
                        .border_1()
                        .border_color(with_alpha(p.danger, 0.35))
                        .type_role(TypeRole::Secondary)
                        .text_color(rgb(p.danger))
                        .child(err),
                )
            });

        let footer_right = div()
            .flex()
            .items_center()
            .gap_2()
            .child(
                ghost_button("doc-insert-cancel", tr("Cancel"), None)
                    .size(ButtonSize::Dialog)
                    .on_click(move |_: &ClickEvent, window, cx| {
                        weak_cancel
                            .update(cx, |this, cx| this.close_insert_modal(window, cx))
                            .ok();
                    }),
            )
            .child(
                primary_button("doc-insert-stage", tr("Stage Insert"), Some(IconName::Plus))
                    .size(ButtonSize::Dialog)
                    .on_click(move |_: &ClickEvent, window, cx| {
                        weak_confirm
                            .update(cx, |this, cx| this.confirm_insert_modal(window, cx))
                            .ok();
                    }),
            );

        Some(
            modal_shell(
                "doc-insert-modal",
                size,
                window.viewport_size(),
                policy,
                allow_esc,
                move |window, cx| {
                    weak_close
                        .update(cx, |this, cx| this.close_insert_modal(window, cx))
                        .ok();
                },
                self.insert_modal_title.clone(),
                None,
                body,
                None,
                footer_right,
                cx,
            )
            .track_focus(&self.insert_modal_focus)
            .focus_trap("doc-insert-modal-trap", &self.insert_modal_focus)
            .into_any_element(),
        )
    }
}

impl Render for DocumentView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette(cx);
        self.sync_inspector_if_needed(window, cx);
        if self.sub_tab == DocumentSubTab::Documents
            && self.view_mode == DocumentViewMode::Json
            && self.json_doc_synced_row != self.selected_row
        {
            self.sync_json_editor_to_selected(window, cx);
        }

        let main_body: AnyElement = match self.sub_tab {
            DocumentSubTab::Documents => {
                let content: AnyElement = if let Some(err) = &self.error {
                    div()
                        .p_3()
                        .child(
                            div()
                                .p_2p5()
                                .corner_md()
                                .bg(with_alpha(p.danger, 0.12))
                                .border_1()
                                .border_color(with_alpha(p.danger, 0.35))
                                .type_role(TypeRole::Body)
                                .text_color(rgb(p.danger))
                                .child(err.clone()),
                        )
                        .into_any_element()
                } else {
                    match self.view_mode {
                        DocumentViewMode::Table => self.render_documents_table_mode(cx),
                        DocumentViewMode::Tree => render_document_tree_view(self, cx),
                        DocumentViewMode::Json => self.render_documents_json_mode(cx),
                    }
                };

                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .overflow_hidden()
                    .child(self.render_query_bar(&p, cx))
                    .child(div().flex_1().min_h_0().flex().flex_col().child(content))
                    .children(self.export.render_strip(cx))
                    .children(self.render_delete_confirm_banner(&p, cx))
                    .child(self.render_footer(&p, cx))
                    .into_any_element()
            }
            DocumentSubTab::Indexes => render_indexes_tab(self, cx),
            DocumentSubTab::Schema => render_schema_tab(self, cx),
            DocumentSubTab::Aggregations => render_agg_tab(self, cx),
        };

        div()
            .id("document-view")
            .track_focus(&self.focus)
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .bg(rgb(p.bg))
            .on_action(cx.listener(|this, _: &CloseOverlay, window, cx| {
                if this.insert_modal_open {
                    this.close_insert_modal(window, cx);
                } else if this.confirm_delete_commit {
                    this.cancel_delete_commit(cx);
                } else if this.tree_edit.is_some() {
                    this.cancel_tree_edit(cx);
                } else if this.tree_add_field.is_some() {
                    this.cancel_tree_add_field(cx);
                }
            }))
            .child(self.render_sub_tab_strip(&p, cx))
            .child(div().flex_1().min_h_0().flex().flex_col().child(main_body))
            .children(self.export.render_toast(cx))
    }
}

/// Parses a MongoDB sort specification (e.g. `{ createdAt: -1, name: 1 }`) into [`SortSpec`]s.
fn parse_sort_json(raw: &str) -> Result<Vec<SortSpec>, String> {
    let normalized = normalize_relaxed_mql_json(raw)?;
    let val: JsonValue =
        serde_json::from_str(&normalized).map_err(|e| trf!("JSON parse error: {err}", err = e))?;
    let obj = val
        .as_object()
        .ok_or_else(|| tr("expected a JSON object like { \"createdAt\": -1 }").to_string())?;
    let mut specs = Vec::with_capacity(obj.len());
    for (col, dir_val) in obj {
        let dir = match dir_val.as_i64() {
            Some(1) => SortDirection::Asc,
            Some(-1) => SortDirection::Desc,
            _ => {
                return Err(trf!("sort direction for `{field}` must be `1` (asc) or `-1` (desc)", field = col));
            }
        };
        specs.push(SortSpec {
            column: col.clone(),
            direction: dir,
        });
    }
    Ok(specs)
}

/// Overlays a dot-path `$set` onto an in-memory JSON document for live UI preview,
/// preserving `JsonValue::Array` elements when a path segment is a numeric index.
fn apply_dot_path_set(root: &mut JsonValue, path: &str, value: JsonValue) {
    let parts: Vec<&str> = path.split('.').collect();
    let mut cur = root;
    for (i, part) in parts.iter().enumerate() {
        let is_last = i + 1 == parts.len();
        match cur {
            JsonValue::Array(arr) => {
                let Ok(idx) = part.parse::<usize>() else {
                    return;
                };
                if idx >= arr.len() {
                    return;
                }
                if is_last {
                    arr[idx] = value;
                    return;
                }
                cur = &mut arr[idx];
            }
            JsonValue::Object(obj) => {
                if is_last {
                    obj.insert((*part).to_string(), value);
                    return;
                }
                cur = obj
                    .entry((*part).to_string())
                    .or_insert_with(|| JsonValue::Object(serde_json::Map::new()));
            }
            _ => {
                if is_last {
                    let mut map = serde_json::Map::new();
                    map.insert((*part).to_string(), value);
                    *cur = JsonValue::Object(map);
                    return;
                }
                *cur = JsonValue::Object(serde_json::Map::new());
                let obj = cur.as_object_mut().expect("ensured object");
                cur = obj
                    .entry((*part).to_string())
                    .or_insert_with(|| JsonValue::Object(serde_json::Map::new()));
            }
        }
    }
}

/// Overlays a dot-path `$unset` onto an in-memory JSON document for live UI preview,
/// setting indexed array elements to `null` (matching MongoDB `$unset` semantics).
fn apply_dot_path_unset(root: &mut JsonValue, path: &str) {
    let parts: Vec<&str> = path.split('.').collect();
    let mut cur = root;
    for (i, part) in parts.iter().enumerate() {
        let is_last = i + 1 == parts.len();
        match cur {
            JsonValue::Array(arr) => {
                let Ok(idx) = part.parse::<usize>() else {
                    return;
                };
                if idx >= arr.len() {
                    return;
                }
                if is_last {
                    arr[idx] = JsonValue::Null;
                    return;
                }
                cur = &mut arr[idx];
            }
            JsonValue::Object(obj) => {
                if is_last {
                    obj.remove(*part);
                    return;
                }
                let Some(next) = obj.get_mut(*part) else {
                    return;
                };
                cur = next;
            }
            _ => return,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{apply_dot_path_set, apply_dot_path_unset};
    use serde_json::json;

    #[test]
    fn apply_dot_path_set_and_unset_preserve_arrays_and_nested_objects() {
        let mut doc = json!({
            "tags": ["a", "b", "c"],
            "items": [
                { "sku": "X1", "price": 10 },
                { "sku": "Y2", "price": 20 }
            ]
        });

        // Setting an indexed array scalar updates in place without turning the array into an object
        apply_dot_path_set(&mut doc, "tags.1", json!("beta"));
        assert!(doc["tags"].is_array());
        assert_eq!(doc["tags"], json!(["a", "beta", "c"]));

        // Setting a field inside an object inside an array preserves array structure
        apply_dot_path_set(&mut doc, "items.0.price", json!(15));
        assert!(doc["items"].is_array());
        assert_eq!(doc["items"][0]["price"], json!(15));
        assert_eq!(doc["items"][1]["price"], json!(20));

        // Unsetting a field inside an object inside an array removes only that object key
        apply_dot_path_unset(&mut doc, "items.1.price");
        assert!(doc["items"][1].get("price").is_none());
        assert_eq!(doc["items"][1]["sku"], json!("Y2"));

        // Unsetting an array element slot sets it to null (MongoDB $unset semantics)
        apply_dot_path_unset(&mut doc, "tags.2");
        assert_eq!(doc["tags"], json!(["a", "beta", null]));

        // Out-of-bounds or non-numeric segment on an array is a safe no-op
        apply_dot_path_set(&mut doc, "tags.99", json!("nope"));
        apply_dot_path_set(&mut doc, "tags.foo", json!("nope"));
        assert_eq!(doc["tags"], json!(["a", "beta", null]));
    }
}
