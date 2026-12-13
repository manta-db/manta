//! Interactive schema editor GPUI entity (Option B sub-tabs, inline editing, live DDL,
//! and staged WYSIWYG DDL execution).
//!
//! Shared across three surfaces in Task 7:
//! - `TableView` (`Mode::Structure`)
//! - Standalone `TabKind::Schema`
//! - `TabKind::NewTable` (`EditorMode::Create`)

use manta_app::ui::chrome::CornerExt as _;
use manta_app::ui::components::{InputSize, MantaInputExt as _, popover_frame, tooltip_sized};
use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::assets::IconName;
use gpui_kit::base::Popup;
use manta_app::ui::button::{ButtonSize, MantaButton};
use manta_app::ui::menu::{DropdownMenuExt as _, MenuItem};
use gpui_kit::component::input::{
    Escape, IndentInline, Input, InputEvent, InputState, OutdentInline,
};
use gpui_kit::component::popover::Popover;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Icon, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use manta_app::form::engine_label;
use manta_app::grid::{object_ref, row_is_zebra};
use manta_app::history::{NewRun, Outcome, Source};
use manta_app::schema_edit::ddl::{CompiledDdl, build_ddl, build_live_create_ddl};
use manta_app::schema_edit::{
    ChangeSummary, ColumnDraft, EditorMode, FkAction, ForeignKeyDraft, RowState, SchemaEditorState,
    SubTab, ValidationIssue, ValidationTarget, type_presets,
};
use manta_app::state::now_ms;
use manta_app::ui::chrome::{
    TypeStyleExt, pane_footer_frame, section_tab_item, sub_strip_frame, ui_rem,
};
use manta_app::ui::components::{
    composite, danger_button, engine_badge, ghost_button, icon_button, primary_button,
};
use manta_app::ui::theme_runtime::{mono_font, mono_font_size, palette, with_alpha};
use manta_app::ui::tokens::{Palette, SUB_STRIP_HEIGHT, TypeRole, contrast};
use manta_core::connection::{AccessMode, ConnectionConfig, EngineKind, WorktreeKey};
use manta_core::driver::{
    ColumnInfo, DriverProvider as _, ForeignKeyInfo, IndexInfo, ObjectSchema,
};
use manta_drivers::manager::ConnectionManager;
use tokio::runtime::Handle;
use tokio::task::AbortHandle;

use crate::Services;
use crate::run_history::RunHistory;
use crate::views::schema_inspector::highlighted_sql;

const COPIED_RESET_DELAY: Duration = Duration::from_secs(2);
const PREVIEW_MAX_HEIGHT: f32 = 220.;
const POPOVER_LIST_MAX_HEIGHT: f32 = 220.;
const ROW_MIN_HEIGHT: f32 = 30.;

fn row_min_height(mono_px: f32) -> f32 {
    (mono_px * 2.2).round().max(ROW_MIN_HEIGHT)
}
const ADDED_BG_ALPHA: f32 = 0.07;
const ADDED_HOVER_ALPHA: f32 = 0.09;
const ERROR_BANNER_BG_ALPHA: f32 = 0.10;

/// Events emitted by [`StructureEditor`] for `TableView` and `Shell` synchronization.
pub enum StructureEvent {
    /// Alter mode succeeded — reload object tree, schema, and data.
    SchemaCommitted { object: String },
    /// Create mode succeeded — convert `NewTable` tab to `Table` tab & reload object tree.
    TableCreated { object: String },
    /// SQLite native-guard banner `Open Query` button requested a new Query tab.
    OpenQueryRequested { sql: String },
    /// Dirty state changed so `Shell` can update the tab strip dirty indicator.
    DirtyChanged(bool),
}

impl EventEmitter<StructureEvent> for StructureEditor {}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ColField {
    Name,
    Type,
    Default,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum EditTarget {
    Column { id: u64, field: ColField },
    IndexName { id: u64 },
    FkName { id: u64 },
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ActivePopover {
    Schema,
    IndexColumns(u64),
    FkColumns(u64),
    FkTargetTable(u64),
    FkTargetColumns(u64),
    FkOnDelete(u64),
    FkOnUpdate(u64),
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct TargetColumn {
    name: String,
    data_type: String,
    is_primary_key: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum TargetColumnsState {
    Loading,
    Ready(Vec<TargetColumn>),
    Failed(String),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CopiedKind {
    Ddl,
    PreviewSql,
    Error,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum CommitStatus {
    Done(String),
    Failed(String),
    Cancelled,
}

/// Controls whether [`StructureEditor`] owns the top 36px toolbar band or sits embedded under
/// `TableView`'s `Data | Structure` toolbar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditorChrome {
    StandaloneTab,
    EmbeddedInTable,
}

impl EditorChrome {
    /// Returns `true` when [`StructureEditor`] owns its pane, so its controls go in the pane header.
    pub const fn shows_standalone_toolbar(self) -> bool {
        matches!(self, Self::StandaloneTab)
    }
}

/// Interactive schema editor for Create Table and Alter Table workflows.
pub struct StructureEditor {
    chrome: EditorChrome,
    key: WorktreeKey,
    connection_name: String,
    access: AccessMode,
    state: SchemaEditorState,
    available_schemas: Vec<String>,
    available_tables: Vec<String>,
    target_columns: HashMap<String, TargetColumnsState>,
    target_fetch_tasks: HashMap<String, AbortHandle>,
    root_focus: FocusHandle,
    table_name_input: Entity<InputState>,
    create_name_touched: bool,
    editing: Option<EditTarget>,
    edit_input: Entity<InputState>,
    type_filter_dirty: bool,
    active_popover: Option<ActivePopover>,
    show_preview: bool,
    committing: bool,
    commit_status: Option<CommitStatus>,
    /// The drop SQL the user clicked Commit on once; the next Commit on the same SQL runs it.
    drop_confirm_sql: Option<String>,
    commit_generation: u64,
    commit_abort: Option<AbortHandle>,
    copied_kind: Option<CopiedKind>,
    copied_seq: u64,
    last_dirty: bool,
    view_width: Rc<Cell<Pixels>>,
    history: Entity<RunHistory>,
    runtime: Handle,
    manager: Arc<ConnectionManager>,
    _subscriptions: Vec<Subscription>,
}

impl Focusable for StructureEditor {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.root_focus.clone()
    }
}

impl Drop for StructureEditor {
    fn drop(&mut self) {
        if let Some(handle) = self.commit_abort.take() {
            handle.abort();
        }
        for (_, handle) in self.target_fetch_tasks.drain() {
            handle.abort();
        }
    }
}

impl StructureEditor {
    /// Creates a new `StructureEditor` in Create Table mode (`TabKind::NewTable`).
    #[allow(clippy::too_many_arguments)]
    pub fn new_create(
        key: WorktreeKey,
        connection_name: String,
        engine: EngineKind,
        access: AccessMode,
        default_schema: Option<String>,
        available_schemas: Vec<String>,
        available_tables: Vec<String>,
        services: &Services,
        history: Entity<RunHistory>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let spec = engine.spec();
        let initial_schema = if spec.uses_schema_namespace {
            let fallback = spec.default_schema.unwrap_or("public");
            let trimmed = default_schema
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(fallback);
            Some(trimmed.to_string())
        } else {
            default_schema
        };
        let schemas = normalize_schemas(available_schemas, initial_schema.as_deref());
        let state = SchemaEditorState::new_create(engine, initial_schema);
        let editor = Self::build_entity(
            EditorChrome::StandaloneTab,
            key,
            connection_name,
            access,
            state,
            schemas,
            available_tables,
            services.runtime.clone(),
            services.manager.clone(),
            history,
            window,
            cx,
        );
        editor.table_name_input.focus_handle(cx).focus(window, cx);
        editor
    }

    /// Creates a new `StructureEditor` in Alter Table mode for an existing [`ObjectSchema`].
    #[allow(clippy::too_many_arguments)]
    pub fn new_alter(
        key: WorktreeKey,
        connection_name: String,
        engine: EngineKind,
        access: AccessMode,
        schema: ObjectSchema,
        available_tables: Vec<String>,
        runtime: Handle,
        manager: Arc<ConnectionManager>,
        history: Entity<RunHistory>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let state = SchemaEditorState::new_alter(engine, schema);
        Self::build_entity(
            EditorChrome::EmbeddedInTable,
            key,
            connection_name,
            access,
            state,
            Vec::new(),
            available_tables,
            runtime,
            manager,
            history,
            window,
            cx,
        )
    }

    /// Updates the connection's display name and access mode after a connection edit.
    pub fn set_connection(&mut self, connection: &ConnectionConfig, cx: &mut Context<Self>) {
        self.connection_name = connection.name.clone();
        self.access = connection.access_mode;
        if self.is_read_only() {
            self.editing = None;
            self.active_popover = None;
        }
        cx.notify();
    }

    /// Refreshes the Alter baseline after an external reload when there are no uncommitted edits.
    pub fn reload_schema(&mut self, schema: ObjectSchema, cx: &mut Context<Self>) {
        if self.has_changes() || self.committing {
            return;
        }
        let active_tab = self.state.active_tab;
        self.state = SchemaEditorState::new_alter(self.state.engine, schema);
        self.state.active_tab = active_tab;
        self.editing = None;
        self.active_popover = None;
        self.type_filter_dirty = false;
        self.target_columns.clear();
        for (_, handle) in self.target_fetch_tasks.drain() {
            handle.abort();
        }
        self.sync_dirty(cx);
        cx.notify();
    }

    /// Updates the list of selectable target tables for foreign-key pickers.
    pub fn set_available_tables(&mut self, tables: Vec<String>, cx: &mut Context<Self>) {
        self.available_tables = tables;
        self.target_columns.clear();
        for (_, handle) in self.target_fetch_tasks.drain() {
            handle.abort();
        }
        cx.notify();
    }

    /// Returns `true` when uncommitted schema edits (or a Create table name) are present.
    pub fn has_changes(&self) -> bool {
        self.state.has_changes()
    }

    #[allow(clippy::too_many_arguments)]
    fn build_entity(
        chrome: EditorChrome,
        key: WorktreeKey,
        connection_name: String,
        access: AccessMode,
        state: SchemaEditorState,
        available_schemas: Vec<String>,
        available_tables: Vec<String>,
        runtime: Handle,
        manager: Arc<ConnectionManager>,
        history: Entity<RunHistory>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let table_name_input = cx.new(|cx| InputState::new(window, cx).placeholder("table_name"));
        let edit_input = cx.new(|cx| InputState::new(window, cx));
        let subscriptions = vec![
            cx.subscribe_in(
                &table_name_input,
                window,
                |this: &mut Self, input, event: &InputEvent, _, cx| match event {
                    InputEvent::Change => {
                        let name = input.read(cx).value().to_string();
                        this.create_name_touched = true;
                        this.state.set_table_name(name);
                        this.commit_status = None;
                        this.sync_dirty(cx);
                        cx.notify();
                    }
                    InputEvent::Blur => {
                        if !this.state.table_name().is_empty() {
                            this.create_name_touched = true;
                        }
                        cx.notify();
                    }
                    _ => {}
                },
            ),
            cx.subscribe_in(
                &edit_input,
                window,
                |this: &mut Self, _, event: &InputEvent, window, cx| match event {
                    InputEvent::Change => {
                        if matches!(
                            this.editing,
                            Some(EditTarget::Column {
                                field: ColField::Type,
                                ..
                            })
                        ) {
                            this.type_filter_dirty = true;
                            cx.notify();
                        }
                    }
                    InputEvent::PressEnter { .. } => {
                        this.commit_active_edit(cx);
                        this.root_focus.focus(window, cx);
                        cx.notify();
                    }
                    InputEvent::Blur if this.editing.is_some() => {
                        this.commit_active_edit(cx);
                        cx.notify();
                    }
                    _ => {}
                },
            ),
        ];

        let last_dirty = state.has_changes();
        Self {
            chrome,
            key,
            connection_name,
            access,
            state,
            available_schemas,
            available_tables,
            target_columns: HashMap::new(),
            target_fetch_tasks: HashMap::new(),
            root_focus: cx.focus_handle(),
            table_name_input,
            create_name_touched: false,
            editing: None,
            edit_input,
            type_filter_dirty: false,
            active_popover: None,
            show_preview: false,
            committing: false,
            commit_status: None,
            drop_confirm_sql: None,
            commit_generation: 0,
            commit_abort: None,
            copied_kind: None,
            copied_seq: 0,
            last_dirty,
            view_width: Rc::new(Cell::new(px(0.))),
            history,
            runtime,
            manager,
            _subscriptions: subscriptions,
        }
    }

    fn is_read_only(&self) -> bool {
        self.state.is_read_only(self.access)
    }

    fn read_only_reason(&self) -> Option<&'static str> {
        if self.access == AccessMode::ReadOnly {
            Some("Connection is read-only")
        } else if self.state.is_view() {
            Some("Views are read-only")
        } else {
            None
        }
    }

    fn sync_dirty(&mut self, cx: &mut Context<Self>) {
        let dirty = self.state.has_changes();
        if dirty != self.last_dirty {
            self.last_dirty = dirty;
            cx.emit(StructureEvent::DirtyChanged(dirty));
        }
    }

    fn set_sub_tab(&mut self, tab: SubTab, cx: &mut Context<Self>) {
        if self.state.active_tab == tab {
            return;
        }
        self.commit_active_edit(cx);
        self.active_popover = None;
        self.state.active_tab = tab;
        cx.notify();
    }

    fn begin_edit(
        &mut self,
        target: EditTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.committing || self.is_read_only() {
            return;
        }
        if self.editing == Some(target) {
            return;
        }
        self.commit_active_edit(cx);
        self.active_popover = None;

        let initial = match target {
            EditTarget::Column { id, field } => {
                if !can_edit_col_field(&self.state, id, field, self.access) {
                    return;
                }
                let Some(col) = self.state.columns.iter().find(|c| c.id == id) else {
                    return;
                };
                match field {
                    ColField::Name => col.name.clone(),
                    ColField::Type => col.data_type.clone(),
                    ColField::Default => col.default_value.clone().unwrap_or_default(),
                }
            }
            EditTarget::IndexName { id } => {
                if !self.state.capabilities().can_alter_indexes {
                    return;
                }
                let Some(idx) = self.state.indexes.iter().find(|i| i.id == id) else {
                    return;
                };
                if idx.original.is_some() || idx.dropped {
                    return;
                }
                idx.name.clone()
            }
            EditTarget::FkName { id } => {
                if !self.state.capabilities().can_alter_foreign_keys {
                    return;
                }
                let Some(fk) = self.state.foreign_keys.iter().find(|f| f.id == id) else {
                    return;
                };
                if fk.original.is_some() || fk.dropped {
                    return;
                }
                fk.name.clone()
            }
        };

        self.editing = Some(target);
        self.type_filter_dirty = false;
        self.edit_input.update(cx, |input, cx| {
            input.set_value(initial, window, cx);
            input.focus(window, cx);
            input.select_all(window, cx);
        });
        cx.notify();
    }

    fn commit_active_edit(&mut self, cx: &mut Context<Self>) {
        let Some(target) = self.editing.take() else {
            return;
        };
        self.type_filter_dirty = false;
        let value = self.edit_input.read(cx).value().to_string();
        match target {
            EditTarget::Column { id, field } => match field {
                ColField::Name => {
                    let trimmed = value.trim().to_string();
                    let prev_name = self
                        .state
                        .columns
                        .iter()
                        .find(|c| c.id == id)
                        .map(|c| c.name.clone());
                    if prev_name.as_deref() != Some(trimmed.as_str()) {
                        self.state.update_column_name(id, trimmed);
                        self.commit_status = None;
                    }
                }
                ColField::Type => {
                    let trimmed = value.trim().to_string();
                    let prev_type = self
                        .state
                        .columns
                        .iter()
                        .find(|c| c.id == id)
                        .map(|c| c.data_type.clone());
                    if prev_type.as_deref() != Some(trimmed.as_str()) {
                        self.state.update_column_type(id, trimmed);
                        self.commit_status = None;
                    }
                }
                ColField::Default => {
                    let trimmed = value.trim();
                    let normalized = (!trimmed.is_empty()).then(|| trimmed.to_string());
                    let prev_def = self
                        .state
                        .columns
                        .iter()
                        .find(|c| c.id == id)
                        .and_then(|c| c.default_value.clone());
                    if prev_def != normalized {
                        self.state.update_column_default(id, normalized);
                        self.commit_status = None;
                    }
                }
            },
            EditTarget::IndexName { id } => {
                let prev = self
                    .state
                    .indexes
                    .iter()
                    .find(|i| i.id == id)
                    .map(|i| i.name.clone());
                if prev.as_deref() != Some(value.as_str()) {
                    self.state.update_index_name(id, value);
                    self.commit_status = None;
                }
            }
            EditTarget::FkName { id } => {
                let prev = self
                    .state
                    .foreign_keys
                    .iter()
                    .find(|f| f.id == id)
                    .map(|f| f.name.clone());
                if prev.as_deref() != Some(value.as_str()) {
                    self.state.update_fk_name(id, value);
                    self.commit_status = None;
                }
            }
        }
        self.sync_dirty(cx);
    }

    fn cancel_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.editing.take().is_none() {
            return;
        }
        self.type_filter_dirty = false;
        self.root_focus.focus(window, cx);
        cx.notify();
    }

    fn step_edit(&mut self, backwards: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(target) = self.editing else {
            return;
        };
        self.commit_active_edit(cx);

        match target {
            EditTarget::Column { id, field } => {
                let fields = editable_column_fields(&self.state, id, self.access);
                if let Some(next_field) = next_editable_field(&fields, field, backwards) {
                    self.begin_edit(
                        EditTarget::Column {
                            id,
                            field: next_field,
                        },
                        window,
                        cx,
                    );
                    return;
                }
                if let Some(adjacent) =
                    adjacent_column_target(&self.state, id, backwards, self.access)
                {
                    self.begin_edit(adjacent, window, cx);
                    return;
                }
                self.root_focus.focus(window, cx);
            }
            EditTarget::IndexName { .. } | EditTarget::FkName { .. } => {
                self.root_focus.focus(window, cx);
            }
        }
        cx.notify();
    }

    fn apply_type_preset(&mut self, preset: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.type_filter_dirty = false;
        let len = preset.len();
        self.edit_input.update(cx, |input, cx| {
            input.set_value(preset.to_string(), window, cx);
            input.set_selected_range(len..len, cx);
            input.focus(window, cx);
        });
        cx.notify();
    }

    fn add_contextual_item(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.committing || self.is_read_only() {
            return;
        }
        self.commit_active_edit(cx);
        self.active_popover = None;
        self.commit_status = None;

        match self.state.active_tab {
            SubTab::Columns => {
                let id = self.state.add_column();
                if id != 0 {
                    self.sync_dirty(cx);
                    self.begin_edit(
                        EditTarget::Column {
                            id,
                            field: ColField::Name,
                        },
                        window,
                        cx,
                    );
                }
            }
            SubTab::Indexes => {
                let id = self.state.add_index();
                if id != 0 {
                    self.sync_dirty(cx);
                    self.begin_edit(EditTarget::IndexName { id }, window, cx);
                }
            }
            SubTab::ForeignKeys => {
                let id = self.state.add_foreign_key();
                if id != 0 {
                    self.sync_dirty(cx);
                    cx.notify();
                }
            }
            SubTab::Ddl => {}
        }
    }

    fn discard(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.committing || self.state.is_create() {
            return;
        }
        self.editing = None;
        self.type_filter_dirty = false;
        self.active_popover = None;
        self.show_preview = false;
        self.commit_status = None;
        self.state.discard_all();
        self.root_focus.focus(window, cx);
        self.sync_dirty(cx);
        cx.notify();
    }

    fn copy_with_feedback(&mut self, text: String, kind: CopiedKind, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.copied_seq = self.copied_seq.wrapping_add(1);
        let seq = self.copied_seq;
        self.copied_kind = Some(kind);
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(COPIED_RESET_DELAY).await;
            this.update(cx, |this, cx| {
                if this.copied_seq == seq {
                    this.copied_kind = None;
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    fn fetch_target_columns(
        &mut self,
        table: String,
        fk_id: Option<u64>,
        cx: &mut Context<Self>,
    ) {
        if table.trim().is_empty() {
            return;
        }
        if let Some(prev) = self.target_fetch_tasks.remove(&table) {
            prev.abort();
        }
        self.target_columns
            .insert(table.clone(), TargetColumnsState::Loading);
        let manager = self.manager.clone();
        let conn = self.key.connection_id.clone();
        let db = self.key.database.clone();
        let target = table.clone();
        let job = self.runtime.spawn(async move {
            let driver = manager.driver(&conn).await.map_err(|e| e.to_string())?;
            let summary = driver
                .get_schema(&db, Some(&target))
                .await
                .map_err(|e| e.to_string())?;
            let obj = summary
                .objects
                .into_iter()
                .next()
                .ok_or_else(|| format!("Table \"{target}\" not found"))?;
            Ok::<_, String>(
                obj.columns
                    .into_iter()
                    .map(|c| TargetColumn {
                        name: c.name,
                        data_type: c.data_type,
                        is_primary_key: c.is_primary_key,
                    })
                    .collect::<Vec<_>>(),
            )
        });
        self.target_fetch_tasks
            .insert(table.clone(), job.abort_handle());
        cx.spawn(async move |this, cx| {
            let result = match job.await {
                Ok(r) => r,
                Err(e) if e.is_cancelled() => return,
                Err(e) => Err(format!("Failed to load columns: {e}")),
            };
            this.update(cx, |view, cx| {
                view.target_fetch_tasks.remove(&table);
                match result {
                    Ok(cols) => {
                        if let Some(fk_id) = fk_id {
                            auto_fill_single_pk_target(&mut view.state, fk_id, &table, &cols);
                        }
                        view.target_columns
                            .insert(table, TargetColumnsState::Ready(cols));
                    }
                    Err(err) => {
                        view.target_columns
                            .insert(table, TargetColumnsState::Failed(err));
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn select_fk_target_table(&mut self, fk_id: u64, table: String, cx: &mut Context<Self>) {
        let mut prefilled = Vec::new();
        let mut need_fetch = false;
        match self.target_columns.get(&table) {
            Some(TargetColumnsState::Ready(cols)) => {
                if let Some(fk) = self.state.foreign_keys.iter().find(|f| f.id == fk_id)
                    && fk.columns.len() <= 1
                {
                    let pks: Vec<&TargetColumn> =
                        cols.iter().filter(|c| c.is_primary_key).collect();
                    if pks.len() == 1 {
                        prefilled.push(pks[0].name.clone());
                    }
                }
            }
            Some(TargetColumnsState::Loading) => {}
            None | Some(TargetColumnsState::Failed(_)) => {
                need_fetch = true;
            }
        }
        self.state.set_fk_target(fk_id, table.clone(), prefilled);
        self.active_popover = None;
        self.commit_status = None;
        self.sync_dirty(cx);
        if need_fetch {
            self.fetch_target_columns(table, Some(fk_id), cx);
        } else {
            cx.notify();
        }
    }

    fn commit(&mut self, cx: &mut Context<Self>) {
        self.commit_active_edit(cx);
        if self.committing || self.is_read_only() {
            return;
        }
        if self.state.is_create() {
            self.create_name_touched = true;
        }
        let Ok(compiled) = build_ddl(&self.state) else {
            cx.notify();
            return;
        };
        if compiled.statements.is_empty() || compiled.sql.trim().is_empty() {
            return;
        }
        if needs_drop_confirmation(&compiled, self.drop_confirm_sql.as_deref()) {
            self.drop_confirm_sql = Some(compiled.sql);
            self.show_preview = true;
            self.commit_status = None;
            self.active_popover = None;
            cx.notify();
            return;
        }
        self.drop_confirm_sql = None;

        let sql = compiled.sql;
        let is_create = self.state.is_create();
        let spec = self.state.engine.spec();
        let schema_opt = if spec.uses_schema_namespace {
            let fallback = spec.default_schema.unwrap_or("public");
            Some(
                self.state
                    .schema_name()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(fallback),
            )
        } else {
            self.state.schema_name()
        };
        let target_object = object_ref(
            self.state.engine,
            schema_opt,
            self.state.table_name().trim(),
        );

        self.committing = true;
        self.commit_status = None;
        self.active_popover = None;
        self.commit_generation = self.commit_generation.wrapping_add(1);
        let generation = self.commit_generation;
        let at_ms = now_ms();
        let started = Instant::now();

        let manager = self.manager.clone();
        let conn = self.key.connection_id.clone();
        let db = self.key.database.clone();
        let exec_sql = sql.clone();
        let job = self.runtime.spawn(async move {
            let driver = manager.driver(&conn).await.map_err(|e| e.to_string())?;
            driver
                .execute_write(&db, &exec_sql)
                .await
                .map_err(|e| e.to_string())
        });
        self.commit_abort = Some(job.abort_handle());

        cx.spawn(async move |this, cx| {
            let result = match job.await {
                Ok(r) => r,
                Err(e) if e.is_cancelled() => return,
                Err(e) => Err(format!("Background task failed: {e}")),
            };
            this.update(cx, |view, cx| {
                if view.commit_generation != generation {
                    return;
                }
                view.committing = false;
                view.commit_abort = None;

                let (outcome, duration_ms) = match &result {
                    Ok(qr) => (Outcome::Affected(qr.rows_affected), qr.execution_time_ms),
                    Err(err) => (
                        Outcome::Error(err.clone()),
                        started.elapsed().as_millis() as u64,
                    ),
                };
                let run = NewRun {
                    connection_id: view.key.connection_id.clone(),
                    connection_name: view.connection_name.clone(),
                    database: view.key.database.clone(),
                    source: Source::Schema,
                    sql,
                    at_ms,
                    duration_ms,
                    outcome,
                };
                view.history
                    .update(cx, |history, cx| history.record(run, cx));

                match result {
                    Ok(qr) => {
                        view.show_preview = false;
                        if is_create {
                            view.commit_status = Some(CommitStatus::Done(format!(
                                "Table created ({} ms)",
                                qr.execution_time_ms
                            )));
                            cx.emit(StructureEvent::TableCreated {
                                object: target_object,
                            });
                        } else {
                            if let Some(new_baseline) = committed_object_schema(&view.state) {
                                let active_tab = view.state.active_tab;
                                view.state =
                                    SchemaEditorState::new_alter(view.state.engine, new_baseline);
                                view.state.active_tab = active_tab;
                            }
                            view.sync_dirty(cx);
                            view.commit_status = Some(CommitStatus::Done(format!(
                                "Schema updated ({} ms)",
                                qr.execution_time_ms
                            )));
                            cx.emit(StructureEvent::SchemaCommitted {
                                object: target_object,
                            });
                        }
                    }
                    Err(err) => {
                        // Preserve every staged edit untouched so user can inspect and retry.
                        view.commit_status = Some(CommitStatus::Failed(err));
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn cancel_commit(&mut self, cx: &mut Context<Self>) {
        if !self.committing {
            return;
        }
        if let Some(handle) = self.commit_abort.take() {
            handle.abort();
        }
        self.commit_generation = self.commit_generation.wrapping_add(1);
        self.committing = false;
        self.commit_status = Some(CommitStatus::Cancelled);
        cx.notify();
    }

    /// Below this view width the Create Table controls leave the pane header for a strip under
    /// it, so the name field and schema picker are never clipped.
    /// The measured view width, or a wide default before the first measure.
    fn view_width_px(&self) -> f32 {
        let w = f32::from(self.view_width.get());
        if w > 0.0 { w } else { 1000.0 }
    }

    fn create_header_in_strip(&self) -> bool {
        self.chrome.shows_standalone_toolbar()
            && self.state.is_create()
            && create_header_in_strip_at(self.view_width_px())
    }

    /// The Create Table pane's header controls: engine badge, schema picker (where applicable)
    /// and the table name field (it shrinks first), whose validation message shows in the footer.
    /// Alter mode is only embedded in a table's pane, whose own header applies, so it has none.
    pub fn header_controls(&mut self, cx: &mut Context<Self>) -> AnyElement {
        if !self.chrome.shows_standalone_toolbar()
            || !self.state.is_create()
            || self.create_header_in_strip()
        {
            return div().into_any_element();
        }
        let p = palette(cx);
        let issues = self.state.validate();
        self.render_create_header(&p, &issues, cx).into_any_element()
    }

    fn render_create_header(&self, p: &Palette, issues: &[ValidationIssue], cx: &mut Context<Self>) -> Div {
        let engine = self.state.engine;
        let spec = engine.spec();
        let default_schema = spec.default_schema.unwrap_or("public");
        let current_schema = self.state.schema_name().unwrap_or(default_schema).to_string();
        let header_err = issues
            .iter()
            .find(|i| i.target == ValidationTarget::Header)
            .map(|i| i.message.clone());
        let show_err_ring = header_err.is_some() && self.create_name_touched;
        let weak = cx.entity().downgrade();
        let schema_open = self.active_popover == Some(ActivePopover::Schema);
        let read_only = self.is_read_only() || self.committing;

        let in_strip = self.create_header_in_strip();
        div()
            .flex()
            .items_center()
            .gap_2()
            .min_w_0()
            // In the narrow strip the controls wrap onto a second line instead of clipping,
            // and the engine badge (the least useful control) is dropped.
            .when(in_strip, |d| d.w_full().flex_wrap())
            .when(!in_strip, |d| {
                d.child(div().flex_none().child(engine_badge(engine, px(18.), cx)))
            })
            .when(spec.uses_schema_namespace, |d| {
                let schemas = self.available_schemas.clone();
                let trigger = MantaButton::new("new-table-schema-btn")
                    .label(current_schema.clone())
                    .dropdown_caret(true)
                    .outline()
                    .disabled(read_only);
                let picker: AnyElement = if read_only {
                    trigger.into_any_element()
                } else {
                    Popover::new("new-table-schema-popover")
                        .anchor(Anchor::TopLeft)
                        .open(schema_open)
                        .on_open_change(move |open, _, cx| {
                            weak.update(cx, |this, cx| {
                                if *open {
                                    this.commit_active_edit(cx);
                                    this.active_popover = Some(ActivePopover::Schema);
                                } else if this.active_popover == Some(ActivePopover::Schema) {
                                    this.active_popover = None;
                                }
                                cx.notify();
                            })
                            .ok();
                        })
                        .trigger(trigger)
                        .map(|pop| popover_frame(pop, cx))
                        .child(
                            div()
                                .id("new-table-schema-list")
                                .w(px(190.))
                                .max_h(px(POPOVER_LIST_MAX_HEIGHT))
                                .overflow_y_scroll()
                                .flex()
                                .flex_col()
                                .children(schemas.into_iter().enumerate().map(|(i, s)| {
                                    let selected = s == current_schema;
                                    let schema_val = s.clone();
                                    div()
                                        .id(("pg-schema-opt", i))
                                        .flex()
                                        .items_center()
                                        .justify_between()
                                        .gap_2()
                                        .px_2()
                                        .py_1()
                                        .corner_sm()
                                        .font_family(mono_font(cx))
                                        .type_role(TypeRole::Body)
                                        .cursor_pointer()
                                        .when(selected, |row| row.bg(rgb(p.selected)))
                                        .hover(|row| row.bg(rgb(p.hover)))
                                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                            this.state.set_schema(Some(schema_val.clone()));
                                            this.active_popover = None;
                                            this.commit_status = None;
                                            cx.notify();
                                        }))
                                        .child(div().min_w_0().truncate().child(s))
                                        .when(selected, |row| {
                                            row.child(
                                                Icon::new(IconName::Check)
                                                    .size_3()
                                                    .text_color(rgb(p.accent)),
                                            )
                                        })
                                })),
                        )
                        .into_any_element()
                };
                d.child(picker).child(
                    div()
                        .type_role(TypeRole::Body)
                        .text_color(rgb(p.muted))
                        .child("."),
                )
            })
            .child(
                div()
                    .when(!in_strip, |d| d.w(px(220.)).min_w(px(64.)))
                    .when(in_strip, |d| d.flex_1().min_w(px(96.)))
                    .font_family(mono_font(cx))
                    .corner_md()
                    .when(show_err_ring, |d| {
                        d.border_1().border_color(with_alpha(p.danger, 0.7))
                    })
                    .child(
                        Input::new(&self.table_name_input)
                            .manta_input(InputSize::Regular)
                            .disabled(read_only),
                    ),
            )
            .when_some(header_err.filter(|_| show_err_ring), |d, msg| {
                d.child(
                    div()
                        .flex()
                        .min_w_0()
                        .items_center()
                        .gap_1()
                        .type_role(TypeRole::Secondary)
                        .text_color(rgb(p.danger))
                        .child(Icon::new(IconName::CircleAlert).size_3().flex_none())
                        .child(div().min_w_0().truncate().child(msg)),
                )
            })
    }

    fn render_subtab_bar(&self, p: &Palette, cx: &mut Context<Self>) -> Div {
        let dirty = self.state.dirty_tabs();
        let active = self.state.active_tab;
        let caps = self.state.capabilities();

        let tabs: [(SubTab, &'static str, Option<usize>, bool); 4] = [
            (
                SubTab::Columns,
                "Columns",
                Some(self.state.columns.len()),
                dirty.columns,
            ),
            (
                SubTab::Indexes,
                "Indexes",
                Some(self.state.indexes.len()),
                dirty.indexes,
            ),
            (
                SubTab::ForeignKeys,
                "Foreign Keys",
                Some(self.state.foreign_keys.len()),
                dirty.foreign_keys,
            ),
            (SubTab::Ddl, "DDL", None, false),
        ];

        let add_btn = match active {
            SubTab::Ddl => None,
            SubTab::Columns | SubTab::Indexes | SubTab::ForeignKeys => {
                let label = match active {
                    SubTab::Columns => "Column",
                    SubTab::Indexes => "Index",
                    SubTab::ForeignKeys => "Foreign Key",
                    SubTab::Ddl => "",
                };
                let disabled_reason = if let Some(reason) = self.read_only_reason() {
                    Some(reason)
                } else if self.committing {
                    Some("Commit in progress")
                } else {
                    match active {
                        SubTab::Columns if !caps.can_add_column => {
                            Some("Adding columns is not supported for this engine")
                        }
                        SubTab::Indexes if !caps.can_alter_indexes => {
                            Some("Altering indexes is not supported for this engine")
                        }
                        SubTab::ForeignKeys if !caps.can_alter_foreign_keys => {
                            Some("SQLite cannot add foreign keys via ALTER TABLE")
                        }
                        _ => None,
                    }
                };
                let btn = MantaButton::new(("structure-add-btn", active as usize))
                    .label(label)
                    .icon(Icon::new(IconName::Plus).size_3())
                    .outline()
                    .disabled(disabled_reason.is_some())
                    .when_some(disabled_reason, |b, reason| b.tooltip(reason))
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.add_contextual_item(window, cx);
                    }));
                Some(btn)
            }
        };

        sub_strip_frame(p)
            .justify_between()
            .child(
                div()
                    .id("structure-subtabs")
                    .h_full()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .overflow_x_scroll()
                    .items_center()
                    .gap_1()
                    .children(tabs.into_iter().map(|(tab, label, count, is_dirty)| {
                        section_tab_item(
                            ("structure-subtab", tab as usize),
                            label,
                            count,
                            is_dirty,
                            tab == active,
                            false,
                            p,
                        )
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.set_sub_tab(tab, cx);
                        }))
                    })),
            )
            .when_some(add_btn, |d, btn| d.child(btn.flex_none()))
    }

    fn render_sqlite_banner(&self, p: &Palette, cx: &mut Context<Self>) -> Option<Div> {
        if self.state.engine != EngineKind::Sqlite || self.state.is_create() || self.state.is_view() {
            return None;
        }
        let table = self.state.table_name().to_string();
        Some(
            div()
                .flex()
                .flex_none()
                .items_center()
                .justify_between()
                .gap_2()
                .mx_4()
                .mt_3()
                .px_2p5()
                .py_1p5()
                .corner_md()
                .bg(rgb(p.panel))
                .border_1()
                .border_color(rgb(p.border))
                .child(
                    div()
                        .flex()
                        .flex_1()
                        .min_w_0()
                        .items_center()
                        .gap_2()
                        .child(engine_badge(EngineKind::Sqlite, px(16.), cx))
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .type_role(TypeRole::Secondary)
                                .text_color(rgb(p.muted))
                                .child(
                                    "SQLite supports adding, renaming, and dropping columns & indexes natively.",
                                ),
                        ),
                )
                .child(
                    ghost_button("sqlite-open-query", "Open Query", Some(IconName::Code))
                        .flex_none()
                        .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                            cx.emit(StructureEvent::OpenQueryRequested {
                                sql: format!("-- Alter \"{table}\"\n"),
                            });
                        })),
                ),
        )
    }

    fn render_columns_tab(
        &self,
        p: &Palette,
        issues: &[ValidationIssue],
        cx: &mut Context<Self>,
    ) -> Div {
        let mono = mono_font(cx);
        let mono_px = mono_font_size(cx);
        let min_h = row_min_height(mono_px);
        let caps = self.state.capabilities();
        let read_only = self.is_read_only();
        let sqlite_alter = self.state.engine == EngineKind::Sqlite && !self.state.is_create();

        let col_header = div()
            .flex()
            .flex_none()
            .items_center()
            .w_full()
            .min_w_0()
            .bg(rgb(p.thead))
            .border_b_1()
            .border_color(rgb(p.border))
            .type_role(TypeRole::ColHeader)
            .text_color(rgb(p.text))
            .child(header_cell("Name", false, p).flex_1().min_w_0())
            .child(
                header_cell_with_lock(
                    "Type",
                    sqlite_alter,
                    "SQLite cannot alter existing column types natively",
                    p,
                )
                .flex_1()
                .min_w_0(),
            )
            .child(
                header_cell_with_lock(
                    "Null",
                    sqlite_alter,
                    "SQLite cannot alter existing column nullability natively",
                    p,
                )
                .justify_center()
                .flex_none()
                .w(px(52.)),
            )
            .child(header_cell("Default", false, p).flex_1().min_w_0())
            .child(header_cell("PK", false, p).justify_center().flex_none().w(px(46.)))
            .child(header_cell("Auto", false, p).justify_center().flex_none().w(px(50.)))
            .child(header_cell("", true, p).flex_none().w(px(64.)));

        let rows: Vec<AnyElement> = self
            .state
            .columns
            .iter()
            .enumerate()
            .map(|(i, col)| {
                let col_state = col.state();
                let row_issues: Vec<String> = issues
                    .iter()
                    .filter(|iss| iss.target == ValidationTarget::Column(col.id))
                    .map(|iss| iss.message.clone())
                    .collect();
                let id = col.id;
                let is_added = col_state.row == RowState::Added;
                let is_dropped = col_state.row == RowState::Dropped;
                let can_edit_def = !read_only && self.state.can_edit_column_def(id);
                let can_edit_name = !read_only
                    && !is_dropped
                    && (col.original.is_none() || caps.can_rename_column);

                let locked_def_reason = if read_only {
                    self.read_only_reason()
                } else if col.is_generated && !is_dropped {
                    Some("Generated columns cannot be modified in place")
                } else if col.original.is_some() && !caps.can_alter_column_def && !is_dropped {
                    Some("SQLite cannot alter column definitions natively — use Open Query")
                } else {
                    None
                };

                // Name cell
                let name_cell = self.render_col_text_cell(
                    ("col-name", id),
                    EditTarget::Column {
                        id,
                        field: ColField::Name,
                    },
                    &col.name,
                    "column_name",
                    col_state.name_changed,
                    is_added.then_some(('+', p.success))
                        .or_else(|| is_dropped.then_some(('−', p.danger))),
                    is_dropped,
                    can_edit_name,
                    None,
                    false,
                    p,
                    mono.clone(),
                    cx,
                );

                // Type cell (with suggestion popup when editing)
                let type_cell = self.render_col_text_cell(
                    ("col-type", id),
                    EditTarget::Column {
                        id,
                        field: ColField::Type,
                    },
                    &col.data_type,
                    "type",
                    col_state.type_changed,
                    None,
                    is_dropped,
                    can_edit_def,
                    locked_def_reason,
                    true,
                    p,
                    mono.clone(),
                    cx,
                );

                // Null cell
                let null_locked_reason = if self.committing {
                    Some("Commit in progress")
                } else if is_dropped {
                    Some("Column marked for drop")
                } else if let Some(reason) = locked_def_reason {
                    Some(reason)
                } else if self.state.is_create() && col.is_primary_key {
                    Some("Primary key columns are NOT NULL")
                } else {
                    None
                };
                let null_cell = grid_cell_shell(
                    ("col-null", id),
                    col_state.nullable_changed,
                    false,
                    min_h,
                    p,
                )
                .flex_none()
                .w(px(52.))
                .justify_center()
                .child(render_checkbox(
                    ("col-null-chk", id),
                    col.nullable,
                    null_locked_reason,
                    p,
                    cx.listener(move |this, _: &ClickEvent, _, cx| {
                        if this.committing {
                            return;
                        }
                        this.commit_active_edit(cx);
                        this.state.toggle_column_nullable(id);
                        this.commit_status = None;
                        this.sync_dirty(cx);
                        cx.notify();
                    }),
                ));

                // Default cell
                let def_text = col.default_value.as_deref().unwrap_or("");
                let default_cell = self.render_col_text_cell(
                    ("col-def", id),
                    EditTarget::Column {
                        id,
                        field: ColField::Default,
                    },
                    def_text,
                    "—",
                    col_state.default_changed,
                    None,
                    is_dropped,
                    can_edit_def,
                    locked_def_reason,
                    false,
                    p,
                    mono.clone(),
                    cx,
                );

                // PK cell
                let pk_locked_reason = self.committing.then_some("Commit in progress");
                let pk_cell = grid_cell_shell(
                    ("col-pk", id),
                    col_state.pk_changed,
                    false,
                    min_h,
                    p,
                )
                .flex_none()
                .w(px(46.))
                .justify_center()
                .child(if !read_only && caps.can_edit_pk && !is_dropped {
                    render_checkbox(
                        ("col-pk-chk", id),
                        col.is_primary_key,
                        pk_locked_reason,
                        p,
                        cx.listener(move |this, _: &ClickEvent, _, cx| {
                            if this.committing {
                                return;
                            }
                            this.commit_active_edit(cx);
                            this.state.toggle_column_pk(id);
                            this.commit_status = None;
                            this.sync_dirty(cx);
                            cx.notify();
                        }),
                    )
                    .into_any_element()
                } else if col.is_primary_key {
                    render_pk_badge(
                        ("col-pk-badge", id),
                        "Primary key membership is read-only on existing tables",
                        p,
                    )
                    .into_any_element()
                } else {
                    div().into_any_element()
                });

                // Auto cell
                let auto_locked_reason = if self.committing {
                    Some("Commit in progress")
                } else if is_dropped {
                    Some("Column marked for drop")
                } else if read_only {
                    self.read_only_reason()
                } else if !caps.can_edit_auto {
                    Some("Auto-increment cannot be changed on existing columns")
                } else {
                    auto_lock_reason(&self.state, col)
                };
                let auto_cell = grid_cell_shell(
                    ("col-auto", id),
                    col_state.auto_changed,
                    false,
                    min_h,
                    p,
                )
                .flex_none()
                .w(px(50.))
                .justify_center()
                .child(render_checkbox(
                    ("col-auto-chk", id),
                    col.is_auto_generated,
                    auto_locked_reason,
                    p,
                    cx.listener(move |this, _: &ClickEvent, _, cx| {
                        if this.committing {
                            return;
                        }
                        this.commit_active_edit(cx);
                        this.state.toggle_column_auto(id);
                        this.commit_status = None;
                        this.sync_dirty(cx);
                        cx.notify();
                    }),
                ));

                // Actions cell
                let can_revert = !read_only
                    && (col_state.row == RowState::Modified || col_state.row == RowState::Dropped);
                let can_drop = !read_only && !is_dropped && caps.can_drop_column;
                let actions_cell = div()
                    .flex()
                    .flex_none()
                    .w(px(64.))
                    .h_full()
                    .px_1p5()
                    .items_center()
                    .justify_end()
                    .gap_0p5()
                    .children(render_row_error_icon(("col-err-icon", id), &row_issues, p))
                    .when(can_revert, |d| {
                        let tip = if is_dropped {
                            "Restore column"
                        } else {
                            "Revert column changes"
                        };
                        d.child(
                            icon_button(("col-revert", id), IconName::RotateCcw, tip)
                                .size(ButtonSize::IconSm)
                                .disabled(self.committing)
                                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                    this.commit_active_edit(cx);
                                    this.state.revert_column(id);
                                    this.commit_status = None;
                                    this.sync_dirty(cx);
                                    cx.notify();
                                })),
                        )
                    })
                    .when(can_drop, |d| {
                        let (icon, tip) = if is_added {
                            (IconName::X, "Remove column")
                        } else {
                            (IconName::Trash, "Drop column")
                        };
                        d.child(
                            icon_button(("col-drop", id), icon, tip)
                                .size(ButtonSize::IconSm)
                                .disabled(self.committing)
                                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                    if matches!(
                                        this.editing,
                                        Some(EditTarget::Column { id: eid, .. }) if eid == id
                                    ) {
                                        this.editing = None;
                                    }
                                    this.state.toggle_drop_column(id);
                                    this.commit_status = None;
                                    this.sync_dirty(cx);
                                    cx.notify();
                                })),
                        )
                    });

                let row_el = row_container(
                    ("col-row", id),
                    i,
                    col_state.row,
                    !row_issues.is_empty(),
                    min_h,
                    p,
                )
                .font_family(mono.clone())
                .text_size(px(mono_px))
                .child(name_cell)
                .child(type_cell)
                .child(null_cell)
                .child(default_cell)
                .child(pk_cell)
                .child(auto_cell)
                .child(actions_cell);

                wrap_row_with_issues(row_el, &row_issues, p)
            })
            .collect();

        table_frame(p, col_header, rows, "No columns")
    }

    #[allow(clippy::too_many_arguments)]
    fn render_col_text_cell(
        &self,
        id: (&'static str, u64),
        target: EditTarget,
        value: &str,
        empty_placeholder: &'static str,
        staged: bool,
        prefix: Option<(char, u32)>,
        dropped: bool,
        editable: bool,
        locked_reason: Option<&'static str>,
        with_type_presets: bool,
        p: &Palette,
        mono: SharedString,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let is_editing = self.editing == Some(target);
        let min_h = row_min_height(mono_font_size(cx));
        let base = grid_cell_shell(id, staged && !is_editing, false, min_h, p)
            .flex_1()
            .min_w_0();

        if is_editing {
            let input_wrap = div()
                .flex_1()
                .min_w_0()
                .font_family(mono.clone())
                .on_action(cx.listener(|this, _: &Escape, window, cx| {
                    this.cancel_edit(window, cx);
                }))
                .on_action(cx.listener(|this, _: &IndentInline, window, cx| {
                    this.step_edit(false, window, cx);
                }))
                .on_action(cx.listener(|this, _: &OutdentInline, window, cx| {
                    this.step_edit(true, window, cx);
                }))
                .child(Input::new(&self.edit_input).small());

            let inner: AnyElement = if with_type_presets {
                let query = self.edit_input.read(cx).value().to_string();
                let presets =
                    filter_type_presets(self.state.engine, &query, self.type_filter_dirty);
                let engine = self.state.engine;
                let chips_box = div()
                    .w(px(290.))
                    .max_w(px(340.))
                    .p_2()
                    .corner_md()
                    .bg(rgb(p.popover))
                    .border_1()
                    .border_color(rgb(p.popover_border))
                    .shadow_lg()
                    .flex()
                    .flex_col()
                    .gap_1p5()
                    .on_mouse_down(MouseButton::Left, |_, window, cx| {
                        window.prevent_default();
                        cx.stop_propagation();
                    })
                    .child(
                        div()
                            .type_role(TypeRole::Secondary)
                            .text_color(rgb(p.muted))
                            .child(format!(
                                "{} type presets (or enter any custom type)",
                                engine_label(engine)
                            )),
                    )
                    .child(if presets.is_empty() {
                        div()
                            .type_role(TypeRole::Secondary)
                            .text_color(rgb(p.muted))
                            .child("Custom type — press Enter or Tab to apply")
                    } else {
                        div()
                            .flex()
                            .flex_wrap()
                            .gap_1()
                            .children(presets.into_iter().enumerate().map(|(pi, preset)| {
                                let matches_current =
                                    preset.eq_ignore_ascii_case(query.trim());
                                div()
                                    .id(("type-chip", pi))
                                    .px_1p5()
                                    .py_0p5()
                                    .corner_sm()
                                    .border_1()
                                    .font_family(mono.clone())
                                    .type_role(TypeRole::Micro)
                                    .cursor_pointer()
                                    .when(matches_current, |chip| {
                                        chip.bg(with_alpha(p.staged, p.staged_bg_alpha))
                                            .border_color(rgb(p.accent))
                                            .text_color(rgb(staged_cell_text_color(p)))
                                    })
                                    .when(!matches_current, |chip| {
                                        chip.bg(rgb(p.tabbar))
                                            .border_color(rgb(p.border))
                                            .text_color(rgb(p.text))
                                            .hover(|s| {
                                                s.bg(rgb(p.hover))
                                                    .border_color(rgb(p.popover_border))
                                            })
                                    })
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _: &MouseDownEvent, window, cx| {
                                            window.prevent_default();
                                            cx.stop_propagation();
                                            this.apply_type_preset(preset, window, cx);
                                        }),
                                    )
                                    .child(preset)
                            }))
                    });

                Popup::new(("type-presets-popup", id.1), input_wrap)
                    .anchor(Anchor::TopLeft)
                    .offset(px(4.))
                    .content(chips_box)
                    .into_any_element()
            } else {
                input_wrap.into_any_element()
            };

            return base.px_1().child(inner).into_any_element();
        }

        let is_empty = value.trim().is_empty();
        let display = if is_empty {
            empty_placeholder.to_string()
        } else {
            value.to_string()
        };
        let text_color = if dropped || is_empty || locked_reason.is_some() {
            p.muted
        } else if staged {
            staged_cell_text_color(p)
        } else {
            p.text
        };

        base.when(editable, |d| {
            d.cursor_text()
                .hover(|s| s.bg(with_alpha(p.hover, 0.55)))
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                    this.begin_edit(target, window, cx);
                }))
        })
        .when_some(locked_reason, |d, reason| {
            d.tooltip(move |window, cx| tooltip_sized(Tooltip::new(reason)).build(window, cx))
        })
        .when_some(prefix, |d, (sym, color)| {
            d.child(
                div()
                    .flex_none()
                    .mr_1()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(color))
                    .child(sym.to_string()),
            )
        })
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .when(is_empty, |d| d.italic())
                .when(dropped, |d| d.line_through())
                .text_color(rgb(text_color))
                .child(display),
        )
        .when(locked_reason.is_some() && !dropped, |d| {
            d.child(
                div()
                    .flex_none()
                    .ml_1()
                    .opacity(0.65)
                    .child(
                        Icon::new(IconName::Lock)
                            .size(px(10.))
                            .text_color(rgb(p.muted)),
                    ),
            )
        })
        .into_any_element()
    }

    fn render_indexes_tab(
        &self,
        p: &Palette,
        issues: &[ValidationIssue],
        cx: &mut Context<Self>,
    ) -> Div {
        let mono = mono_font(cx);
        let mono_px = mono_font_size(cx);
        let min_h = row_min_height(mono_px);
        let caps = self.state.capabilities();
        let read_only = self.is_read_only();
        let effective_cols: Vec<String> = self
            .state
            .effective_column_names()
            .into_iter()
            .filter(|c| !c.trim().is_empty())
            .collect();

        let header = div()
            .flex()
            .flex_none()
            .items_center()
            .w_full()
            .min_w_0()
            .bg(rgb(p.thead))
            .border_b_1()
            .border_color(rgb(p.border))
            .type_role(TypeRole::ColHeader)
            .text_color(rgb(p.text))
            .child(header_cell("Index Name", false, p).flex_1().min_w_0())
            .child(header_cell("Columns", false, p).flex_1().min_w_0())
            .child(
                header_cell("Unique", false, p)
                    .justify_center()
                    .flex_none()
                    .w(px(62.)),
            )
            .child(
                header_cell("Primary", false, p)
                    .justify_center()
                    .flex_none()
                    .w(px(64.)),
            )
            .child(header_cell("", true, p).flex_none().w(px(64.)));

        let rows: Vec<AnyElement> = self
            .state
            .indexes
            .iter()
            .enumerate()
            .map(|(i, idx)| {
                let id = idx.id;
                let row_state = idx.row_state();
                let is_added = row_state == RowState::Added;
                let is_dropped = row_state == RowState::Dropped;
                let is_draft = idx.original.is_none() && !is_dropped;
                let can_edit_draft = is_draft && !read_only && caps.can_alter_indexes && !self.committing;
                let row_issues: Vec<String> = issues
                    .iter()
                    .filter(|iss| iss.target == ValidationTarget::Index(id))
                    .map(|iss| iss.message.clone())
                    .collect();

                // Index Name cell
                let name_cell = self.render_col_text_cell(
                    ("idx-name", id),
                    EditTarget::IndexName { id },
                    &idx.name,
                    "idx_table_col",
                    false,
                    is_added
                        .then_some(('+', p.success))
                        .or_else(|| is_dropped.then_some(('−', p.danger))),
                    is_dropped,
                    can_edit_draft,
                    None,
                    false,
                    p,
                    mono.clone(),
                    cx,
                );

                // Columns cell (multi-select popover on drafts)
                let cols_cell = self.render_column_picker_cell(
                    ("idx-cols", id),
                    ("idx-cols-btn", id),
                    ("idx-cols-pop", id),
                    ("idx-col-list", id),
                    ActivePopover::IndexColumns(id),
                    can_edit_draft,
                    is_dropped,
                    "Select columns…",
                    &idx.columns,
                    &effective_cols,
                    p,
                    mono.clone(),
                    move |col_name, this, cx| {
                        let mut next = this
                            .state
                            .indexes
                            .iter()
                            .find(|x| x.id == id)
                            .map(|x| x.columns.clone())
                            .unwrap_or_default();
                        toggle_column_in_list(&mut next, col_name);
                        this.state.set_index_columns(id, next);
                        this.commit_status = None;
                        this.sync_dirty(cx);
                        cx.notify();
                    },
                    cx,
                );

                // Unique cell
                let uniq_locked = if self.committing {
                    Some("Commit in progress")
                } else if is_dropped {
                    Some("Index marked for drop")
                } else if !is_draft {
                    Some("Existing index uniqueness cannot be altered")
                } else if read_only {
                    self.read_only_reason()
                } else {
                    None
                };
                let unique_cell = grid_cell_shell(("idx-uniq", id), false, false, min_h, p)
                    .flex_none()
                    .w(px(62.))
                    .justify_center()
                    .child(render_checkbox(
                        ("idx-uniq-chk", id),
                        idx.is_unique,
                        uniq_locked,
                        p,
                        cx.listener(move |this, _: &ClickEvent, _, cx| {
                            if this.committing {
                                return;
                            }
                            this.commit_active_edit(cx);
                            this.state.toggle_index_unique(id);
                            this.commit_status = None;
                            this.sync_dirty(cx);
                            cx.notify();
                        }),
                    ));

                // Primary cell
                let primary_cell = grid_cell_shell(("idx-pk", id), false, false, min_h, p)
                    .flex_none()
                    .w(px(64.))
                    .justify_center()
                    .child(if idx.is_primary {
                        render_pk_badge(("idx-pk-badge", id), "Primary key index", p)
                            .into_any_element()
                    } else {
                        div().into_any_element()
                    });

                // Actions cell
                let droppable =
                    !read_only && caps.can_alter_indexes && !idx.is_primary && !idx.is_immutable;
                let locked_tip = if idx.is_primary {
                    "Primary key index cannot be dropped"
                } else {
                    "Engine-managed index cannot be dropped"
                };
                let actions_cell = div()
                    .flex()
                    .flex_none()
                    .w(px(64.))
                    .h_full()
                    .px_1p5()
                    .items_center()
                    .justify_end()
                    .gap_0p5()
                    .children(render_row_error_icon(("idx-err-icon", id), &row_issues, p))
                    .child(if droppable {
                        render_drop_action_button(
                            ("idx-drop", id),
                            is_added,
                            is_dropped,
                            self.committing,
                            ("Remove index", "Restore index", "Drop index"),
                            cx.listener(move |this, _: &ClickEvent, _, cx| {
                                if matches!(this.editing, Some(EditTarget::IndexName { id: eid }) if eid == id) {
                                    this.editing = None;
                                }
                                this.state.toggle_drop_index(id);
                                this.commit_status = None;
                                this.sync_dirty(cx);
                                cx.notify();
                            }),
                        )
                    } else if idx.is_primary || idx.is_immutable {
                        render_locked_icon(("idx-locked", id), locked_tip, p)
                    } else {
                        div().into_any_element()
                    });

                let row_el = row_container(
                    ("idx-row", id),
                    i,
                    row_state,
                    !row_issues.is_empty(),
                    min_h,
                    p,
                )
                .font_family(mono.clone())
                .text_size(px(mono_px))
                .child(name_cell)
                .child(cols_cell)
                .child(unique_cell)
                .child(primary_cell)
                .child(actions_cell);

                wrap_row_with_issues(row_el, &row_issues, p)
            })
            .collect();

        table_frame(p, header, rows, "No indexes")
    }

    fn render_foreign_keys_tab(
        &self,
        p: &Palette,
        issues: &[ValidationIssue],
        cx: &mut Context<Self>,
    ) -> Div {
        let mono = mono_font(cx);
        let mono_px = mono_font_size(cx);
        let min_h = row_min_height(mono_px);
        let caps = self.state.capabilities();
        let read_only = self.is_read_only();
        let effective_cols: Vec<String> = self
            .state
            .effective_column_names()
            .into_iter()
            .filter(|c| !c.trim().is_empty())
            .collect();

        let header = div()
            .flex()
            .flex_none()
            .items_center()
            .w_full()
            .min_w_0()
            .bg(rgb(p.thead))
            .border_b_1()
            .border_color(rgb(p.border))
            .type_role(TypeRole::ColHeader)
            .text_color(rgb(p.text))
            .child(header_cell("Constraint Name", false, p).flex_1().min_w_0())
            .child(header_cell("Columns", false, p).flex_1().min_w_0())
            .child(header_cell("References", false, p).flex_1().min_w_0())
            .child(header_cell("On Delete", false, p).flex_none().w(px(110.)))
            .child(header_cell("On Update", false, p).flex_none().w(px(110.)))
            .child(header_cell("", true, p).flex_none().w(px(64.)));

        let rows: Vec<AnyElement> = self
            .state
            .foreign_keys
            .iter()
            .enumerate()
            .map(|(i, fk)| {
                let id = fk.id;
                let row_state = fk.row_state();
                let is_added = row_state == RowState::Added;
                let is_dropped = row_state == RowState::Dropped;
                let is_draft = fk.original.is_none() && !is_dropped;
                let can_edit_draft =
                    is_draft && !read_only && caps.can_alter_foreign_keys && !self.committing;
                let row_issues: Vec<String> = issues
                    .iter()
                    .filter(|iss| iss.target == ValidationTarget::ForeignKey(id))
                    .map(|iss| iss.message.clone())
                    .collect();

                // Constraint Name cell
                let name_cell = self.render_col_text_cell(
                    ("fk-name", id),
                    EditTarget::FkName { id },
                    &fk.name,
                    "auto (fk_...)",
                    false,
                    is_added
                        .then_some(('+', p.success))
                        .or_else(|| is_dropped.then_some(('−', p.danger))),
                    is_dropped,
                    can_edit_draft,
                    None,
                    false,
                    p,
                    mono.clone(),
                    cx,
                );

                // Local Columns cell
                let cols_cell = self.render_column_picker_cell(
                    ("fk-cols", id),
                    ("fk-cols-btn", id),
                    ("fk-cols-pop", id),
                    ("fk-col-list", id),
                    ActivePopover::FkColumns(id),
                    can_edit_draft,
                    is_dropped,
                    "Columns…",
                    &fk.columns,
                    &effective_cols,
                    p,
                    mono.clone(),
                    move |col_name, this, cx| {
                        let mut next = this
                            .state
                            .foreign_keys
                            .iter()
                            .find(|x| x.id == id)
                            .map(|x| x.columns.clone())
                            .unwrap_or_default();
                        toggle_column_in_list(&mut next, col_name);
                        this.state.set_fk_columns(id, next);
                        this.commit_status = None;
                        this.sync_dirty(cx);
                        cx.notify();
                    },
                    cx,
                );

                // References cell: target table picker + target column picker
                let refs_cell = if can_edit_draft {
                    self.render_fk_references_editor(id, fk, p, mono.clone(), cx)
                } else {
                    let ref_text = if fk.referenced_table.is_empty() {
                        "—".to_string()
                    } else {
                        format!(
                            "{} ({})",
                            fk.referenced_table,
                            fk.referenced_columns.join(", ")
                        )
                    };
                    grid_cell_shell(("fk-refs", id), false, false, min_h, p)
                        .flex_1()
                        .min_w_0()
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .when(is_dropped, |d| d.line_through().text_color(rgb(p.muted)))
                                .child(ref_text),
                        )
                        .into_any_element()
                };

                // On Delete cell
                let on_delete_cell = self.render_fk_action_cell(
                    ("fk-del", id),
                    id,
                    true,
                    fk.on_delete,
                    can_edit_draft,
                    is_dropped,
                    p,
                    cx,
                );

                // On Update cell
                let on_update_cell = self.render_fk_action_cell(
                    ("fk-upd", id),
                    id,
                    false,
                    fk.on_update,
                    can_edit_draft,
                    is_dropped,
                    p,
                    cx,
                );

                // Actions cell
                let droppable = !read_only && caps.can_alter_foreign_keys;
                let locked_tip = self
                    .read_only_reason()
                    .unwrap_or("SQLite cannot drop foreign keys via ALTER TABLE");
                let actions_cell = div()
                    .flex()
                    .flex_none()
                    .w(px(64.))
                    .h_full()
                    .px_1p5()
                    .items_center()
                    .justify_end()
                    .gap_0p5()
                    .children(render_row_error_icon(("fk-err-icon", id), &row_issues, p))
                    .child(if droppable {
                        render_drop_action_button(
                            ("fk-drop", id),
                            is_added,
                            is_dropped,
                            self.committing,
                            (
                                "Remove foreign key",
                                "Restore foreign key",
                                "Drop foreign key",
                            ),
                            cx.listener(move |this, _: &ClickEvent, _, cx| {
                                if matches!(this.editing, Some(EditTarget::FkName { id: eid }) if eid == id) {
                                    this.editing = None;
                                }
                                this.state.toggle_drop_fk(id);
                                this.commit_status = None;
                                this.sync_dirty(cx);
                                cx.notify();
                            }),
                        )
                    } else {
                        render_locked_icon(("fk-locked", id), locked_tip, p)
                    });

                let row_el = row_container(
                    ("fk-row", id),
                    i,
                    row_state,
                    !row_issues.is_empty(),
                    min_h,
                    p,
                )
                .font_family(mono.clone())
                .text_size(px(mono_px))
                .child(name_cell)
                .child(cols_cell)
                .child(refs_cell)
                .child(on_delete_cell)
                .child(on_update_cell)
                .child(actions_cell);

                wrap_row_with_issues(row_el, &row_issues, p)
            })
            .collect();

        table_frame(p, header, rows, "No foreign keys")
    }

    fn render_fk_references_editor(
        &self,
        fk_id: u64,
        fk: &ForeignKeyDraft,
        p: &Palette,
        mono: SharedString,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let weak_tbl = cx.entity().downgrade();
        let tbl_open = self.active_popover == Some(ActivePopover::FkTargetTable(fk_id));
        let tbl_label = if fk.referenced_table.is_empty() {
            "Table…".to_string()
        } else {
            fk.referenced_table.clone()
        };
        let tables = self.available_tables.clone();
        let current_tbl = fk.referenced_table.clone();

        let table_picker = Popover::new(("fk-ref-table-pop", fk_id))
            .anchor(Anchor::TopLeft)
            .open(tbl_open)
            .on_open_change(move |is_open, _, cx| {
                weak_tbl
                    .update(cx, |this, cx| {
                        if *is_open {
                            this.commit_active_edit(cx);
                            this.active_popover = Some(ActivePopover::FkTargetTable(fk_id));
                        } else if this.active_popover == Some(ActivePopover::FkTargetTable(fk_id)) {
                            this.active_popover = None;
                        }
                        cx.notify();
                    })
                    .ok();
            })
            .trigger(
                MantaButton::new(("fk-ref-table-btn", fk_id))
                    .label(tbl_label)
                    .dropdown_caret(true)
                    .ghost()
                    .min_w_0()
                    .flex_shrink(1.)
                    .w_full(),
            )
            .trigger_style(StyleRefinement::default().flex_1().min_w_0())
            .map(|pop| popover_frame(pop, cx))
            .child(if tables.is_empty() {
                div()
                    .w(px(210.))
                    .px_2()
                    .py_1p5()
                    .type_role(TypeRole::Secondary)
                    .text_color(rgb(p.muted))
                    .child("No tables available")
                    .into_any_element()
            } else {
                div()
                    .id(("fk-ref-table-list", fk_id))
                    .w(px(220.))
                    .max_h(px(POPOVER_LIST_MAX_HEIGHT))
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .children(tables.into_iter().enumerate().map(|(ti, t)| {
                        let selected = t == current_tbl;
                        let target_name = t.clone();
                        div()
                            .id(("fk-target-tbl-opt", ti))
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .px_2()
                            .py_1()
                            .corner_sm()
                            .font_family(mono.clone())
                            .type_role(TypeRole::Body)
                            .cursor_pointer()
                            .when(selected, |d| d.bg(rgb(p.selected)))
                            .hover(|d| d.bg(rgb(p.hover)))
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.select_fk_target_table(fk_id, target_name.clone(), cx);
                            }))
                            .child(div().min_w_0().truncate().child(t))
                            .when(selected, |d| {
                                d.child(
                                    Icon::new(IconName::Check)
                                        .size_3()
                                        .text_color(rgb(p.accent)),
                                )
                            })
                    }))
                    .into_any_element()
            });

        let cols_label = if fk.referenced_columns.is_empty() {
            "(cols…)".to_string()
        } else {
            format!("({})", fk.referenced_columns.join(", "))
        };
        let cols_btn = MantaButton::new(("fk-ref-cols-btn", fk_id))
            .label(cols_label)
            .dropdown_caret(true)
            .ghost()
            .min_w_0()
            .flex_shrink(1.)
            .w_full();

        let cols_picker: AnyElement = if fk.referenced_table.is_empty() {
            div()
                .flex_1()
                .min_w_0()
                .child(
                    cols_btn
                        .disabled(true)
                        .tooltip("Select a referenced table first"),
                )
                .into_any_element()
        } else {
            let weak_cols = cx.entity().downgrade();
            let cols_open = self.active_popover == Some(ActivePopover::FkTargetColumns(fk_id));
            let target_table_for_fetch = fk.referenced_table.clone();
            let cached = self.target_columns.get(&fk.referenced_table).cloned();
            let selected_ref_cols = fk.referenced_columns.clone();
            let ref_table_name = fk.referenced_table.clone();

            let popover_body: AnyElement = match cached {
                None | Some(TargetColumnsState::Loading) => div()
                    .w(px(210.))
                    .px_2()
                    .py_1p5()
                    .type_role(TypeRole::Secondary)
                    .text_color(rgb(p.muted))
                    .child("Loading columns…")
                    .into_any_element(),
                Some(TargetColumnsState::Failed(err)) => {
                    let retry_tbl = ref_table_name.clone();
                    div()
                        .w(px(230.))
                        .p_1p5()
                        .flex()
                        .flex_col()
                        .gap_1p5()
                        .child(
                            div()
                                .type_role(TypeRole::Secondary)
                                .text_color(rgb(p.danger))
                                .child(err),
                        )
                        .child(
                            ghost_button(("fk-target-retry", fk_id), "Retry", Some(IconName::RefreshCw))
                                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                    this.fetch_target_columns(
                                        retry_tbl.clone(),
                                        Some(fk_id),
                                        cx,
                                    );
                                })),
                        )
                        .into_any_element()
                }
                Some(TargetColumnsState::Ready(cols)) if cols.is_empty() => div()
                    .w(px(210.))
                    .px_2()
                    .py_1p5()
                    .type_role(TypeRole::Secondary)
                    .text_color(rgb(p.muted))
                    .child("No columns found")
                    .into_any_element(),
                Some(TargetColumnsState::Ready(cols)) => div()
                    .id(("fk-ref-cols-list", fk_id))
                    .w(px(230.))
                    .max_h(px(POPOVER_LIST_MAX_HEIGHT))
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .children(cols.into_iter().enumerate().map(|(ci, c)| {
                        let checked = selected_ref_cols.iter().any(|s| s == &c.name);
                        let col_name = c.name.clone();
                        let tbl_for_click = ref_table_name.clone();
                        div()
                            .id(("fk-ref-col-opt", ci))
                            .flex()
                            .items_center()
                            .gap_2()
                            .px_2()
                            .py_1()
                            .corner_sm()
                            .cursor_pointer()
                            .hover(|d| d.bg(rgb(p.hover)))
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                let mut next = this
                                    .state
                                    .foreign_keys
                                    .iter()
                                    .find(|x| x.id == fk_id)
                                    .map(|x| x.referenced_columns.clone())
                                    .unwrap_or_default();
                                toggle_column_in_list(&mut next, &col_name);
                                this.state
                                    .set_fk_target(fk_id, tbl_for_click.clone(), next);
                                this.commit_status = None;
                                this.sync_dirty(cx);
                                cx.notify();
                            }))
                            .child(checkbox_mark(checked, false, p))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .font_family(mono.clone())
                                    .type_role(TypeRole::Body)
                                    .child(c.name),
                            )
                            .when(!c.data_type.is_empty(), |d| {
                                d.child(
                                    div()
                                        .flex_none()
                                        .font_family(mono.clone())
                                        .type_role(TypeRole::Micro)
                                        .text_color(rgb(p.muted))
                                        .child(c.data_type),
                                )
                            })
                            .when(c.is_primary_key, |d| {
                                d.child(
                                    div()
                                        .px_1()
                                        .corner_sm()
                                        .bg(rgb(p.selected))
                                        .type_role(TypeRole::Micro)
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(p.warning))
                                        .child("PK"),
                                )
                            })
                    }))
                    .into_any_element(),
            };

            Popover::new(("fk-ref-cols-pop", fk_id))
                .anchor(Anchor::TopLeft)
                .open(cols_open)
                .on_open_change(move |is_open, _, cx| {
                    weak_cols
                        .update(cx, |this, cx| {
                            if *is_open {
                                this.commit_active_edit(cx);
                                this.active_popover = Some(ActivePopover::FkTargetColumns(fk_id));
                                if !this.target_columns.contains_key(&target_table_for_fetch) {
                                    this.fetch_target_columns(
                                        target_table_for_fetch.clone(),
                                        Some(fk_id),
                                        cx,
                                    );
                                }
                            } else if this.active_popover
                                == Some(ActivePopover::FkTargetColumns(fk_id))
                            {
                                this.active_popover = None;
                            }
                            cx.notify();
                        })
                        .ok();
                })
                .trigger(cols_btn)
                .trigger_style(StyleRefinement::default().flex_1().min_w_0())
                .map(|pop| popover_frame(pop, cx))
                .child(popover_body)
                .into_any_element()
        };

        let min_h = row_min_height(mono_font_size(cx));
        grid_cell_shell(("fk-refs", fk_id), false, false, min_h, p)
            .flex_1()
            .min_w_0()
            .px_1()
            .gap_1()
            .child(table_picker)
            .child(cols_picker)
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn render_fk_action_cell(
        &self,
        id: (&'static str, u64),
        fk_id: u64,
        is_delete: bool,
        current: FkAction,
        editable: bool,
        dropped: bool,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let min_h = row_min_height(mono_font_size(cx));
        let cell = grid_cell_shell(id, false, false, min_h, p)
            .flex_none()
            .w(px(110.));

        if !editable {
            return cell
                .child(
                    div()
                        .px_1p5()
                        .py_0p5()
                        .corner_sm()
                        .bg(rgb(p.tabbar))
                        .border_1()
                        .border_color(rgb(p.border))
                        .type_role(TypeRole::Micro)
                        .when(dropped, |d| d.line_through().text_color(rgb(p.muted)))
                        .when(!dropped, |d| d.text_color(rgb(p.text)))
                        .child(current.as_sql()),
                )
                .into_any_element();
        }

        let pop_variant = if is_delete {
            ActivePopover::FkOnDelete(fk_id)
        } else {
            ActivePopover::FkOnUpdate(fk_id)
        };
        let open = self.active_popover == Some(pop_variant);
        let weak = cx.entity().downgrade();
        let trigger = MantaButton::new((
            if is_delete { "fk-del-btn" } else { "fk-upd-btn" },
            fk_id,
        ))
        .label(current.as_sql())
        .dropdown_caret(true)
        .ghost()
        .min_w_0()
        .flex_shrink(1.)
        .w_full();

        cell.px_1()
            .child(
                Popover::new((
                    if is_delete { "fk-del-pop" } else { "fk-upd-pop" },
                    fk_id,
                ))
                .anchor(Anchor::TopLeft)
                .open(open)
                .on_open_change(move |is_open, _, cx| {
                    weak.update(cx, |this, cx| {
                        if *is_open {
                            this.commit_active_edit(cx);
                            this.active_popover = Some(pop_variant);
                        } else if this.active_popover == Some(pop_variant) {
                            this.active_popover = None;
                        }
                        cx.notify();
                    })
                    .ok();
                })
                .trigger(trigger)
                .trigger_style(StyleRefinement::default().w_full().min_w_0())
                .map(|pop| popover_frame(pop, cx))
                .child(
                    div()
                        .w(px(150.))
                        .flex()
                        .flex_col()
                        .children(FkAction::ALL.into_iter().enumerate().map(|(ai, act)| {
                            let selected = act == current;
                            div()
                                .id((
                                    if is_delete {
                                        "fk-del-opt"
                                    } else {
                                        "fk-upd-opt"
                                    },
                                    fk_id * 10 + ai as u64,
                                ))
                                .flex()
                                .items_center()
                                .justify_between()
                                .px_2()
                                .py_1()
                                .corner_sm()
                                .type_role(TypeRole::Body)
                                .cursor_pointer()
                                .when(selected, |d| d.bg(rgb(p.selected)))
                                .hover(|d| d.bg(rgb(p.hover)))
                                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                    if is_delete {
                                        this.state.set_fk_on_delete(fk_id, act);
                                    } else {
                                        this.state.set_fk_on_update(fk_id, act);
                                    }
                                    this.active_popover = None;
                                    this.commit_status = None;
                                    this.sync_dirty(cx);
                                    cx.notify();
                                }))
                                .child(act.as_sql())
                                .when(selected, |d| {
                                    d.child(
                                        Icon::new(IconName::Check)
                                            .size_3()
                                            .text_color(rgb(p.accent)),
                                    )
                                })
                        })),
                ),
            )
            .into_any_element()
    }

    fn render_ddl_tab(&self, p: &Palette, cx: &mut Context<Self>) -> Div {
        let ddl = build_live_create_ddl(&self.state);
        let copy_ddl = ddl.clone();
        let copied = self.copied_kind == Some(CopiedKind::Ddl);
        let caption = if self.state.is_create() {
            "Live CREATE TABLE preview"
        } else {
            "Reconstructed from metadata"
        };

        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .type_role(TypeRole::Secondary)
                            .text_color(rgb(p.muted))
                            .child(caption),
                    )
                    .child(self.render_copy_button(
                        "structure-copy-ddl",
                        "Copy DDL",
                        copied,
                        copy_ddl,
                        CopiedKind::Ddl,
                        p,
                        cx,
                    )),
            )
            .child(
                div()
                    .id("structure-ddl-box")
                    .p_3()
                    .corner_md()
                    .bg(rgb(p.bg))
                    .border_1()
                    .border_color(rgb(p.border))
                    .overflow_x_scroll()
                    .font_family(mono_font(cx))
                    .text_size(px(mono_font_size(cx)))
                    .text_color(rgb(p.text))
                    .child(div().whitespace_nowrap().child(highlighted_sql(ddl, cx))),
            )
    }

    fn render_preview_drawer(
        &self,
        p: &Palette,
        compiled: &Result<CompiledDdl, Vec<ValidationIssue>>,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        if !self.show_preview {
            return None;
        }
        if !self.state.is_create() && self.state.summary().is_empty() {
            return None;
        }

        let body = match compiled {
            Ok(ddl) => {
                let copy_sql = ddl.sql.clone();
                let copied = self.copied_kind == Some(CopiedKind::PreviewSql);
                div()
                    .flex()
                    .flex_col()
                    .gap_1p5()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .type_role(TypeRole::Secondary)
                                    .text_color(rgb(p.muted))
                                    .child(ddl.note),
                            )
                            .child(
                                self.render_copy_button(
                                    "structure-copy-preview-sql",
                                    "Copy SQL",
                                    copied,
                                    copy_sql,
                                    CopiedKind::PreviewSql,
                                    p,
                                    cx,
                                )
                                .flex_none(),
                            ),
                    )
                    .child(
                        div()
                            .id("structure-preview-sql-scroll")
                            .max_h(px(PREVIEW_MAX_HEIGHT))
                            .overflow_y_scroll()
                            .overflow_x_scroll()
                            .font_family(mono_font(cx))
                            .text_size(px(mono_font_size(cx)))
                            .text_color(rgb(p.text))
                            .child(
                                div()
                                    .whitespace_nowrap()
                                    .child(highlighted_sql(ddl.sql.clone(), cx)),
                            ),
                    )
            }
            Err(issues) => div()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .type_role(TypeRole::Secondary)
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(p.danger))
                        .child("Resolve validation issues to generate SQL:"),
                )
                .children(issues.iter().map(|iss| {
                    div()
                        .type_role(TypeRole::Secondary)
                        .text_color(rgb(p.danger))
                        .child(format!("• {}", iss.message))
                })),
        };

        Some(
            div()
                .flex_none()
                .px(px(14.))
                .py_2()
                .bg(rgb(p.bg))
                .border_t_1()
                .border_color(rgb(p.border))
                .child(body),
        )
    }

    fn render_footer(
        &self,
        p: &Palette,
        issues: &[ValidationIssue],
        compiled: &Result<CompiledDdl, Vec<ValidationIssue>>,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let summary = self.state.summary();
        let is_create = self.state.is_create();
        let show_footer =
            is_create || !summary.is_empty() || self.committing || self.commit_status.is_some();
        if !show_footer {
            return None;
        }

        let read_only = self.is_read_only();
        let confirming_drop = !self.committing
            && matches!(compiled, Ok(c) if self.drop_confirm_sql.as_deref() == Some(c.sql.as_str()));
        let (pill_fg, pill_bg, pill_border) = staged_pill_colors(p, p.tabbar);
        let count_total = summary.total();
        let breakdown = format_change_breakdown(summary);

        let left_summary = div()
            .flex()
            .flex_1()
            .min_w_0()
            .overflow_hidden()
            .items_center()
            .gap_2()
            .when(!is_create && count_total > 0, |d| {
                d.child(
                    div()
                        .flex_none()
                        .px_2()
                        .py_0p5()
                        .rounded_full()
                        .bg(rgb(pill_bg))
                        .border_1()
                        .border_color(with_alpha(pill_border, p.staged_border_alpha))
                        .type_role(TypeRole::Micro)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(pill_fg))
                        .child(format!(
                            "{count_total} staged {}",
                            if count_total == 1 {
                                "change"
                            } else {
                                "changes"
                            }
                        )),
                )
                .when(!breakdown.is_empty(), |d| {
                    d.child(
                        div()
                            .min_w_0()
                            .truncate()
                            .type_role(TypeRole::Secondary)
                            .text_color(rgb(p.muted))
                            .child(breakdown),
                    )
                })
            })
            .when(self.committing, |d| {
                d.child(
                    div()
                        .type_role(TypeRole::Secondary)
                        .text_color(rgb(p.muted))
                        .child(if is_create {
                            "Creating table…"
                        } else {
                            "Committing schema changes…"
                        }),
                )
            })
            .when(!self.committing, |d| {
                if confirming_drop {
                    d.child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .min_w_0()
                            .type_role(TypeRole::Secondary)
                            .text_color(rgb(p.danger))
                            .child(Icon::new(IconName::TriangleAlert).size_3().flex_none())
                            .child(div().min_w_0().truncate().child(drop_warning(summary))),
                    )
                } else if let Some(status) = &self.commit_status {
                    match status {
                        CommitStatus::Done(msg) => d.child(
                            div()
                                .flex()
                                .items_center()
                                .gap_1()
                                .min_w_0()
                                .type_role(TypeRole::Secondary)
                                .text_color(rgb(p.success))
                                .child(Icon::new(IconName::Check).size_3().flex_none())
                                .child(div().min_w_0().truncate().child(msg.clone())),
                        ),
                        CommitStatus::Cancelled => d.child(
                            div()
                                .type_role(TypeRole::Secondary)
                                .text_color(rgb(p.muted))
                                .child("Commit cancelled — staged changes kept"),
                        ),
                        CommitStatus::Failed(_) => d,
                    }
                } else if let Some(first) = issues.first() {
                    let untouched_create_name = is_create
                        && !self.create_name_touched
                        && first.target == ValidationTarget::Header
                        && issues.len() == 1;
                    let color = if untouched_create_name {
                        p.warning
                    } else {
                        p.danger
                    };
                    d.child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .min_w_0()
                            .type_role(TypeRole::Secondary)
                            .text_color(rgb(color))
                            .child(Icon::new(IconName::CircleAlert).size_3().flex_none())
                            .child(div().min_w_0().truncate().child(first.message.clone())),
                    )
                } else {
                    d
                }
            });

        let preview_disabled = self.committing || (!is_create && summary.is_empty());
        let commit_disabled_reason = if let Some(reason) = self.read_only_reason() {
            Some(reason.to_string())
        } else if !is_create && summary.is_empty() {
            Some("No staged changes".to_string())
        } else {
            issues.first().map(|i| i.message.clone())
        };

        let commit_blocked = read_only || commit_disabled_reason.is_some();
        let primary_label = if self.committing {
            "Cancel".to_string()
        } else if is_create {
            "Create Table".to_string()
        } else if confirming_drop {
            "Drop and commit".to_string()
        } else if summary.dropped() > 0 {
            format!("Commit ({} drops)", summary.dropped())
        } else {
            "Commit".to_string()
        };
        let (actions_in_menu, primary_in_menu) = footer_folds(self.view_width_px());
        let committing = self.committing;
        let show_preview = self.show_preview;
        let can_discard = !is_create && !summary.is_empty();
        let weak_more = cx.entity().downgrade();
        let more_menu = icon_button("structure-footer-more", IconName::Ellipsis, "More actions")
            .size(ButtonSize::IconSm)
            .flex_none()
            .dropdown_menu_with_anchor(Anchor::TopRight, move |mut menu, _, _| {
                if primary_in_menu {
                    let w = weak_more.clone();
                    menu = menu.item(
                        MenuItem::new(primary_label.clone())
                            .disabled(!committing && commit_blocked)
                            .on_click(move |_, _, cx| {
                                w.update(cx, |this, cx| {
                                    if this.committing {
                                        this.cancel_commit(cx)
                                    } else {
                                        this.commit(cx)
                                    }
                                })
                                .ok();
                            }),
                    );
                }
                let w = weak_more.clone();
                menu = menu.item(
                    MenuItem::new("Preview SQL")
                        .checked(show_preview)
                        .disabled(preview_disabled)
                        .on_click(move |_, _, cx| {
                            w.update(cx, |this, cx| {
                                this.commit_active_edit(cx);
                                this.show_preview = !this.show_preview;
                                cx.notify();
                            })
                            .ok();
                        }),
                );
                if can_discard {
                    let w = weak_more.clone();
                    menu = menu.item(
                        MenuItem::new("Discard")
                            .disabled(committing)
                            .on_click(move |_, window, cx| {
                                w.update(cx, |this, cx| this.discard(window, cx)).ok();
                            }),
                    );
                }
                menu
            });

        let primary_action: AnyElement = if self.committing {
            danger_button("structure-cancel", "Cancel", Some(IconName::X))
                .size(ButtonSize::Compact)
                .flex_none()
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    this.cancel_commit(cx);
                }))
                .into_any_element()
        } else {
            let drops = summary.dropped();
            let btn = if is_create {
                primary_button("structure-commit", "Create Table", None)
            } else if confirming_drop {
                MantaButton::new("structure-commit")
                    .label("Drop and commit")
                    .danger()
            } else if drops > 0 {
                MantaButton::new("structure-commit")
                    .label(format!(
                        "Commit ({drops} {})",
                        if drops == 1 { "drop" } else { "drops" }
                    ))
                    .danger()
            } else {
                primary_button("structure-commit", "Commit", None)
            };
            btn.size(ButtonSize::Compact)
                .flex_none()
                .disabled(read_only || commit_disabled_reason.is_some())
                .when_some(commit_disabled_reason, |b, reason| b.tooltip(reason))
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    this.commit(cx);
                }))
                .into_any_element()
        };

        let error_banner = match &self.commit_status {
            Some(CommitStatus::Failed(err)) => {
                let err_copy = err.clone();
                let copied = self.copied_kind == Some(CopiedKind::Error);
                Some(
                    div()
                        .id("structure-commit-error")
                        .max_h(px(110.))
                        .overflow_y_scroll()
                        .px(px(14.))
                        .py_2()
                        .bg(rgb(composite(p.danger, ERROR_BANNER_BG_ALPHA, p.panel)))
                        .border_t_1()
                        .border_color(with_alpha(p.danger, 0.4))
                        .flex()
                        .items_start()
                        .gap_2()
                        .child(
                            Icon::new(IconName::TriangleAlert)
                                .size_3p5()
                                .flex_none()
                                .mt(px(1.))
                                .text_color(rgb(p.danger)),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .type_role(TypeRole::Secondary)
                                .text_color(rgb(p.danger))
                                .child(err.clone()),
                        )
                        .child(
                            self.render_copy_button(
                                "structure-copy-error",
                                "Copy",
                                copied,
                                err_copy,
                                CopiedKind::Error,
                                p,
                                cx,
                            )
                            .flex_none(),
                        ),
                )
            }
            _ => None,
        };

        let preview_drawer = self.render_preview_drawer(p, compiled, cx);

        Some(
            div()
                .flex()
                .flex_none()
                .flex_col()
                .children(preview_drawer)
                .children(error_banner)
                .child(
                    pane_footer_frame(p)
                        .overflow_hidden()
                        .justify_between()
                        .child(left_summary)
                        .child(
                            div()
                                .flex()
                                .flex_none()
                                .items_center()
                                .gap_1p5()
                                .when(actions_in_menu, |d| d.child(more_menu))
                                .when(!actions_in_menu, |d| d.child(
                                    MantaButton::new("structure-preview-toggle")
                                        .label(if self.show_preview {
                                            "Hide SQL"
                                        } else {
                                            "Preview SQL"
                                        })
                                        .outline()
                                        .size(ButtonSize::Compact)
                                        .selected(self.show_preview)
                                        .disabled(preview_disabled)
                                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                            this.commit_active_edit(cx);
                                            this.show_preview = !this.show_preview;
                                            cx.notify();
                                        })),
                                ))
                                .when(!actions_in_menu && can_discard, |d| {
                                    d.child(
                                        ghost_button("structure-discard", "Discard", None)
                                            .size(ButtonSize::Compact)
                                            .disabled(self.committing)
                                            .on_click(cx.listener(
                                                |this, _: &ClickEvent, window, cx| {
                                                    this.discard(window, cx);
                                                },
                                            )),
                                    )
                                })
                                .when(confirming_drop, |d| {
                                    d.child(
                                        ghost_button("structure-drop-keep", "Keep", None)
                                            .size(ButtonSize::Compact)
                                            .flex_none()
                                            .tooltip("Don't drop; keep editing")
                                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                                this.drop_confirm_sql = None;
                                                cx.notify();
                                            })),
                                    )
                                })
                                .when(!primary_in_menu, |d| d.child(primary_action)),
                        ),
                ),
        )
    }
}

impl Render for StructureEditor {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette(cx);
        let issues = self.state.validate();
        let compiled = build_ddl(&self.state);

        let body_content = match self.state.active_tab {
            SubTab::Columns => self.render_columns_tab(&p, &issues, cx),
            SubTab::Indexes => self.render_indexes_tab(&p, &issues, cx),
            SubTab::ForeignKeys => self.render_foreign_keys_tab(&p, &issues, cx),
            SubTab::Ddl => self.render_ddl_tab(&p, cx),
        };

        div()
            .id("structure-editor-root")
            .track_focus(&self.root_focus)
            .size_full()
            .flex()
            .flex_col()
            .relative()
            .bg(rgb(p.panel))
            .text_color(rgb(p.text))
            .child(crate::views::data_grid::width_probe(
                self.view_width.clone(),
                cx.entity().downgrade(),
            ))
            .when(self.create_header_in_strip(), |d| {
                d.child(
                    sub_strip_frame(&p)
                        .min_w_0()
                        .h_auto()
                        .min_h(ui_rem(SUB_STRIP_HEIGHT))
                        .py_1()
                        .child(self.render_create_header(&p, &issues, cx)),
                )
            })
            .child(self.render_subtab_bar(&p, cx))
            .children(self.render_sqlite_banner(&p, cx))
            .child(
                div()
                    .id("structure-editor-body")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .px_4()
                    .py_3()
                    .child(body_content),
            )
            .children(self.render_footer(&p, &issues, &compiled, cx))
    }
}

// ---------------------------------------------------------------------------
// Shared visual helpers
// ---------------------------------------------------------------------------

fn header_cell(label: &'static str, last: bool, p: &Palette) -> Stateful<Div> {
    header_cell_with_lock(label, false, "", p).when(last, |d| d.border_r_0())
}

fn header_cell_with_lock(
    label: &'static str,
    locked: bool,
    tooltip_text: &'static str,
    p: &Palette,
) -> Stateful<Div> {
    let id = if label.is_empty() {
        SharedString::from("structure-th-actions")
    } else {
        SharedString::from(format!("structure-th-{label}"))
    };
    div()
        .id(id)
        .flex()
        .items_center()
        .gap_1()
        .px_2p5()
        .py_1p5()
        .border_r_1()
        .border_color(rgb(p.grid_line))
        .child(div().min_w_0().truncate().child(label))
        .when(locked, |d| {
            d.tooltip(move |window, cx| tooltip_sized(Tooltip::new(tooltip_text)).build(window, cx))
                .child(
                    Icon::new(IconName::Lock)
                        .size(px(10.))
                        .flex_none()
                        .text_color(rgb(p.muted)),
                )
        })
}

fn table_frame(p: &Palette, header: Div, rows: Vec<AnyElement>, empty_text: &'static str) -> Div {
    let is_empty = rows.is_empty();
    div()
        .flex()
        .flex_col()
        .w_full()
        .min_w_0()
        .corner_md()
        .border_1()
        .border_color(rgb(p.border))
        .overflow_hidden()
        .bg(rgb(p.panel))
        .child(header)
        .children(rows)
        .when(is_empty, |d| {
            d.child(
                div()
                    .px_3()
                    .py_3()
                    .type_role(TypeRole::Secondary)
                    .text_color(rgb(p.muted))
                    .child(empty_text),
            )
        })
}

fn row_container(
    id: (&'static str, u64),
    index: usize,
    state: RowState,
    invalid: bool,
    min_h: f32,
    p: &Palette,
) -> Stateful<Div> {
    let mut row = div()
        .id(id)
        .relative()
        .flex()
        .items_center()
        .w_full()
        .min_w_0()
        .min_h(px(min_h))
        .border_b_1()
        .border_color(rgb(p.grid_line));

    row = match state {
        RowState::Added => row
            .bg(rgb(composite(p.success, ADDED_BG_ALPHA, p.panel)))
            .hover(|s| s.bg(rgb(composite(p.success, ADDED_HOVER_ALPHA, p.panel))))
            .child(
                div()
                    .absolute()
                    .left_0()
                    .top_0()
                    .bottom_0()
                    .w(px(3.))
                    .bg(rgb(p.success)),
            ),
        RowState::Dropped => row
            .bg(rgb(composite(p.danger, 0.10, p.panel)))
            .child(
                div()
                    .absolute()
                    .left_0()
                    .top_0()
                    .bottom_0()
                    .w(px(3.))
                    .bg(rgb(p.danger)),
            ),
        RowState::Modified | RowState::Unchanged => row
            .when(row_is_zebra(index), |d| d.bg(rgb(p.zebra)))
            .hover(|s| s.bg(rgb(p.hover))),
    };

    if invalid {
        row = row.child(
            div()
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .border_1()
                .border_color(with_alpha(p.danger, 0.65)),
        );
    }

    row
}

fn grid_cell_shell(
    id: (&'static str, u64),
    staged: bool,
    last: bool,
    min_h: f32,
    p: &Palette,
) -> Stateful<Div> {
    div()
        .id(id)
        .relative()
        .flex()
        .items_center()
        .h_full()
        .min_h(px(min_h))
        .px_2p5()
        .py_1()
        .when(!last, |d| d.border_r_1().border_color(rgb(p.grid_line)))
        .when(staged, |d| {
            d.bg(with_alpha(p.staged, p.staged_bg_alpha)).child(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full()
                    .border_1()
                    .border_color(with_alpha(p.staged, p.staged_border_alpha)),
            )
        })
}

fn render_validation_strip(messages: &[String], p: &Palette) -> Div {
    div()
        .flex()
        .items_center()
        .gap_1p5()
        .px_3()
        .py_1()
        .bg(rgb(composite(p.danger, 0.08, p.panel)))
        .border_b_1()
        .border_color(rgb(p.grid_line))
        .type_role(TypeRole::Secondary)
        .text_color(rgb(p.danger))
        .child(Icon::new(IconName::CircleAlert).size_3().flex_none())
        .child(div().flex_1().min_w_0().child(messages.join(" · ")))
}

fn checkbox_mark(checked: bool, locked: bool, p: &Palette) -> Div {
    div()
        .flex_none()
        .size(px(14.))
        .corner_sm()
        .border(px(1.5))
        .flex()
        .items_center()
        .justify_center()
        .when(locked, |d| d.opacity(0.45))
        .when(checked, |d| {
            d.border_color(rgb(p.accent_fill))
                .bg(rgb(p.accent_fill))
                .child(
                    Icon::new(IconName::Check)
                        .size(px(10.))
                        .text_color(rgb(p.on_accent)),
                )
        })
        .when(!checked, |d| {
            d.border_color(rgb(p.muted)).bg(rgb(p.bg))
        })
}

fn render_checkbox(
    id: (&'static str, u64),
    checked: bool,
    locked_reason: Option<&'static str>,
    p: &Palette,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let locked = locked_reason.is_some();
    div()
        .id(id)
        .p_1()
        .corner_sm()
        .flex()
        .items_center()
        .justify_center()
        .when(locked, |d| d.cursor_not_allowed())
        .when(!locked, |d| {
            d.cursor_pointer()
                .hover(|s| s.bg(with_alpha(p.hover, 0.8)))
                .on_click(on_click)
        })
        .when_some(locked_reason, |d, reason| {
            d.tooltip(move |window, cx| tooltip_sized(Tooltip::new(reason)).build(window, cx))
        })
        .child(checkbox_mark(checked, locked, p))
}

impl StructureEditor {
    #[allow(clippy::too_many_arguments)]
    fn render_copy_button(
        &self,
        id: &'static str,
        label: &'static str,
        copied: bool,
        text: String,
        kind: CopiedKind,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> MantaButton {
        ghost_button(
            id,
            if copied { "Copied" } else { label },
            Some(if copied {
                IconName::Check
            } else {
                IconName::Copy
            }),
        )
        .when(copied, |b| b.text_color(rgb(p.success)))
        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
            this.copy_with_feedback(text.clone(), kind, cx);
        }))
    }

    #[allow(clippy::too_many_arguments)]
    fn render_column_picker_cell(
        &self,
        cell_id: (&'static str, u64),
        btn_id: (&'static str, u64),
        pop_id: (&'static str, u64),
        list_id: (&'static str, u64),
        popover_kind: ActivePopover,
        editable: bool,
        dropped: bool,
        placeholder: &'static str,
        selected_cols: &[String],
        all_cols: &[String],
        p: &Palette,
        mono: SharedString,
        on_toggle: impl Fn(&str, &mut StructureEditor, &mut Context<StructureEditor>) + 'static,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let cols_text = selected_cols.join(", ");
        let min_h = row_min_height(mono_font_size(cx));
        if !editable {
            return grid_cell_shell(cell_id, false, false, min_h, p)
                .flex_1()
                .min_w_0()
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .when(dropped, |d| d.line_through().text_color(rgb(p.muted)))
                        .child(if cols_text.is_empty() {
                            "—".to_string()
                        } else {
                            cols_text
                        }),
                )
                .into_any_element();
        }
        let weak = cx.entity().downgrade();
        let open = self.active_popover == Some(popover_kind);
        let label = if cols_text.is_empty() {
            placeholder.to_string()
        } else {
            cols_text
        };
        let trigger = MantaButton::new(btn_id)
            .label(label)
            .dropdown_caret(true)
            .ghost()
            .min_w_0()
            .flex_shrink(1.)
            .w_full();
        let selected_owned = selected_cols.to_vec();
        let all_owned = all_cols.to_vec();
        grid_cell_shell(cell_id, false, false, min_h, p)
            .flex_1()
            .min_w_0()
            .px_1()
            .child(
                Popover::new(pop_id)
                    .anchor(Anchor::TopLeft)
                    .open(open)
                    .on_open_change(move |is_open, _, cx| {
                        weak.update(cx, |this, cx| {
                            if *is_open {
                                this.commit_active_edit(cx);
                                this.active_popover = Some(popover_kind);
                            } else if this.active_popover == Some(popover_kind) {
                                this.active_popover = None;
                            }
                            cx.notify();
                        })
                        .ok();
                    })
                    .trigger(trigger)
                    .trigger_style(StyleRefinement::default().w_full().min_w_0())
                    .map(|pop| popover_frame(pop, cx))
                    .child(render_column_checklist(
                        list_id,
                        &all_owned,
                        &selected_owned,
                        p,
                        mono,
                        on_toggle,
                        cx,
                    )),
            )
            .into_any_element()
    }
}

fn render_row_error_icon(
    id: (&'static str, u64),
    row_issues: &[String],
    p: &Palette,
) -> Option<Stateful<Div>> {
    if row_issues.is_empty() {
        return None;
    }
    let tip = row_issues.join(" ");
    Some(
        div()
            .id(id)
            .flex_none()
            .text_color(rgb(p.danger))
            .tooltip(move |window, cx| tooltip_sized(Tooltip::new(tip.clone())).build(window, cx))
            .child(Icon::new(IconName::TriangleAlert).size_3()),
    )
}

fn render_drop_action_button(
    id: (&'static str, u64),
    is_added: bool,
    is_dropped: bool,
    disabled: bool,
    tips: (&'static str, &'static str, &'static str),
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let (icon, tip) = if is_added {
        (IconName::X, tips.0)
    } else if is_dropped {
        (IconName::RotateCcw, tips.1)
    } else {
        (IconName::Trash, tips.2)
    };
    icon_button(id, icon, tip)
        .size(ButtonSize::IconSm)
        .disabled(disabled)
        .on_click(on_click)
        .into_any_element()
}

fn render_locked_icon(
    id: (&'static str, u64),
    tip: &'static str,
    p: &Palette,
) -> AnyElement {
    div()
        .id(id)
        .flex_none()
        .opacity(0.6)
        .text_color(rgb(p.muted))
        .tooltip(move |window, cx| tooltip_sized(Tooltip::new(tip)).build(window, cx))
        .child(Icon::new(IconName::Lock).size_3())
        .into_any_element()
}

fn wrap_row_with_issues(
    row_el: Stateful<Div>,
    row_issues: &[String],
    p: &Palette,
) -> AnyElement {
    if row_issues.is_empty() {
        row_el.into_any_element()
    } else {
        div()
            .flex()
            .flex_col()
            .child(row_el)
            .child(render_validation_strip(row_issues, p))
            .into_any_element()
    }
}

fn render_pk_badge(id: (&'static str, u64), tooltip_text: &'static str, p: &Palette) -> Stateful<Div> {
    div()
        .id(id)
        .px_1p5()
        .py(px(1.))
        .corner_sm()
        .bg(rgb(p.selected))
        .border_1()
        .border_color(rgb(p.border))
        .type_role(TypeRole::Micro)
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(p.warning))
        .tooltip(move |window, cx| tooltip_sized(Tooltip::new(tooltip_text)).build(window, cx))
        .child("PK")
}

fn render_column_checklist(
    id: (&'static str, u64),
    columns: &[String],
    selected: &[String],
    p: &Palette,
    mono: SharedString,
    on_toggle: impl Fn(&str, &mut StructureEditor, &mut Context<StructureEditor>) + 'static,
    cx: &mut Context<StructureEditor>,
) -> AnyElement {
    if columns.is_empty() {
        return div()
            .w(px(200.))
            .px_2()
            .py_1p5()
            .type_role(TypeRole::Secondary)
            .text_color(rgb(p.muted))
            .child("Add at least one named column first")
            .into_any_element();
    }
    let on_toggle = Arc::new(on_toggle);
    div()
        .id(id)
        .w(px(220.))
        .max_h(px(POPOVER_LIST_MAX_HEIGHT))
        .overflow_y_scroll()
        .flex()
        .flex_col()
        .children(columns.iter().enumerate().map(|(ci, col_name)| {
            let is_checked = selected.iter().any(|s| s == col_name);
            let name_owned = col_name.clone();
            let toggle = on_toggle.clone();
            div()
                .id(("col-chk-opt", id.1 * 1000 + ci as u64))
                .flex()
                .items_center()
                .gap_2()
                .px_2()
                .py_1()
                .corner_sm()
                .cursor_pointer()
                .hover(|d| d.bg(rgb(p.hover)))
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    toggle(&name_owned, this, cx);
                }))
                .child(checkbox_mark(is_checked, false, p))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .font_family(mono.clone())
                        .type_role(TypeRole::Body)
                        .child(col_name.clone()),
                )
        }))
        .into_any_element()
}

// ---------------------------------------------------------------------------
// Pure helpers (unit-tested below)
// ---------------------------------------------------------------------------

fn normalize_schemas(available: Vec<String>, default_schema: Option<&str>) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut push_unique = |s: &str| {
        let trimmed = s.trim();
        if !trimmed.is_empty() && seen.insert(trimmed.to_string()) {
            out.push(trimmed.to_string());
        }
    };
    if let Some(def) = default_schema {
        push_unique(def);
    }
    push_unique("public");
    for s in available {
        push_unique(&s);
    }
    out
}

fn can_edit_col_field(
    state: &SchemaEditorState,
    col_id: u64,
    field: ColField,
    access: AccessMode,
) -> bool {
    if state.is_read_only(access) {
        return false;
    }
    let Some(col) = state.columns.iter().find(|c| c.id == col_id) else {
        return false;
    };
    if col.dropped {
        return false;
    }
    match field {
        ColField::Name => col.original.is_none() || state.capabilities().can_rename_column,
        ColField::Type | ColField::Default => state.can_edit_column_def(col_id),
    }
}

fn editable_column_fields(
    state: &SchemaEditorState,
    col_id: u64,
    access: AccessMode,
) -> Vec<ColField> {
    [ColField::Name, ColField::Type, ColField::Default]
        .into_iter()
        .filter(|&field| can_edit_col_field(state, col_id, field, access))
        .collect()
}

fn next_editable_field(
    fields: &[ColField],
    current: ColField,
    backwards: bool,
) -> Option<ColField> {
    let pos = fields.iter().position(|&f| f == current)?;
    if backwards {
        pos.checked_sub(1).and_then(|i| fields.get(i).copied())
    } else {
        fields.get(pos + 1).copied()
    }
}

fn adjacent_column_target(
    state: &SchemaEditorState,
    current_id: u64,
    backwards: bool,
    access: AccessMode,
) -> Option<EditTarget> {
    let pos = state.columns.iter().position(|c| c.id == current_id)?;
    if backwards {
        for col in state.columns[..pos].iter().rev() {
            let fields = editable_column_fields(state, col.id, access);
            if let Some(&field) = fields.last() {
                return Some(EditTarget::Column { id: col.id, field });
            }
        }
    } else {
        for col in &state.columns[pos + 1..] {
            let fields = editable_column_fields(state, col.id, access);
            if let Some(&field) = fields.first() {
                return Some(EditTarget::Column { id: col.id, field });
            }
        }
    }
    None
}

fn filter_type_presets(engine: EngineKind, query: &str, filter_active: bool) -> Vec<&'static str> {
    let presets = type_presets(engine);
    let q = query.trim().to_ascii_lowercase();
    if !filter_active || q.is_empty() {
        return presets.to_vec();
    }
    presets
        .iter()
        .copied()
        .filter(|p| p.to_ascii_lowercase().contains(&q))
        .collect()
}

fn staged_cell_text_color(p: &Palette) -> u32 {
    let worst_row_tint = composite(p.staged, p.staged_bg_alpha, p.hover);
    if contrast(p.staged_text, worst_row_tint) >= 4.5 {
        p.staged_text
    } else {
        p.text
    }
}

fn staged_pill_colors(p: &Palette, surface: u32) -> (u32, u32, u32) {
    let bg = composite(p.staged, p.staged_bg_alpha, surface);
    let fg = if contrast(p.staged_text, bg) >= 4.5 {
        p.staged_text
    } else {
        p.text
    };
    (fg, bg, p.staged)
}

fn format_change_breakdown(summary: ChangeSummary) -> String {
    let mut parts = Vec::new();
    let adds = summary.added();
    let edits = summary.modified();
    let drops = summary.dropped();
    if adds > 0 {
        parts.push(format!("{adds} {}", if adds == 1 { "add" } else { "adds" }));
    }
    if edits > 0 {
        parts.push(format!(
            "{edits} {}",
            if edits == 1 { "edit" } else { "edits" }
        ));
    }
    if drops > 0 {
        parts.push(format!(
            "{drops} {}",
            if drops == 1 { "drop" } else { "drops" }
        ));
    }
    parts.join(" · ")
}

/// A commit that drops anything waits for a second click on exactly this SQL; staging another
/// change after the first click asks again.
fn needs_drop_confirmation(compiled: &CompiledDdl, confirmed_sql: Option<&str>) -> bool {
    compiled.has_drops && confirmed_sql != Some(compiled.sql.as_str())
}

/// What a drop commit loses, shown while it waits for confirmation.
fn drop_warning(summary: ChangeSummary) -> String {
    let count = |n: usize, one: &str, many: &str| format!("{n} {}", if n == 1 { one } else { many });
    let mut parts = Vec::new();
    match summary.columns_dropped {
        0 => {}
        1 => parts.push("1 column and its data".to_string()),
        n => parts.push(format!("{n} columns and their data")),
    }
    if summary.indexes_dropped > 0 {
        parts.push(count(summary.indexes_dropped, "index", "indexes"));
    }
    if summary.fks_dropped > 0 {
        parts.push(count(summary.fks_dropped, "foreign key", "foreign keys"));
    }
    format!("Drops {}. This can't be undone.", parts.join(", "))
}

fn toggle_column_in_list(list: &mut Vec<String>, column: &str) {
    if let Some(pos) = list.iter().position(|c| c == column) {
        list.remove(pos);
    } else {
        list.push(column.to_string());
    }
}

fn auto_fill_single_pk_target(
    state: &mut SchemaEditorState,
    fk_id: u64,
    table: &str,
    cols: &[TargetColumn],
) {
    let Some(fk) = state.foreign_keys.iter().find(|f| f.id == fk_id) else {
        return;
    };
    if fk.original.is_some()
        || fk.dropped
        || fk.referenced_table != table
        || !fk.referenced_columns.is_empty()
        || fk.columns.len() > 1
    {
        return;
    }
    let pks: Vec<&TargetColumn> = cols.iter().filter(|c| c.is_primary_key).collect();
    if pks.len() == 1 {
        state.set_fk_target(fk_id, table.to_string(), vec![pks[0].name.clone()]);
    }
}

fn auto_lock_reason(state: &SchemaEditorState, col: &ColumnDraft) -> Option<&'static str> {
    if col.is_auto_generated {
        return None;
    }
    let pk_count = state
        .columns
        .iter()
        .filter(|c| !c.dropped && c.is_primary_key)
        .count();
    match state.engine {
        EngineKind::Sqlite => {
            if col.is_primary_key
                && pk_count == 1
                && col.data_type.trim().eq_ignore_ascii_case("integer")
            {
                None
            } else {
                Some("SQLite AUTOINCREMENT requires a single INTEGER PRIMARY KEY column")
            }
        }
        EngineKind::Postgres => {
            let base = col
                .data_type
                .trim()
                .split(['(', ' '])
                .next()
                .unwrap_or("")
                .to_ascii_lowercase();
            if matches!(
                base.as_str(),
                "smallint"
                    | "integer"
                    | "int"
                    | "int2"
                    | "int4"
                    | "int8"
                    | "bigint"
                    | "smallserial"
                    | "serial"
                    | "serial2"
                    | "serial4"
                    | "serial8"
                    | "bigserial"
            ) {
                None
            } else {
                Some("Auto-increment requires an integer column type")
            }
        }
        EngineKind::MySql | EngineKind::MariaDb => {
            let lower = col.data_type.trim().to_ascii_lowercase();
            let base = lower.split(['(', ' ']).next().unwrap_or("");
            if !lower.starts_with("tinyint(1)")
                && matches!(
                    base,
                    "tinyint" | "smallint" | "mediumint" | "int" | "integer" | "bigint"
                )
            {
                None
            } else {
                Some("Auto-increment requires an integer column type")
            }
        }
        _ => Some("Auto-increment is not supported for this engine"),
    }
}

fn committed_object_schema(state: &SchemaEditorState) -> Option<ObjectSchema> {
    let EditorMode::Alter { original } = &state.mode else {
        return None;
    };
    let active_cols: Vec<&ColumnDraft> = state.columns.iter().filter(|c| !c.dropped).collect();
    let renames: Vec<(&str, &str)> = active_cols
        .iter()
        .filter_map(|c| {
            c.original.as_ref().and_then(|orig| {
                let new_name = c.name.trim();
                (orig.name.trim() != new_name).then_some((orig.name.trim(), new_name))
            })
        })
        .collect();

    let remap = |cols: &[String]| -> Vec<String> {
        cols.iter()
            .map(|c| {
                let trimmed = c.trim();
                renames
                    .iter()
                    .find(|(old, _)| {
                        if state
                            .engine
                            .spec()
                            .sql
                            .is_some_and(|s| !s.case_insensitive_unquoted_idents)
                        {
                            *old == trimmed
                        } else {
                            old.eq_ignore_ascii_case(trimmed)
                        }
                    })
                    .map(|(_, new_name)| (*new_name).to_string())
                    .unwrap_or_else(|| trimmed.to_string())
            })
            .collect()
    };

    let columns = active_cols
        .iter()
        .map(|c| ColumnInfo {
            name: c.name.trim().to_string(),
            data_type: c.data_type.trim().to_string(),
            nullable: c.nullable,
            default_value: c
                .default_value
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string),
            is_primary_key: c.is_primary_key,
            is_auto_generated: c.is_auto_generated,
            origin: c.original.as_ref().and_then(|o| o.origin.clone()),
            is_generated: c.is_generated,
            on_update_expr: c.on_update_expr.clone(),
            enum_values: c
                .original
                .as_ref()
                .map(|o| o.enum_values.clone())
                .unwrap_or_default(),
        })
        .collect();

    let indexes = state
        .indexes
        .iter()
        .filter(|i| !i.dropped)
        .map(|i| IndexInfo {
            name: i.name.trim().to_string(),
            columns: if i.original.is_some() {
                remap(&i.columns)
            } else {
                i.columns.clone()
            },
            is_unique: i.is_unique,
            is_primary: i.is_primary,
            constraint_name: i.constraint_name.clone(),
            is_immutable: i.is_immutable,
        })
        .collect();

    let foreign_keys = state
        .foreign_keys
        .iter()
        .filter(|f| !f.dropped)
        .map(|f| ForeignKeyInfo {
            name: (!f.name.trim().is_empty()).then(|| f.name.trim().to_string()),
            columns: if f.original.is_some() {
                remap(&f.columns)
            } else {
                f.columns.clone()
            },
            referenced_table: f.referenced_table.trim().to_string(),
            referenced_columns: f.referenced_columns.clone(),
            referenced_database: f.referenced_database.clone(),
            on_delete: Some(f.on_delete.as_sql().to_string()),
            on_update: Some(f.on_update.as_sql().to_string()),
        })
        .collect();

    Some(ObjectSchema {
        name: original.name.clone(),
        schema: original.schema.clone(),
        kind: original.kind.clone(),
        columns,
        indexes,
        foreign_keys,
    })
}

#[cfg(test)]
mod tests {
    use super::{
        ADDED_BG_ALPHA, ADDED_HOVER_ALPHA, ColField, ERROR_BANNER_BG_ALPHA, EditTarget,
        adjacent_column_target, auto_lock_reason, committed_object_schema, editable_column_fields,
        drop_warning, filter_type_presets, format_change_breakdown, needs_drop_confirmation,
        normalize_schemas, staged_cell_text_color, staged_pill_colors,
    };
    use manta_app::schema_edit::ddl::CompiledDdl;
    use manta_app::schema_edit::{ChangeSummary, SchemaEditorState, type_presets};
    use manta_app::ui::components::composite;
    use manta_app::ui::tokens::{DARK, LIGHT, contrast};
    use manta_core::connection::{AccessMode, EngineKind};
    use manta_core::driver::{ColumnInfo, IndexInfo, ObjectSchema};

    #[test]
    fn staged_colors_meet_wcag_aa_in_both_themes() {
        for (name, p) in [("dark", DARK), ("light", LIGHT)] {
            let fg_cell = staged_cell_text_color(&p);
            for bg_base in [p.panel, p.zebra, p.hover] {
                let tint = composite(p.staged, p.staged_bg_alpha, bg_base);
                let ratio = contrast(fg_cell, tint);
                assert!(
                    ratio >= 4.5,
                    "{name} staged cell contrast on {bg_base:06x}: {ratio}"
                );
                // Locked cells render p.muted text at 1.0 opacity over panel, zebra, and hover.
                let locked_ratio = contrast(p.muted, bg_base);
                assert!(
                    locked_ratio >= 4.5,
                    "{name} locked cell muted contrast on {bg_base:06x}: {locked_ratio}"
                );
            }

            let (pill_fg, pill_bg, _) = staged_pill_colors(&p, p.tabbar);
            let pill_ratio = contrast(pill_fg, pill_bg);
            assert!(pill_ratio >= 4.5, "{name} staged pill contrast: {pill_ratio}");

            let error_bg = composite(p.danger, ERROR_BANNER_BG_ALPHA, p.panel);
            let error_ratio = contrast(p.danger, error_bg);
            assert!(
                error_ratio >= 4.5,
                "{name} error_banner danger contrast on {error_bg:06x}: {error_ratio}"
            );

            for (label, alpha) in [
                ("added_rest", ADDED_BG_ALPHA),
                ("added_hover", ADDED_HOVER_ALPHA),
            ] {
                let added_bg = composite(p.success, alpha, p.panel);
                assert!(
                    contrast(p.text, added_bg) >= 4.5,
                    "{name} {label} text contrast"
                );
                assert!(
                    contrast(p.success, added_bg) >= 4.5,
                    "{name} {label} success contrast"
                );
                let muted_ratio = contrast(p.muted, added_bg);
                assert!(
                    muted_ratio >= 4.5,
                    "{name} {label} muted contrast on {added_bg:06x}: {muted_ratio}"
                );
            }

            let dropped_bg = composite(p.danger, 0.10, p.panel);
            assert!(contrast(p.muted, dropped_bg) >= 4.5);
            assert!(contrast(p.danger, dropped_bg) >= 4.5);
        }
    }

    #[test]
    fn normalize_schemas_includes_public_and_deduplicates() {
        let got = normalize_schemas(
            vec![
                "analytics".into(),
                "public".into(),
                " ".into(),
                "analytics".into(),
            ],
            Some("billing"),
        );
        assert_eq!(got, vec!["billing", "public", "analytics"]);
        assert_eq!(normalize_schemas(Vec::new(), None), vec!["public"]);
    }

    #[test]
    fn filter_type_presets_filters_only_when_active() {
        let all = filter_type_presets(EngineKind::Postgres, "bigint", false);
        assert_eq!(all.len(), type_presets(EngineKind::Postgres).len());

        let filtered = filter_type_presets(EngineKind::Postgres, "var", true);
        assert_eq!(filtered, vec!["varchar(255)"]);

        let empty_q = filter_type_presets(EngineKind::Postgres, "   ", true);
        assert_eq!(empty_q.len(), type_presets(EngineKind::Postgres).len());
    }

    #[test]
    fn editable_fields_respect_sqlite_alter_locks() {
        let schema = ObjectSchema {
            name: "items".into(),
            schema: None,
            kind: "table".into(),
            columns: vec![ColumnInfo {
                name: "id".into(),
                data_type: "INTEGER".into(),
                nullable: false,
                default_value: None,
                is_primary_key: true,
                is_auto_generated: true,
                origin: None,
                is_generated: false,
                on_update_expr: None,
                enum_values: Vec::new(),
            }],
            indexes: Vec::new(),
            foreign_keys: Vec::new(),
        };
        let mut state = SchemaEditorState::new_alter(EngineKind::Sqlite, schema);
        let existing_id = state.columns[0].id;
        let new_id = state.add_column();

        assert_eq!(
            editable_column_fields(&state, existing_id, AccessMode::AutoApprove),
            vec![ColField::Name]
        );
        assert_eq!(
            editable_column_fields(&state, new_id, AccessMode::AutoApprove),
            vec![ColField::Name, ColField::Type, ColField::Default]
        );
        assert!(editable_column_fields(&state, new_id, AccessMode::ReadOnly).is_empty());
        assert_eq!(
            adjacent_column_target(&state, existing_id, false, AccessMode::AutoApprove),
            Some(EditTarget::Column {
                id: new_id,
                field: ColField::Name
            })
        );
    }

    #[test]
    fn format_change_breakdown_pluralizes_cleanly() {
        let mut s = ChangeSummary::default();
        assert_eq!(format_change_breakdown(s), "");
        s.columns_added = 1;
        s.columns_modified = 2;
        s.fks_dropped = 1;
        assert_eq!(format_change_breakdown(s), "1 add · 2 edits · 1 drop");
    }

    #[test]
    fn drop_commit_needs_confirmation_of_the_exact_sql() {
        let compiled = |sql: &str, columns_dropped| CompiledDdl {
            statements: vec![sql.to_string()],
            sql: sql.to_string(),
            transactional: true,
            has_drops: columns_dropped > 0,
            summary: ChangeSummary { columns_dropped, ..ChangeSummary::default() },
            note: "",
        };
        let add = compiled("ALTER TABLE t ADD COLUMN c text;", 0);
        let drop = compiled("ALTER TABLE t DROP COLUMN c;", 1);

        assert!(!needs_drop_confirmation(&add, None));
        assert!(needs_drop_confirmation(&drop, None));
        assert!(!needs_drop_confirmation(&drop, Some("ALTER TABLE t DROP COLUMN c;")));
        // Staging another change after confirming asks again.
        assert!(needs_drop_confirmation(&drop, Some("ALTER TABLE t DROP COLUMN b;")));
    }

    #[test]
    fn drop_warning_names_what_is_lost() {
        let mut s = ChangeSummary { columns_dropped: 1, ..ChangeSummary::default() };
        assert_eq!(
            drop_warning(s),
            "Drops 1 column and its data. This can't be undone."
        );
        s.columns_dropped = 2;
        s.indexes_dropped = 1;
        s.fks_dropped = 1;
        assert_eq!(
            drop_warning(s),
            "Drops 2 columns and their data, 1 index, 1 foreign key. This can't be undone."
        );
        let s = ChangeSummary { indexes_dropped: 2, ..ChangeSummary::default() };
        assert_eq!(drop_warning(s), "Drops 2 indexes. This can't be undone.");
    }

    #[test]
    fn committed_object_schema_remaps_renamed_columns() {
        let schema = ObjectSchema {
            name: "orders".into(),
            schema: Some("public".into()),
            kind: "table".into(),
            columns: vec![ColumnInfo {
                name: "cust_id".into(),
                data_type: "bigint".into(),
                nullable: false,
                default_value: None,
                is_primary_key: false,
                is_auto_generated: false,
                origin: None,
                is_generated: false,
                on_update_expr: None,
                enum_values: Vec::new(),
            }],
            indexes: vec![IndexInfo {
                name: "idx_cust".into(),
                columns: vec!["cust_id".into()],
                is_unique: false,
                is_primary: false,
                constraint_name: None,
                is_immutable: false,
            }],
            foreign_keys: Vec::new(),
        };
        let mut state = SchemaEditorState::new_alter(EngineKind::Postgres, schema);
        let cid = state.columns[0].id;
        state.update_column_name(cid, "customer_id");
        let next = committed_object_schema(&state).expect("alter baseline");
        assert_eq!(next.columns[0].name, "customer_id");
        assert_eq!(next.indexes[0].columns, vec!["customer_id"]);
    }

    #[test]
    fn auto_lock_reason_matches_dialect_rules() {
        let mut sqlite = SchemaEditorState::new_create(EngineKind::Sqlite, None);
        let new_id = sqlite.add_column();
        sqlite.update_column_name(new_id, "seq");
        sqlite.update_column_type(new_id, "INTEGER");
        let col = sqlite.columns.iter().find(|c| c.id == new_id).unwrap();
        assert!(auto_lock_reason(&sqlite, col).is_some());

        let mut pg = SchemaEditorState::new_create(EngineKind::Postgres, Some("public".into()));
        let pg_id = pg.add_column();
        pg.update_column_type(pg_id, "text");
        let pg_col = pg.columns.iter().find(|c| c.id == pg_id).unwrap();
        assert!(auto_lock_reason(&pg, pg_col).is_some());
        pg.update_column_type(pg_id, "bigint");
        let pg_col = pg.columns.iter().find(|c| c.id == pg_id).unwrap();
        assert!(auto_lock_reason(&pg, pg_col).is_none());
    }

    #[test]
    fn embedded_structure_editor_suppresses_standalone_toolbar() {
        assert!(super::EditorChrome::StandaloneTab.shows_standalone_toolbar());
        assert!(!super::EditorChrome::EmbeddedInTable.shows_standalone_toolbar());
    }

    #[test]
    fn row_min_height_scales_with_mono_font_size() {
        assert_eq!(super::row_min_height(12.0), 30.0);
        assert_eq!(super::row_min_height(13.0), 30.0);
        assert_eq!(super::row_min_height(18.0), 40.0);
    }
}

/// Below 400px the Create Table header controls move to a wrapping strip under the header.
fn create_header_in_strip_at(width_px: f32) -> bool {
    width_px < 400.0
}

/// Which footer actions fold into `⋯` at `width_px`: `(Preview SQL and Discard, the primary
/// Commit/Create/Cancel too)`. The status label truncates first, so the primary stays visible
/// down to 200px and is a `⋯` item below that.
fn footer_folds(width_px: f32) -> (bool, bool) {
    (width_px < 300.0, width_px < 200.0)
}

#[cfg(test)]
mod footer_fold_tests {
    use super::{create_header_in_strip_at, footer_folds};

    #[test]
    fn create_header_moves_to_strip_below_400() {
        assert!(!create_header_in_strip_at(400.0));
        assert!(create_header_in_strip_at(399.9));
    }

    #[test]
    fn footer_folds_at_300_and_200() {
        assert_eq!(footer_folds(300.0), (false, false));
        assert_eq!(footer_folds(299.9), (true, false));
        assert_eq!(footer_folds(200.0), (true, false));
        assert_eq!(footer_folds(199.9), (true, true));
    }
}
