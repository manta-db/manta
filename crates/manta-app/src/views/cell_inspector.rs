//! Collapsible Right Inspector (`Cell` | `Row` tabs) for rich value viewing and staged editing.
//!
//! Supports `Json` (Tree + Raw), PostgreSQL `Array`, `Binary` (Image preview + Hex dump + file I/O),
//! `Enum`, `Set`, `Bool`, `Date`/`Time`/`Timestamp`, `Number`, and multi-line `Text`, plus full
//! vertical `Row` editing, draft row `DEFAULT`/`NULL` controls, FK peeks, and `Referenced by`.

use manta_app::i18n::tr;
use manta_app::trf;
use manta_app::ui::chrome::CornerExt as _;
use manta_app::ui::components::{
    InputSize, MantaInputExt as _, checkbox_sized, popover_frame, tooltip_sized,
};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;

use chrono::{Datelike as _, FixedOffset, NaiveDate};
use gpui_kit::assets::IconName;
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{
    Escape, Input, InputEvent, InputState, Textarea, TextareaState,
};
use gpui_kit::component::popover::Popover;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Disableable as _, Icon, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use manta_app::document::bson_view::{
    BsonDisplayKind, classify_extjson, format_bson_badge, parse_typed_bson_input,
};
use manta_app::fk_nav::{FkTarget, PeekState, fk_target};
use manta_app::grid::parse_cell_input;
use manta_app::grid_copy::{CopyFormat, format_cell};
use manta_app::rich_value::{
    BINARY_LOAD_MAX_BYTES, DetectedImage, HEX_CHUNK_BYTES, IMAGE_PREVIEW_MAX_BYTES,
    JsonPathSegment, RichKind, TzMode, classify_column, column_has_timezone, detect_image_format,
    format_hex_dump, format_pg_array, image_dimensions, json_add_child, json_remove_path,
    json_set_path, parse_json_leaf, parse_pg_array, parse_temporal, read_binary_file_capped,
};
use manta_app::row_ops::parse_new_cell_input;
use manta_app::ui::chrome::{TypeStyleExt, ui_rem};
use manta_app::ui::button::{ButtonSize, MantaButton};
use manta_app::ui::menu::MenuItem;
use manta_app::ui::components::{danger_button, ghost_button, icon_button, primary_button};
use manta_app::ui::shortcuts::{CELL_INSPECTOR, CloseOverlay, CommitStaged};
use manta_app::ui::theme_runtime::{
    current_ui_prefs, mono_font, mono_font_size, palette, save_ui_prefs, with_alpha,
};
use manta_app::ui::tokens::{Palette, SUB_STRIP_HEIGHT, TypeRole};
use manta_core::connection::{AccessMode, EngineKind};
use manta_core::driver::{ColumnInfo, ObjectSchema, Value};

use crate::views::data_grid::format_bytes_compact;
use crate::views::fk_peek;
use crate::views::inline_picker::{
    ENUM_SEARCH_THRESHOLD, WEEKDAYS, apply_temporal_now, bool_commit_value, calendar_month_cells,
    commit_temporal_value, filter_enum_values, format_set_values, format_time_input,
    month_year_label, parse_bool_value, parse_set_values, resolve_commit_offset, step_month,
    today_for_mode, value_as_option_string,
};

/// Active tab inside [`CellInspector`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InspectorTab {
    Cell,
    Row,
}

/// Tri-state value of a cell in [`InspectorSnapshot`]: unset `DEFAULT` on a draft row, or a
/// concrete SQL [`Value`] (including `Value::Null`).
#[derive(Debug, Clone, PartialEq)]
pub enum FieldState {
    Default,
    Value(Value),
}

impl FieldState {
    fn as_value(&self) -> Option<&Value> {
        match self {
            Self::Default => None,
            Self::Value(v) => Some(v),
        }
    }

    fn is_null(&self) -> bool {
        matches!(self, Self::Value(Value::Null))
    }

    fn is_default(&self) -> bool {
        matches!(self, Self::Default)
    }
}

/// Active field filter inside [`CellInspector`]'s `Row` tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RowFieldFilter {
    #[default]
    All,
    Modified,
    NonNull,
}

/// Row target inspected by [`CellInspector`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InspectorTarget {
    Loaded(usize),
    Draft(u64),
    /// Read-only loaded row index (Views, ReadOnly connections, `QueryView`, `ResultGrid`).
    ReadOnly(usize),
}

/// Snapshot of the `Referenced by` query for the inspected row.
#[derive(Debug, Clone)]
pub enum ReferencingSnapshot {
    Loading,
    Failed(String),
    Ready(Vec<(String, FkTarget)>),
}

/// Immutable state pushed from `TableView` into [`CellInspector`] whenever selection, staged
/// edits, peeks, or schema/page data change.
#[derive(Debug, Clone)]
pub struct InspectorSnapshot {
    pub target: InspectorTarget,
    pub row_label: String,
    pub active_col: usize,
    pub engine: EngineKind,
    pub access: AccessMode,
    pub database: String,
    pub schema: Option<ObjectSchema>,
    pub fields: Vec<(ColumnInfo, FieldState, bool)>,
    /// Key columns locked from inline edit on loaded rows (PK or `UNIQUE NOT NULL` index).
    pub locked_key_columns: Vec<String>,
    pub edit_blocked: Option<&'static str>,
    pub insert_blocked: Option<&'static str>,
    pub committing: bool,
    pub deleted: bool,
    pub peek_states: HashMap<usize, PeekState>,
    pub referencing: ReferencingSnapshot,
}

/// Events emitted by [`CellInspector`] for its host (`TableView`).
#[derive(Debug, Clone, PartialEq)]
pub enum CellInspectorEvent {
    StageValue { col: String, value: Value },
    ClearDraftField { col: String },
    RevertCell { col: String },
    Close,
    SwitchTab(InspectorTab),
    FocusColumn(usize),
    DuplicateRow,
    CopyRow(CopyFormat),
    ToggleDeleteRow,
    RemoveDraft,
    FollowFk(FkTarget),
    PeekFk { slot: usize, target: FkTarget },
    CommitStaged,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum JsonViewMode {
    Tree,
    Raw,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BinaryViewMode {
    Image,
    Hex,
}

struct CachedBinary {
    bytes: Vec<u8>,
    detected: Option<DetectedImage>,
    dimensions: Option<(u32, u32)>,
    gpui_image: Option<Arc<Image>>,
    hex_limit: usize,
    hex_dump: String,
}

struct JsonTreeRow {
    path: Vec<JsonPathSegment>,
    depth: usize,
    label: String,
    value: serde_json::Value,
    is_container: bool,
    child_count: usize,
}

/// Collapsible right inspector with `Cell` (type-aware rich viewers/editors) and `Row`
/// (vertical column editor, FK peek, and row actions) tabs.
pub struct CellInspector {
    snapshot: Option<InspectorSnapshot>,
    active_tab: InspectorTab,
    focus_handle: FocusHandle,

    // JSON editor state
    json_view_mode: JsonViewMode,
    json_collapsed: HashSet<String>,
    editing_json_path: Option<Vec<JsonPathSegment>>,
    editing_json_bson_kind: Option<BsonDisplayKind>,
    json_leaf_input: Entity<InputState>,
    adding_json_at: Option<(Vec<JsonPathSegment>, bool)>,
    json_add_key_input: Entity<InputState>,
    json_add_val_input: Entity<InputState>,
    json_tree_error: Option<String>,
    json_raw_input: Entity<TextareaState>,
    json_raw_error: Option<String>,

    // Array editor state
    array_inputs: Vec<Entity<InputState>>,
    array_nulls: Vec<bool>,
    array_subs: Vec<Subscription>,
    array_fallback_input: Entity<TextareaState>,
    synced_array_fallback_val: String,

    // Binary viewer state
    binary_view_mode: BinaryViewMode,
    cached_binary: Option<CachedBinary>,
    binary_error: Option<String>,
    binary_status: Option<String>,

    // Scalar / text / enum / set / temporal cell tab state
    text_input: Entity<TextareaState>,
    synced_text_val: String,
    scalar_input: Entity<InputState>,
    synced_scalar_val: String,
    scalar_error: Option<String>,
    enum_search_input: Entity<InputState>,
    set_selected: HashSet<String>,
    cal_selected_date: NaiveDate,
    cal_view_year: i32,
    cal_view_month: u32,
    cal_time_input: Entity<InputState>,
    cal_time_error: Option<String>,
    cal_tz_mode: TzMode,
    cal_has_tz: bool,
    cal_had_explicit_offset: bool,
    cal_preserved_offset: Option<FixedOffset>,

    // Row tab state
    row_filter_input: Entity<InputState>,
    row_field_filter: RowFieldFilter,
    row_inputs: Vec<Option<Entity<InputState>>>,
    row_synced_texts: Vec<String>,
    row_input_subs: Vec<Option<Subscription>>,
    row_errors: HashMap<usize, String>,
    row_popover_col: Option<usize>,
    row_set_selected: HashSet<String>,

    // Previous snapshot field state for skipping unrelated refreshes
    prev_active_state: Option<(RichKind, FieldState)>,
    prev_row_states: Vec<(RichKind, FieldState)>,

    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<CellInspectorEvent> for CellInspector {}

impl Focusable for CellInspector {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl CellInspector {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus_handle = cx.focus_handle();
        let json_leaf_input = cx.new(|cx| InputState::new(window, cx).placeholder(tr("JSON value…")));
        let json_add_key_input = cx.new(|cx| InputState::new(window, cx).placeholder(tr("key")));
        let json_add_val_input = cx.new(|cx| InputState::new(window, cx).placeholder(tr("value")));
        let json_raw_input =
            cx.new(|cx| TextareaState::new(window, cx).placeholder("{}").rows(12));
        let array_fallback_input =
            cx.new(|cx| TextareaState::new(window, cx).placeholder("{...}").rows(6));
        let text_input =
            cx.new(|cx| TextareaState::new(window, cx).placeholder("NULL").rows(10));
        let scalar_input = cx.new(|cx| InputState::new(window, cx).placeholder(tr("Value…")));
        let enum_search_input =
            cx.new(|cx| InputState::new(window, cx).placeholder(tr("Filter values…")));
        let cal_time_input = cx.new(|cx| InputState::new(window, cx).placeholder("HH:MM:SS"));
        let row_filter_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(tr("Find column…"))
                .clean_on_escape()
        });
        let today = today_for_mode(TzMode::Utc);

        let subscriptions = vec![
            cx.subscribe(
                &json_leaf_input,
                |this: &mut Self, _, event: &InputEvent, cx| {
                    if matches!(event, InputEvent::PressEnter { .. }) {
                        this.commit_json_leaf_edit(cx);
                    }
                },
            ),
            cx.subscribe(
                &json_add_val_input,
                |this: &mut Self, _, event: &InputEvent, cx| {
                    if matches!(event, InputEvent::PressEnter { .. }) {
                        this.commit_json_add_child(cx);
                    }
                },
            ),
            cx.subscribe(
                &json_raw_input,
                |this: &mut Self, input, event: &InputEvent, cx| {
                    if matches!(event, InputEvent::Change) {
                        let raw = input.read(cx).value().to_string();
                        this.json_raw_error = json_raw_validation_error(&raw);
                        cx.notify();
                    }
                },
            ),
            cx.subscribe(
                &array_fallback_input,
                |this: &mut Self, input, event: &InputEvent, cx| {
                    if matches!(event, InputEvent::Change) && this.is_active_editable() {
                        let raw = input.read(cx).value().to_string();
                        if raw != this.synced_array_fallback_val {
                            this.synced_array_fallback_val = raw.clone();
                            this.emit_active_stage(Value::Text(raw), cx);
                        }
                    }
                },
            ),
            cx.subscribe(&text_input, |this: &mut Self, input, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) && this.is_active_editable() {
                    let raw = input.read(cx).value().to_string();
                    if raw != this.synced_text_val {
                        this.synced_text_val = raw.clone();
                        this.emit_active_stage(Value::Text(raw), cx);
                    }
                }
            }),
            cx.subscribe(
                &scalar_input,
                |this: &mut Self, input, event: &InputEvent, cx| match event {
                    InputEvent::Change => {
                        let raw = input.read(cx).value().to_string();
                        if raw != this.synced_scalar_val {
                            this.synced_scalar_val = raw.clone();
                            this.stage_scalar_text(&raw, cx);
                        }
                    }
                    InputEvent::PressEnter { .. } => {
                        let raw = input.read(cx).value().to_string();
                        if raw != this.synced_scalar_val || this.scalar_error.is_some() {
                            this.synced_scalar_val = raw.clone();
                            this.stage_scalar_text(&raw, cx);
                        }
                    }
                    _ => {}
                },
            ),
            cx.subscribe(
                &enum_search_input,
                |_, _, event: &InputEvent, cx| {
                    if matches!(event, InputEvent::Change) {
                        cx.notify();
                    }
                },
            ),
            cx.subscribe(
                &cal_time_input,
                |this: &mut Self, _, event: &InputEvent, cx| match event {
                    InputEvent::Change => {
                        this.cal_time_error = None;
                        cx.notify();
                    }
                    InputEvent::PressEnter { .. } => this.apply_temporal(cx),
                    _ => {}
                },
            ),
            cx.subscribe(
                &row_filter_input,
                |_, _, event: &InputEvent, cx| {
                    if matches!(event, InputEvent::Change) {
                        cx.notify();
                    }
                },
            ),
        ];

        Self {
            snapshot: None,
            active_tab: InspectorTab::Cell,
            focus_handle,
            json_view_mode: JsonViewMode::Tree,
            json_collapsed: HashSet::new(),
            editing_json_path: None,
            editing_json_bson_kind: None,
            json_leaf_input,
            adding_json_at: None,
            json_add_key_input,
            json_add_val_input,
            json_tree_error: None,
            json_raw_input,
            json_raw_error: None,
            array_inputs: Vec::new(),
            array_nulls: Vec::new(),
            array_subs: Vec::new(),
            array_fallback_input,
            synced_array_fallback_val: String::new(),
            binary_view_mode: BinaryViewMode::Image,
            cached_binary: None,
            binary_error: None,
            binary_status: None,
            text_input,
            synced_text_val: String::new(),
            scalar_input,
            synced_scalar_val: String::new(),
            scalar_error: None,
            enum_search_input,
            set_selected: HashSet::new(),
            cal_selected_date: today,
            cal_view_year: today.year(),
            cal_view_month: today.month(),
            cal_time_input,
            cal_time_error: None,
            cal_tz_mode: TzMode::Utc,
            cal_has_tz: false,
            cal_had_explicit_offset: false,
            cal_preserved_offset: None,
            row_filter_input,
            row_field_filter: RowFieldFilter::All,
            row_inputs: Vec::new(),
            row_synced_texts: Vec::new(),
            row_input_subs: Vec::new(),
            row_errors: HashMap::new(),
            row_popover_col: None,
            row_set_selected: HashSet::new(),
            prev_active_state: None,
            prev_row_states: Vec::new(),
            _subscriptions: subscriptions,
        }
    }

    pub fn target(&self) -> Option<InspectorTarget> {
        self.snapshot.as_ref().map(|s| s.target)
    }

    pub fn set_tab(&mut self, tab: InspectorTab, _window: &mut Window, cx: &mut Context<Self>) {
        if self.active_tab != tab {
            self.active_tab = tab;
            self.row_popover_col = None;
            cx.notify();
        }
    }

    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        self.focus_handle.focus(window, cx);
    }

    /// Replaces the inspected snapshot and syncs editor widgets without resetting cursor/scroll
    /// when the underlying field value has not changed externally.
    pub fn set_snapshot(
        &mut self,
        next: Option<InspectorSnapshot>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let same_cell = match (&self.snapshot, &next) {
            (Some(prev), Some(curr)) => {
                prev.target == curr.target && prev.active_col == curr.active_col
            }
            (None, None) => true,
            _ => false,
        };
        let same_row = match (&self.snapshot, &next) {
            (Some(prev), Some(curr)) => {
                prev.target == curr.target && prev.fields.len() == curr.fields.len()
            }
            (None, None) => true,
            _ => false,
        };

        self.snapshot = next;

        if !same_cell || self.snapshot.is_none() {
            self.prev_active_state = None;
        }
        if !same_row || self.snapshot.is_none() {
            self.prev_row_states.clear();
        }

        if !same_cell {
            self.editing_json_path = None;
            self.editing_json_bson_kind = None;
            self.adding_json_at = None;
            self.json_tree_error = None;
            self.json_raw_error = None;
            self.scalar_error = None;
            self.binary_error = None;
            self.binary_status = None;
            self.cal_time_error = None;
            self.cached_binary = None;
            self.enum_search_input
                .update(cx, |s, cx| s.set_value("", window, cx));
        }

        if !same_row {
            self.row_popover_col = None;
            self.row_errors.clear();
            self.json_collapsed.clear();
        }

        self.sync_active_cell_widgets(!same_cell, window, cx);
        self.sync_row_widgets(!same_row, window, cx);
        cx.notify();
    }

    fn sync_active_cell_widgets(
        &mut self,
        cell_changed: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(snap) = self.snapshot.as_ref() else {
            return;
        };
        let target = snap.target;
        let Some((col, state, _)) = snap.fields.get(snap.active_col).cloned() else {
            self.prev_active_state = None;
            return;
        };
        let current_val = state.as_value().cloned().unwrap_or(Value::Null);
        let kind = classify_column(&col, &current_val);
        let (prev_kind, prev_state) = match self.prev_active_state.as_ref() {
            Some((k, s)) if !cell_changed => (Some(*k), Some(s)),
            _ => (None, None),
        };
        if !should_sync_active_cell(cell_changed, prev_state, &state, prev_kind, kind) {
            return;
        }
        self.prev_active_state = Some((kind, state.clone()));

        if !cell_changed && (state.is_null() || state.is_default()) {
            self.scalar_error = None;
            self.cal_time_error = None;
            self.json_tree_error = None;
        }

        match kind {
            RichKind::Json => {
                let pretty = match &current_val {
                    Value::Json(v) => serde_json::to_string_pretty(v).unwrap_or_default(),
                    Value::Text(s) => serde_json::from_str::<serde_json::Value>(s)
                        .ok()
                        .and_then(|v| serde_json::to_string_pretty(&v).ok())
                        .unwrap_or_else(|| s.clone()),
                    Value::Null => String::new(),
                    other => other.to_string(),
                };
                if cell_changed || self.json_raw_input.read(cx).value() != pretty.as_str() {
                    self.json_raw_input
                        .update(cx, |s, cx| s.set_value(pretty.clone(), window, cx));
                }
                self.json_raw_error = json_raw_validation_error(&pretty);
            }
            RichKind::Array => {
                let raw = match &current_val {
                    Value::Null => String::new(),
                    Value::Text(s) => s.clone(),
                    other => other.to_string(),
                };
                if let Some(items) = if current_val == Value::Null {
                    Some(Vec::new())
                } else {
                    parse_pg_array(&raw)
                } {
                    let current_texts: Vec<String> = self
                        .array_inputs
                        .iter()
                        .map(|inp| inp.read(cx).value().to_string())
                        .collect();
                    if array_items_need_rebuild(
                        cell_changed,
                        &items,
                        &current_texts,
                        &self.array_nulls,
                    ) {
                        self.rebuild_array_inputs(&items, window, cx);
                    }
                } else if cell_changed || self.array_fallback_input.read(cx).value() != raw.as_str()
                {
                    self.synced_array_fallback_val = raw.clone();
                    self.array_fallback_input
                        .update(cx, |s, cx| s.set_value(raw, window, cx));
                }
            }
            RichKind::Binary => {
                match &current_val {
                    Value::Bytes(bytes) => {
                        let bytes_changed = self
                            .cached_binary
                            .as_ref()
                            .is_none_or(|c| c.bytes != *bytes);
                        if bytes_changed {
                            let detected = detect_image_format(bytes);
                            let image_eligible =
                                detected.is_some() && bytes.len() <= IMAGE_PREVIEW_MAX_BYTES;
                            let was_empty = self.cached_binary.is_none();
                            self.binary_view_mode = next_binary_view_mode(
                                self.binary_view_mode,
                                cell_changed,
                                was_empty,
                                image_eligible,
                            );
                            let dimensions = if image_eligible {
                                image_dimensions(bytes)
                            } else {
                                None
                            };
                            let gpui_image = if image_eligible {
                                detected.map(|fmt| {
                                    Arc::new(Image::from_bytes(
                                        to_gpui_image_format(fmt),
                                        bytes.clone(),
                                    ))
                                })
                            } else {
                                None
                            };
                            let hex_limit = HEX_CHUNK_BYTES;
                            let hex_dump = format_hex_dump(bytes, hex_limit);
                            self.cached_binary = Some(CachedBinary {
                                bytes: bytes.clone(),
                                detected,
                                dimensions,
                                gpui_image,
                                hex_limit,
                                hex_dump,
                            });
                        }
                    }
                    _ => {
                        self.cached_binary = None;
                        self.binary_view_mode = BinaryViewMode::Hex;
                    }
                }
            }
            RichKind::Set => {
                self.set_selected = parse_set_values(&current_val);
            }
            RichKind::Date | RichKind::Time | RichKind::Timestamp => {
                let has_tz = column_has_timezone(&col.data_type);
                let parsed = value_as_option_string(&current_val)
                    .as_deref()
                    .and_then(|s| parse_temporal(kind, s));
                let today = today_for_mode(self.cal_tz_mode);
                let (date, time_str, preserved_offset) = match parsed {
                    Some(pt) => (pt.date, format_time_input(pt.time), pt.offset),
                    None => (today, "00:00:00".to_string(), None),
                };
                self.cal_has_tz = has_tz;
                self.cal_had_explicit_offset = preserved_offset.is_some();
                self.cal_preserved_offset = preserved_offset;
                self.cal_selected_date = date;
                if cell_changed {
                    self.cal_view_year = date.year();
                    self.cal_view_month = date.month();
                }
                if cell_changed || self.cal_time_input.read(cx).value() != time_str.as_str() {
                    self.cal_time_input
                        .update(cx, |s, cx| s.set_value(time_str, window, cx));
                }
            }
            RichKind::Number => {
                let current_buf = self.scalar_input.read(cx).value().to_string();
                let sync_input =
                    should_sync_scalar_input(cell_changed, target, &col, &state, &current_buf);
                if sync_input {
                    let text = row_field_input_text(&state);
                    self.synced_scalar_val = text.clone();
                    self.scalar_input
                        .update(cx, |s, cx| s.set_value(text, window, cx));
                }
                if should_clear_field_error_on_sync(sync_input, &state) {
                    self.scalar_error = None;
                }
            }
            RichKind::Text => {
                let text = match &current_val {
                    Value::Null => String::new(),
                    Value::Text(s) => s.clone(),
                    other => other.to_string(),
                };
                if cell_changed || self.text_input.read(cx).value() != text.as_str() {
                    self.synced_text_val = text.clone();
                    self.text_input
                        .update(cx, |s, cx| s.set_value(text, window, cx));
                }
            }
            RichKind::Bool | RichKind::Enum => {}
        }
    }

    fn rebuild_array_inputs(
        &mut self,
        items: &[Option<String>],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.array_inputs.clear();
        self.array_nulls = items.iter().map(Option::is_none).collect();
        self.array_subs.clear();
        for (idx, item) in items.iter().enumerate() {
            let initial = item.clone().unwrap_or_default();
            let input = cx.new(|cx| InputState::new(window, cx).placeholder("NULL"));
            if !initial.is_empty() {
                input.update(cx, |s, cx| s.set_value(initial, window, cx));
            }
            let sub = cx.subscribe(
                &input,
                move |this: &mut Self, _, event: &InputEvent, cx| {
                    if matches!(event, InputEvent::Change | InputEvent::PressEnter { .. })
                        && this.is_active_editable()
                    {
                        this.commit_array_item_edit(idx, cx);
                    }
                },
            );
            self.array_inputs.push(input);
            self.array_subs.push(sub);
        }
    }

    fn build_row_inline_input(
        c: usize,
        col: &ColumnInfo,
        state: &FieldState,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (Entity<InputState>, String, Subscription) {
        let placeholder = if state.is_default() {
            "DEFAULT"
        } else {
            "NULL"
        };
        let text = row_field_input_text(state);
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
        if !text.is_empty() {
            input.update(cx, |s, cx| s.set_value(text.clone(), window, cx));
        }
        let col_name = col.name.clone();
        let sub = cx.subscribe(
            &input,
            move |this: &mut Self, inp, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change | InputEvent::PressEnter { .. }) {
                    let raw = inp.read(cx).value().to_string();
                    let prev = this
                        .row_synced_texts
                        .get(c)
                        .map(String::as_str)
                        .unwrap_or("");
                    let retry_enter = matches!(event, InputEvent::PressEnter { .. })
                        && this.row_errors.contains_key(&c);
                    if raw != prev || retry_enter {
                        if let Some(slot) = this.row_synced_texts.get_mut(c) {
                            *slot = raw.clone();
                        }
                        this.stage_row_input(c, &col_name, &raw, cx);
                    }
                }
            },
        );
        (input, text, sub)
    }

    fn sync_row_widgets(
        &mut self,
        row_changed: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(snapshot) = self.snapshot.as_ref() else {
            self.row_inputs.clear();
            self.row_synced_texts.clear();
            self.row_input_subs.clear();
            self.prev_row_states.clear();
            return;
        };

        let fields = snapshot.fields.clone();
        let rebuild = row_changed || self.row_inputs.len() != fields.len();
        if rebuild {
            self.row_inputs.clear();
            self.row_synced_texts.clear();
            self.row_input_subs.clear();
            self.prev_row_states.clear();
            for (c, (col, state, _)) in fields.iter().enumerate() {
                let val = state.as_value().cloned().unwrap_or(Value::Null);
                let kind = classify_column(col, &val);
                self.prev_row_states.push((kind, state.clone()));
                if is_row_inline_text_kind(kind, &val) {
                    let (input, text, sub) =
                        Self::build_row_inline_input(c, col, state, window, cx);
                    self.row_synced_texts.push(text);
                    self.row_inputs.push(Some(input));
                    self.row_input_subs.push(Some(sub));
                } else {
                    self.row_synced_texts.push(String::new());
                    self.row_inputs.push(None);
                    self.row_input_subs.push(None);
                }
            }
            return;
        }

        let row_target = snapshot.target;
        for (c, (col, state, _)) in fields.iter().enumerate() {
            let val = state.as_value().cloned().unwrap_or(Value::Null);
            let kind = classify_column(col, &val);
            let prev = self.prev_row_states.get(c);
            let prev_kind = prev.map(|(k, _)| *k);
            let prev_state = prev.map(|(_, s)| s);
            let wants_inline = is_row_inline_text_kind(kind, &val);
            let has_inline = self.row_inputs[c].is_some();

            if !should_sync_row_field(
                false,
                prev_state,
                state,
                prev_kind,
                kind,
                wants_inline,
                has_inline,
            ) {
                continue;
            }
            if let Some(slot) = self.prev_row_states.get_mut(c) {
                *slot = (kind, state.clone());
            }

            if wants_inline != has_inline {
                if wants_inline {
                    let (input, text, sub) =
                        Self::build_row_inline_input(c, col, state, window, cx);
                    self.row_inputs[c] = Some(input);
                    self.row_synced_texts[c] = text;
                    self.row_input_subs[c] = Some(sub);
                } else {
                    self.row_inputs[c] = None;
                    self.row_synced_texts[c] = String::new();
                    self.row_input_subs[c] = None;
                }
                self.row_errors.remove(&c);
                continue;
            }

            let sync_input = if let Some(Some(input)) = self.row_inputs.get(c) {
                let current_buf = input.read(cx).value().to_string();
                let sync = should_sync_scalar_input(false, row_target, col, state, &current_buf);
                if sync {
                    let expected = row_field_input_text(state);
                    if let Some(slot) = self.row_synced_texts.get_mut(c) {
                        *slot = expected.clone();
                    }
                    input.update(cx, |s, cx| s.set_value(expected, window, cx));
                }
                sync
            } else {
                false
            };
            if should_clear_field_error_on_sync(sync_input, state) {
                self.row_errors.remove(&c);
            }
        }
    }

    fn active_field(&self) -> Option<&(ColumnInfo, FieldState, bool)> {
        let snap = self.snapshot.as_ref()?;
        snap.fields.get(snap.active_col)
    }

    fn active_col_name(&self) -> Option<String> {
        self.active_field().map(|(c, _, _)| c.name.clone())
    }

    fn is_active_editable(&self) -> bool {
        let Some(snap) = self.snapshot.as_ref() else {
            return false;
        };
        let Some((col, _, _)) = snap.fields.get(snap.active_col) else {
            return false;
        };
        cell_edit_block_reason(snap, col).is_none()
    }

    fn emit_active_stage(&self, value: Value, cx: &mut Context<Self>) {
        if let Some(col) = self.active_col_name() {
            cx.emit(CellInspectorEvent::StageValue { col, value });
        }
    }

    fn stage_scalar_text(&mut self, raw: &str, cx: &mut Context<Self>) {
        let Some(snap) = self.snapshot.as_ref() else {
            return;
        };
        let Some((col, state, _)) = snap.fields.get(snap.active_col) else {
            return;
        };
        if cell_edit_block_reason(snap, col).is_some() {
            return;
        }
        let res = parse_field_text(snap.target, col, state.as_value(), raw);
        match res {
            Ok(val) => {
                self.scalar_error = None;
                cx.emit(CellInspectorEvent::StageValue {
                    col: col.name.clone(),
                    value: val,
                });
            }
            Err(err) => {
                self.scalar_error = Some(err);
                cx.notify();
            }
        }
    }

    fn stage_row_input(&mut self, c: usize, col_name: &str, raw: &str, cx: &mut Context<Self>) {
        let Some(snap) = self.snapshot.as_ref() else {
            return;
        };
        let Some((col, state, _)) = snap.fields.get(c) else {
            return;
        };
        if cell_edit_block_reason(snap, col).is_some() {
            return;
        }
        match parse_field_text(snap.target, col, state.as_value(), raw) {
            Ok(val) => {
                self.row_errors.remove(&c);
                cx.emit(CellInspectorEvent::StageValue {
                    col: col_name.to_string(),
                    value: val,
                });
            }
            Err(err) => {
                self.row_errors.insert(c, err);
                cx.notify();
            }
        }
    }

    // -------------------------------------------------------------------------
    // JSON Tree & Raw Helpers
    // -------------------------------------------------------------------------

    fn current_json_root(&self) -> Result<Option<serde_json::Value>, String> {
        let Some((_, state, _)) = self.active_field() else {
            return Ok(None);
        };
        match state.as_value() {
            None | Some(Value::Null) => Ok(None),
            Some(Value::Json(v)) => Ok(Some(v.clone())),
            Some(Value::Text(s)) => serde_json::from_str::<serde_json::Value>(s)
                .map(Some)
                .map_err(|e| trf!("Invalid JSON: {err}", err = e)),
            Some(other) => serde_json::from_str::<serde_json::Value>(&other.to_string())
                .map(Some)
                .map_err(|e| trf!("Invalid JSON: {err}", err = e)),
        }
    }

    fn stage_json_value(&mut self, json: serde_json::Value, cx: &mut Context<Self>) {
        let Some(snap) = self.snapshot.as_ref() else {
            return;
        };
        let Some((_, state, _)) = snap.fields.get(snap.active_col) else {
            return;
        };
        let val = json_commit_value(
            snap.engine,
            state.as_value().unwrap_or(&Value::Null),
            json,
        );
        self.json_tree_error = None;
        self.emit_active_stage(val, cx);
    }

    fn start_json_leaf_edit(
        &mut self,
        path: Vec<JsonPathSegment>,
        val: &serde_json::Value,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let bson_kind = bson_wrapper_kind(val);
        let text = match bson_kind {
            Some(kind) => bson_leaf_edit_text(kind, val),
            None => json_leaf_edit_text(val),
        };
        self.editing_json_path = Some(path);
        self.editing_json_bson_kind = bson_kind;
        self.adding_json_at = None;
        self.json_tree_error = None;
        self.json_leaf_input.update(cx, |s, cx| {
            s.set_value(text, window, cx);
            s.focus(window, cx);
        });
        cx.notify();
    }

    fn commit_json_leaf_edit(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.editing_json_path.clone() else {
            return;
        };
        let raw = self.json_leaf_input.read(cx).value().to_string();
        let new_leaf = match self.editing_json_bson_kind {
            Some(kind) => match parse_typed_bson_input(kind, &raw) {
                Ok(parsed) => parsed,
                Err(err) => {
                    self.json_tree_error = Some(err);
                    cx.notify();
                    return;
                }
            },
            None => parse_json_leaf(&raw),
        };
        self.editing_json_path = None;
        self.editing_json_bson_kind = None;
        match self.current_json_root() {
            Ok(Some(root)) => match json_set_path(&root, &path, new_leaf) {
                Ok(updated) => self.stage_json_value(updated, cx),
                Err(err) => self.json_tree_error = Some(err),
            },
            Ok(None) => {}
            Err(err) => self.json_tree_error = Some(err),
        }
        cx.notify();
    }

    fn start_json_add_child(
        &mut self,
        path: Vec<JsonPathSegment>,
        is_object: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.adding_json_at = Some((path, is_object));
        self.editing_json_path = None;
        self.editing_json_bson_kind = None;
        self.json_tree_error = None;
        self.json_add_key_input
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.json_add_val_input
            .update(cx, |s, cx| s.set_value("", window, cx));
        if is_object {
            self.json_add_key_input.update(cx, |s, cx| s.focus(window, cx));
        } else {
            self.json_add_val_input.update(cx, |s, cx| s.focus(window, cx));
        }
        cx.notify();
    }

    fn commit_json_add_child(&mut self, cx: &mut Context<Self>) {
        let Some((path, is_object)) = self.adding_json_at.clone() else {
            return;
        };
        let key = if is_object {
            let k = self.json_add_key_input.read(cx).value().to_string();
            if k.is_empty() {
                self.json_tree_error = Some(tr("Object key cannot be empty").into());
                cx.notify();
                return;
            }
            Some(k)
        } else {
            None
        };
        let raw_val = self.json_add_val_input.read(cx).value().to_string();
        let parsed_val = if raw_val.trim().is_empty() {
            serde_json::Value::Null
        } else {
            parse_json_leaf(&raw_val)
        };
        match self.current_json_root() {
            Ok(Some(root)) => match json_add_child(&root, &path, key, parsed_val) {
                Ok(updated) => {
                    self.adding_json_at = None;
                    self.json_collapsed.remove(&json_path_key(&path));
                    self.stage_json_value(updated, cx);
                }
                Err(err) => self.json_tree_error = Some(err),
            },
            Ok(None) => {}
            Err(err) => self.json_tree_error = Some(err),
        }
        cx.notify();
    }

    fn remove_json_node(&mut self, path: &[JsonPathSegment], cx: &mut Context<Self>) {
        match self.current_json_root() {
            Ok(Some(root)) => match json_remove_path(&root, path) {
                Ok(updated) => self.stage_json_value(updated, cx),
                Err(err) => self.json_tree_error = Some(err),
            },
            Ok(None) => {}
            Err(err) => self.json_tree_error = Some(err),
        }
        cx.notify();
    }

    fn stage_json_raw(&mut self, cx: &mut Context<Self>) {
        let raw = self.json_raw_input.read(cx).value().to_string();
        if raw.trim().is_empty() {
            self.json_raw_error = None;
            cx.notify();
            return;
        }
        match serde_json::from_str::<serde_json::Value>(&raw) {
            Ok(parsed) => {
                self.json_raw_error = None;
                self.stage_json_value(parsed, cx);
            }
            Err(err) => {
                self.json_raw_error = Some(trf!("Invalid JSON: {err}", err = err));
                cx.notify();
            }
        }
    }

    fn format_json_raw(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let raw = self.json_raw_input.read(cx).value().to_string();
        if raw.trim().is_empty() {
            self.json_raw_error = None;
            cx.notify();
            return;
        }
        match serde_json::from_str::<serde_json::Value>(&raw) {
            Ok(parsed) => {
                self.json_raw_error = None;
                if let Ok(pretty) = serde_json::to_string_pretty(&parsed) {
                    self.json_raw_input
                        .update(cx, |s, cx| s.set_value(pretty, window, cx));
                }
            }
            Err(err) => {
                self.json_raw_error = Some(trf!("Invalid JSON: {err}", err = err));
            }
        }
        cx.notify();
    }

    // -------------------------------------------------------------------------
    // Array Helpers
    // -------------------------------------------------------------------------

    fn current_array_items(&self) -> Option<Vec<Option<String>>> {
        let (_, state, _) = self.active_field()?;
        match state.as_value() {
            None | Some(Value::Null) => Some(Vec::new()),
            Some(Value::Text(s)) => parse_pg_array(s),
            Some(other) => parse_pg_array(&other.to_string()),
        }
    }

    fn commit_array_item_edit(&mut self, idx: usize, cx: &mut Context<Self>) {
        let Some(mut items) = self.current_array_items() else {
            return;
        };
        let Some(input) = self.array_inputs.get(idx) else {
            return;
        };
        if idx >= items.len() {
            return;
        }
        items[idx] = Some(input.read(cx).value().to_string());
        self.emit_active_stage(Value::Text(format_pg_array(&items)), cx);
    }

    fn toggle_array_item_null(&mut self, idx: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(mut items) = self.current_array_items() else {
            return;
        };
        if idx >= items.len() {
            return;
        }
        items[idx] = match items[idx] {
            None => Some(String::new()),
            Some(_) => None,
        };
        self.rebuild_array_inputs(&items, window, cx);
        self.emit_active_stage(Value::Text(format_pg_array(&items)), cx);
    }

    fn remove_array_item(&mut self, idx: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(mut items) = self.current_array_items() else {
            return;
        };
        if idx >= items.len() {
            return;
        }
        items.remove(idx);
        self.rebuild_array_inputs(&items, window, cx);
        self.emit_active_stage(Value::Text(format_pg_array(&items)), cx);
    }

    fn add_array_item(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut items = self.current_array_items().unwrap_or_default();
        items.push(Some(String::new()));
        self.rebuild_array_inputs(&items, window, cx);
        if let Some(last) = self.array_inputs.last() {
            last.update(cx, |s, cx| s.focus(window, cx));
        }
        self.emit_active_stage(Value::Text(format_pg_array(&items)), cx);
    }

    // -------------------------------------------------------------------------
    // Binary Helpers (Image, Hex, File Load/Save)
    // -------------------------------------------------------------------------

    fn load_binary_from_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(col) = self.active_col_name() else {
            return;
        };
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(tr("Select binary file").into()),
        });
        let bg = cx.background_executor().clone();
        cx.spawn_in(window, async move |this, cx| {
            let path = match rx.await {
                Ok(Ok(Some(paths))) => paths.into_iter().next(),
                Ok(Err(err)) => {
                    this.update(cx, |view, cx| {
                        view.binary_error = Some(trf!("File picker unavailable: {err}", err = err));
                        cx.notify();
                    })
                    .ok();
                    return;
                }
                _ => None,
            };
            let Some(path) = path else {
                return;
            };
            let result = bg
                .spawn(async move { read_binary_file_capped(&path, BINARY_LOAD_MAX_BYTES) })
                .await;
            this.update(cx, |view, cx| {
                match result {
                    Ok(bytes) => {
                        let image_eligible = detect_image_format(&bytes).is_some()
                            && bytes.len() <= IMAGE_PREVIEW_MAX_BYTES;
                        view.binary_view_mode = next_binary_view_mode(
                            view.binary_view_mode,
                            false,
                            true,
                            image_eligible,
                        );
                        view.binary_error = None;
                        view.binary_status =
                            Some(trf!("Loaded {size}", size = format_bytes_compact(bytes.len())));
                        cx.emit(CellInspectorEvent::StageValue {
                            col,
                            value: Value::Bytes(bytes),
                        });
                    }
                    Err(err) => {
                        view.binary_error = Some(err);
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn save_binary_to_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(cached) = self.cached_binary.as_ref() else {
            return;
        };
        let bytes = cached.bytes.clone();
        let ext = match cached.detected {
            Some(DetectedImage::Png) => "png",
            Some(DetectedImage::Jpeg) => "jpg",
            Some(DetectedImage::Gif) => "gif",
            Some(DetectedImage::Webp) => "webp",
            None => "bin",
        };
        let col_stem = self
            .active_col_name()
            .unwrap_or_else(|| "value".to_string());
        let suggested = format!("{col_stem}.{ext}");
        let dir = current_ui_prefs(cx)
            .export_dir
            .filter(|d| d.is_dir())
            .or_else(dirs::download_dir)
            .or_else(dirs::home_dir)
            .unwrap_or_default();
        let rx = cx.prompt_for_new_path(&dir, Some(&suggested));
        let bg = cx.background_executor().clone();
        cx.spawn_in(window, async move |this, cx| {
            let path = match rx.await {
                Ok(Ok(Some(path))) => path,
                Ok(Err(err)) => {
                    this.update(cx, |view, cx| {
                        view.binary_error = Some(trf!("Save dialog unavailable: {err}", err = err));
                        cx.notify();
                    })
                    .ok();
                    return;
                }
                _ => return,
            };
            let write_path = path.clone();
            let result = bg
                .spawn(async move { std::fs::write(&write_path, &bytes) })
                .await;
            this.update(cx, |view, cx| {
                match result {
                    Ok(()) => {
                        save_ui_prefs(cx, |p| {
                            p.export_dir = path.parent().map(Path::to_path_buf);
                        });
                        view.binary_error = None;
                        view.binary_status = Some(trf!(
                            "Saved to {path}",
                            path = path
                                .file_name()
                                .map(|n| n.to_string_lossy().into_owned())
                                .unwrap_or_else(|| path.display().to_string())
                        ));
                    }
                    Err(err) => {
                        view.binary_error = Some(trf!("Failed to save file: {err}", err = err));
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn load_more_hex(&mut self, cx: &mut Context<Self>) {
        if let Some(cached) = self.cached_binary.as_mut() {
            cached.hex_limit = (cached.hex_limit + HEX_CHUNK_BYTES).min(cached.bytes.len());
            cached.hex_dump = format_hex_dump(&cached.bytes, cached.hex_limit);
            cx.notify();
        }
    }

    // -------------------------------------------------------------------------
    // Temporal Helpers
    // -------------------------------------------------------------------------

    fn set_cal_tz_mode(&mut self, mode: TzMode, cx: &mut Context<Self>) {
        if self.cal_tz_mode != mode {
            self.cal_tz_mode = mode;
            cx.notify();
        }
    }

    fn set_cal_today(&mut self, cx: &mut Context<Self>) {
        let today = today_for_mode(self.cal_tz_mode);
        self.cal_selected_date = today;
        self.cal_view_year = today.year();
        self.cal_view_month = today.month();
        cx.notify();
    }

    fn set_cal_now(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((col, state, _)) = self.active_field() else {
            return;
        };
        let kind = classify_column(col, state.as_value().unwrap_or(&Value::Null));
        let (date, time_text, next_offset) = apply_temporal_now(
            kind,
            self.cal_has_tz,
            self.cal_had_explicit_offset,
            self.cal_tz_mode,
        );
        self.cal_selected_date = date;
        self.cal_view_year = date.year();
        self.cal_view_month = date.month();
        self.cal_preserved_offset = next_offset;
        self.cal_time_error = None;
        self.cal_time_input
            .update(cx, |s, cx| s.set_value(time_text, window, cx));
        cx.notify();
    }

    fn apply_temporal(&mut self, cx: &mut Context<Self>) {
        let Some((col, state, _)) = self.active_field() else {
            return;
        };
        let kind = classify_column(col, state.as_value().unwrap_or(&Value::Null));
        let col_name = col.name.clone();
        let time_text = self.cal_time_input.read(cx).value().to_string();
        match commit_temporal_value(
            kind,
            self.cal_selected_date,
            &time_text,
            self.cal_preserved_offset,
            self.cal_has_tz,
            self.cal_tz_mode,
        ) {
            Ok(val) => {
                self.cal_time_error = None;
                cx.emit(CellInspectorEvent::StageValue {
                    col: col_name,
                    value: val,
                });
            }
            Err(err) => {
                self.cal_time_error = Some(err);
                cx.notify();
            }
        }
    }

    // -------------------------------------------------------------------------
    // Escape Priority Inside Inspector
    // -------------------------------------------------------------------------

    fn handle_escape(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.row_popover_col.take().is_some()
            || self.editing_json_path.take().is_some()
            || self.adding_json_at.take().is_some()
        {
            self.editing_json_bson_kind = None;
            self.focus_handle.focus(window, cx);
            cx.notify();
        } else {
            cx.emit(CellInspectorEvent::Close);
        }
    }

    // -------------------------------------------------------------------------
    // Rendering: Header & Tabs
    // -------------------------------------------------------------------------

    fn render_header(&self, p: &Palette, cx: &mut Context<Self>) -> Div {
        let seg_btn = |id: &'static str, label: &'static str, tab: InspectorTab| {
            MantaButton::new(id)
                .label(label)
                .ghost()
                .selected(self.active_tab == tab)
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                    this.set_tab(tab, window, cx);
                    cx.emit(CellInspectorEvent::SwitchTab(tab));
                }))
        };

        let (breadcrumb, badge) = match self.snapshot.as_ref() {
            Some(snap) => {
                let any_staged = snap.fields.iter().any(|(_, _, staged)| *staged);
                let active_col = snap.fields.get(snap.active_col);
                let crumb = match self.active_tab {
                    InspectorTab::Cell => match active_col {
                        Some((col, _, _)) => {
                            if col.data_type.is_empty() {
                                format!("{} · {}", snap.row_label, col.name)
                            } else {
                                format!(
                                    "{} · {} ({})",
                                    snap.row_label,
                                    col.name,
                                    col.data_type.to_lowercase()
                                )
                            }
                        }
                        None => snap.row_label.clone(),
                    },
                    InspectorTab::Row => {
                        let columns = match snap.fields.len() {
                            1 => tr("1 column").to_string(),
                            n => trf!("{n} columns", n = n),
                        };
                        format!("{} · {columns}", snap.row_label)
                    }
                };
                let badge = if snap.deleted {
                    Some((tr("deleted"), p.danger))
                } else if matches!(snap.target, InspectorTarget::Draft(_)) {
                    Some((tr("draft"), p.success))
                } else {
                    let is_staged = match self.active_tab {
                        InspectorTab::Cell => active_col.is_some_and(|(_, _, s)| *s),
                        InspectorTab::Row => any_staged,
                    };
                    is_staged.then_some((tr("staged"), p.staged_text))
                };
                (crumb, badge)
            }
            None => (tr("No cell selected").to_string(), None),
        };

        let lock_reason = self.snapshot.as_ref().and_then(|snap| {
            if self.active_tab == InspectorTab::Cell {
                snap.fields
                    .get(snap.active_col)
                    .and_then(|(col, _, _)| cell_edit_block_reason(snap, col))
            } else {
                match snap.target {
                    InspectorTarget::Loaded(_) => snap.edit_blocked,
                    InspectorTarget::Draft(_) => snap.insert_blocked,
                    InspectorTarget::ReadOnly(_) => {
                        Some(snap.edit_blocked.unwrap_or(tr("Read-only result")))
                    }
                }
            }
        });

        div()
            .flex_none()
            .flex()
            .flex_col()
            .border_b_1()
            .border_color(rgb(p.border))
            .bg(rgb(p.tabbar))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .px_2p5()
                    .py_1p5()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_0p5()
                            .p(px(2.))
                            .corner_md()
                            .bg(rgb(p.bg))
                            .border_1()
                            .border_color(rgb(p.border))
                            .child(seg_btn("insp-tab-cell", tr("Cell"), InspectorTab::Cell))
                            .child(seg_btn("insp-tab-row", tr("Row"), InspectorTab::Row)),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .when_some(badge, |d, (text, color)| {
                                d.child(
                                    div()
                                        .px_1p5()
                                        .py(px(1.))
                                        .rounded_full()
                                        .bg(with_alpha(color, 0.14))
                                        .type_role(TypeRole::Micro)
                                        .text_color(rgb(color))
                                        .child(text),
                                )
                            })
                            .child(
                                icon_button("inspector-close", IconName::X, tr("Close inspector (Esc)"))
                                    .size(ButtonSize::IconSm)
                                    .on_click(cx.listener(|_, _: &ClickEvent, _, cx| {
                                        cx.emit(CellInspectorEvent::Close);
                                    })),
                            ),
                    ),
            )
            .child(
                div()
                    .px_3()
                    .pb_1p5()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_1p5()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_family(mono_font(cx))
                            .type_role(TypeRole::Secondary)
                            .text_color(rgb(p.muted))
                            .child(breadcrumb),
                    )
                    .when_some(lock_reason, |d, reason| {
                        d.child(
                            div()
                                .id("insp-readonly-badge")
                                .flex_none()
                                .flex()
                                .items_center()
                                .gap_1()
                                .px_1p5()
                                .py(px(1.))
                                .corner_sm()
                                .bg(with_alpha(p.warning, 0.14))
                                .type_role(TypeRole::Micro)
                                .text_color(rgb(p.warning))
                                .tooltip(move |window, cx| {
                                    tooltip_sized(Tooltip::new(reason)).build(window, cx)
                                })
                                .child(tr("read-only")),
                        )
                    }),
            )
    }

    // -------------------------------------------------------------------------
    // Rendering: Cell Tab
    // -------------------------------------------------------------------------

    fn render_cell_tab(
        &self,
        snap: &InspectorSnapshot,
        p: &Palette,
        mono: SharedString,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some((col, state, staged)) = snap.fields.get(snap.active_col) else {
            return empty_inspector_note(p, tr("No column selected"));
        };
        let block_reason = cell_edit_block_reason(snap, col);
        let editable = block_reason.is_none();
        let nullable = is_column_nullable(col);
        let is_draft = matches!(snap.target, InspectorTarget::Draft(_));
        let current_val = state.as_value().cloned().unwrap_or(Value::Null);
        let kind = classify_column(col, &current_val);

        let state_bar = div()
            .flex_none()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap_1p5()
            .pb_2()
            .border_b_1()
            .border_color(rgb(p.border))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .when(state.is_default(), |d| {
                        d.child(pill_badge("DEFAULT", p.muted))
                    })
                    .when(state.is_null(), |d| d.child(pill_badge("NULL", p.muted)))
                    .when(!state.is_default() && !state.is_null(), |d| {
                        d.child(
                            div()
                                .type_role(TypeRole::Secondary)
                                .text_color(rgb(p.muted))
                                .child(rich_kind_label(kind)),
                        )
                    }),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .when(is_draft && !state.is_default(), |d| {
                        let col_name = col.name.clone();
                        let mut btn = ghost_button("cell-use-default", tr("Use DEFAULT"), None)
                            .disabled(!editable);
                        if let Some(reason) = block_reason {
                            btn = btn.tooltip(reason);
                        }
                        d.child(btn.on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                            cx.emit(CellInspectorEvent::ClearDraftField {
                                col: col_name.clone(),
                            });
                        })))
                    })
                    .when(nullable && !state.is_null(), |d| {
                        let col_name = col.name.clone();
                        let mut btn = ghost_button("cell-set-null", tr("Set NULL"), Some(IconName::Ban))
                            .disabled(!editable);
                        if let Some(reason) = block_reason {
                            btn = btn.tooltip(reason);
                        }
                        d.child(btn.on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                            cx.emit(CellInspectorEvent::StageValue {
                                col: col_name.clone(),
                                value: Value::Null,
                            });
                        })))
                    })
                    .when(!is_draft && *staged, |d| {
                        let col_name = col.name.clone();
                        let mut btn =
                            ghost_button("cell-revert", tr("Revert cell"), Some(IconName::RotateCcw))
                                .disabled(!editable);
                        if let Some(reason) = block_reason {
                            btn = btn.tooltip(reason);
                        }
                        d.child(btn.on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                            cx.emit(CellInspectorEvent::RevertCell {
                                col: col_name.clone(),
                            });
                        })))
                    }),
            );

        let editor_body = match kind {
            RichKind::Json => self.render_json_cell(state, editable, block_reason, p, mono, cx),
            RichKind::Array => {
                self.render_array_cell(state, editable, block_reason, p, mono, cx)
            }
            RichKind::Binary => self.render_binary_cell(state, editable, block_reason, p, mono, cx),
            RichKind::Bool => self.render_bool_cell(col, &current_val, editable, block_reason, mono, cx),
            RichKind::Enum => self.render_enum_cell(col, &current_val, editable, block_reason, p, mono, cx),
            RichKind::Set => self.render_set_cell(col, editable, block_reason, p, mono, cx),
            RichKind::Date | RichKind::Time | RichKind::Timestamp => {
                self.render_temporal_cell(kind, editable, block_reason, p, mono, cx)
            }
            RichKind::Number => self.render_number_cell(editable, p, mono),
            RichKind::Text => self.render_text_cell(state, editable, p, mono, cx),
        };

        div()
            .id("inspector-cell-scroll")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .p_3()
            .flex()
            .flex_col()
            .gap_2p5()
            .child(state_bar)
            .child(editor_body)
            .into_any_element()
    }

    fn render_json_cell(
        &self,
        state: &FieldState,
        editable: bool,
        block_reason: Option<&'static str>,
        p: &Palette,
        mono: SharedString,
        cx: &mut Context<Self>,
    ) -> Div {
        let mode_btn = |id: &'static str, label: &'static str, mode: JsonViewMode| {
            MantaButton::new(id)
                .label(label)
                .ghost()
                .selected(self.json_view_mode == mode)
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.json_view_mode = mode;
                    cx.notify();
                }))
        };

        let copy_text = match state.as_value() {
            Some(Value::Json(v)) => serde_json::to_string_pretty(v).ok(),
            Some(Value::Text(s)) => Some(s.clone()),
            _ => None,
        };

        let toolbar = div()
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_0p5()
                    .p(px(2.))
                    .corner_md()
                    .bg(rgb(p.bg))
                    .border_1()
                    .border_color(rgb(p.border))
                    .child(mode_btn("insp-json-tree", tr("Tree"), JsonViewMode::Tree))
                    .child(mode_btn("insp-json-raw", tr("Raw"), JsonViewMode::Raw)),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .when_some(copy_text, |d, text| {
                        d.child(
                            ghost_button("insp-json-copy", tr("Copy"), Some(IconName::Copy))
                                .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
                                })),
                        )
                    }),
            );

        let content = match self.json_view_mode {
            JsonViewMode::Tree => self.render_json_tree(editable, block_reason, p, mono, cx),
            JsonViewMode::Raw => self.render_json_raw(editable, block_reason, p, mono, cx),
        };

        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(toolbar)
            .when_some(self.json_tree_error.clone(), |d, err| {
                d.child(inline_error_banner(p, err))
            })
            .child(content)
    }

    fn render_json_tree(
        &self,
        editable: bool,
        block_reason: Option<&'static str>,
        p: &Palette,
        mono: SharedString,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        match self.current_json_root() {
            Err(err) => div()
                .flex()
                .flex_col()
                .gap_2()
                .child(inline_error_banner(p, err))
                .child(
                    ghost_button("insp-json-to-raw", tr("Open in Raw editor"), Some(IconName::Code))
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.json_view_mode = JsonViewMode::Raw;
                            cx.notify();
                        })),
                )
                .into_any_element(),
            Ok(None) => div()
                .p_3()
                .corner_md()
                .border_1()
                .border_color(rgb(p.border))
                .bg(rgb(p.bg))
                .flex()
                .flex_col()
                .gap_2()
                .child(
                    div()
                        .type_role(TypeRole::Secondary)
                        .italic()
                        .text_color(rgb(p.muted))
                        .child(tr("No JSON value set.")),
                )
                .when(editable, |d| {
                    d.child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .child(
                                ghost_button("insp-json-init-obj", tr("Initialize {}"), None)
                                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                        this.stage_json_value(serde_json::json!({}), cx);
                                    })),
                            )
                            .child(
                                ghost_button("insp-json-init-arr", tr("Initialize []"), None)
                                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                        this.stage_json_value(serde_json::json!([]), cx);
                                    })),
                            ),
                    )
                })
                .into_any_element(),
            Ok(Some(root)) => {
                let mut rows = Vec::new();
                flatten_json_tree(&root, Vec::new(), 0, "root".to_string(), &self.json_collapsed, &mut rows);

                let add_row = self.adding_json_at.as_ref().map(|(target_path, is_obj)| {
                    div()
                        .p_2()
                        .corner_md()
                        .border_1()
                        .border_color(rgb(p.accent))
                        .bg(rgb(p.bg))
                        .flex()
                        .flex_col()
                        .gap_1p5()
                        .child(
                            div()
                                .type_role(TypeRole::Body)
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(p.text))
                                .child(if *is_obj {
                                    trf!("Add field to {path}", path = json_path_display(target_path))
                                } else {
                                    trf!("Append item to {path}", path = json_path_display(target_path))
                                }),
                        )
                        .when(*is_obj, |d| {
                            d.child(
                                div().font_family(mono.clone()).child(
                                    Input::new(&self.json_add_key_input)
                                        .manta_input(InputSize::Regular),
                                ),
                            )
                        })
                        .child(div().font_family(mono.clone()).child(
                            Input::new(&self.json_add_val_input).manta_input(InputSize::Regular),
                        ))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_end()
                                .gap_1()
                                .child(
                                    ghost_button("insp-json-add-cancel", tr("Cancel"), None)
                                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                            this.adding_json_at = None;
                                            cx.notify();
                                        })),
                                )
                                .child(
                                    primary_button("insp-json-add-ok", tr("Add"), None)
                                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                            this.commit_json_add_child(cx);
                                        })),
                                ),
                        )
                });

                div()
                    .flex()
                    .flex_col()
                    .gap_1p5()
                    .children(add_row)
                    .child(
                        div()
                            .p_1p5()
                            .corner_md()
                            .border_1()
                            .border_color(rgb(p.border))
                            .bg(rgb(p.bg))
                            .flex()
                            .flex_col()
                            .gap_0p5()
                            .children(rows.into_iter().enumerate().map(|(idx, node)| {
                                self.render_json_tree_row(idx, node, editable, block_reason, p, mono.clone(), cx)
                            })),
                    )
                    .into_any_element()
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_json_tree_row(
        &self,
        idx: usize,
        node: JsonTreeRow,
        editable: bool,
        block_reason: Option<&'static str>,
        p: &Palette,
        mono: SharedString,
        cx: &mut Context<Self>,
    ) -> Div {
        let indent = (node.depth as f32) * 14.0;
        let path_key = json_path_key(&node.path);
        let is_collapsed = self.json_collapsed.contains(&path_key);
        let is_root = node.path.is_empty();
        let is_editing = self.editing_json_path.as_ref() == Some(&node.path);

        let mono_px = mono_font_size(cx);

        let value_el: AnyElement = if node.is_container {
            let summary = match &node.value {
                serde_json::Value::Object(_) => format!("{{{}}}", node.child_count),
                serde_json::Value::Array(_) => format!("[{}]", node.child_count),
                _ => String::new(),
            };
            div()
                .type_role(TypeRole::Secondary)
                .text_color(rgb(p.muted))
                .child(summary)
                .into_any_element()
        } else if is_editing {
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .items_center()
                .gap_1()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .font_family(mono.clone())
                        .child(Input::new(&self.json_leaf_input).manta_input(InputSize::Regular)),
                )
                .child(
                    icon_button(("insp-leaf-ok", idx), IconName::Check, tr("Stage value"))
                        .size(ButtonSize::IconSm)
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.commit_json_leaf_edit(cx);
                        })),
                )
                .child(
                    icon_button(("insp-leaf-cancel", idx), IconName::X, tr("Cancel"))
                        .size(ButtonSize::IconSm)
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.editing_json_path = None;
                            this.editing_json_bson_kind = None;
                            cx.notify();
                        })),
                )
                .into_any_element()
        } else {
            let bson_kind = bson_wrapper_kind(&node.value);
            let (text, color, italic) = json_leaf_style(&node.value, p);
            let leaf_path = node.path.clone();
            let leaf_val = node.value.clone();
            div()
                .id(("insp-json-leaf", idx))
                .flex_1()
                .min_w_0()
                .flex()
                .items_center()
                .gap_1()
                .px_1()
                .corner_sm()
                .when(editable, |d| {
                    d.cursor_pointer()
                        .hover(|s| s.bg(rgb(p.hover)))
                        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                            this.start_json_leaf_edit(leaf_path.clone(), &leaf_val, window, cx);
                        }))
                })
                .when(!editable && block_reason.is_some(), |d| {
                    let tip = block_reason.unwrap_or_default();
                    d.tooltip(move |window, cx| tooltip_sized(Tooltip::new(tip)).build(window, cx))
                })
                .when_some(bson_kind, |d, kind| {
                    d.child(pill_badge(kind.label(), bson_badge_color(kind, p)).flex_none())
                })
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .font_family(mono.clone())
                        .text_size(px(mono_px))
                        .text_color(rgb(color))
                        .when(italic, |d| d.italic())
                        .child(text),
                )
                .into_any_element()
        };

        let is_object = matches!(node.value, serde_json::Value::Object(_));
        let add_path = node.path.clone();
        let remove_path = node.path.clone();

        div()
            .group("json-node")
            .pl(px(indent))
            .py_0p5()
            .px_1()
            .corner_sm()
            .hover(|s| s.bg(rgb(p.hover)))
            .flex()
            .items_center()
            .gap_1()
            .child(if node.is_container {
                let toggle_key = path_key.clone();
                div()
                    .id(("insp-json-toggle", idx))
                    .w(px(14.))
                    .h(px(14.))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .text_color(rgb(p.muted))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        if this.json_collapsed.contains(&toggle_key) {
                            this.json_collapsed.remove(&toggle_key);
                        } else {
                            this.json_collapsed.insert(toggle_key.clone());
                        }
                        cx.notify();
                    }))
                    .child(Icon::new(if is_collapsed {
                        IconName::ChevronRight
                    } else {
                        IconName::ChevronDown
                    }).size_3())
                    .into_any_element()
            } else {
                div().w(px(14.)).flex_none().into_any_element()
            })
            .child(
                div()
                    .flex_none()
                    .max_w(ui_rem(120.))
                    .truncate()
                    .font_family(mono)
                    .text_size(px(mono_px))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(p.text))
                    .child(format!("{}:", node.label)),
            )
            .child(value_el)
            .when(editable && node.is_container, |d| {
                d.child(
                    icon_button(
                        ("insp-json-add", idx),
                        IconName::Plus,
                        if is_object { tr("Add field") } else { tr("Add item") },
                    )
                    .size(ButtonSize::IconSm)
                    .flex_none()
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        this.start_json_add_child(add_path.clone(), is_object, window, cx);
                    })),
                )
            })
            .when(editable && !is_root, |d| {
                d.child(
                    icon_button(("insp-json-del", idx), IconName::X, tr("Remove"))
                        .size(ButtonSize::IconSm)
                        .flex_none()
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.remove_json_node(&remove_path, cx);
                        })),
                )
            })
    }

    fn render_json_raw(
        &self,
        editable: bool,
        block_reason: Option<&'static str>,
        p: &Palette,
        mono: SharedString,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let raw = self.json_raw_input.read(cx).value();
        let raw_empty = raw.trim().is_empty();
        let can_stage = can_stage_json_raw(editable, &raw, self.json_raw_error.as_deref());
        let mut stage_btn = primary_button("insp-json-stage", tr("Stage JSON Edit"), None)
            .disabled(!can_stage);
        if let Some(reason) = block_reason {
            stage_btn = stage_btn.tooltip(reason);
        }

        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div().font_family(mono).child(
                    Textarea::new(&self.json_raw_input)
                        .small()
                        .h(px(260.))
                        .readonly(!editable),
                ),
            )
            .when_some(self.json_raw_error.clone(), |d, err| {
                d.child(inline_error_banner(p, err))
            })
            .when(self.json_raw_error.is_none(), |d| {
                d.child(if raw_empty {
                    div()
                        .type_role(TypeRole::Secondary)
                        .text_color(rgb(p.muted))
                        .child(tr("Empty — enter valid JSON"))
                } else {
                    div()
                        .type_role(TypeRole::Secondary)
                        .text_color(rgb(p.success))
                        .child(tr("Valid JSON"))
                })
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        ghost_button("insp-json-format", tr("Format"), Some(IconName::Braces))
                            .disabled(!editable || raw_empty)
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.format_json_raw(window, cx);
                            })),
                    )
                    .child(
                        stage_btn.on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.stage_json_raw(cx);
                        })),
                    ),
            )
            .into_any_element()
    }

    fn render_array_cell(
        &self,
        state: &FieldState,
        editable: bool,
        block_reason: Option<&'static str>,
        p: &Palette,
        mono: SharedString,
        cx: &mut Context<Self>,
    ) -> Div {
        let items_opt = self.current_array_items();
        let Some(items) = items_opt else {
            return div()
                .flex()
                .flex_col()
                .gap_2()
                .child(
                    div()
                        .px_2()
                        .py_1()
                        .corner_sm()
                        .bg(with_alpha(p.muted, 0.14))
                        .type_role(TypeRole::Secondary)
                        .text_color(rgb(p.muted))
                        .child(tr("Multi-dimensional or custom array syntax — editing as raw text.")),
                )
                .child(
                    div().font_family(mono).child(
                        Textarea::new(&self.array_fallback_input)
                            .small()
                            .h(px(180.))
                            .readonly(!editable),
                    ),
                );
        };

        let mut add_btn = ghost_button("insp-arr-add", tr("Add item"), Some(IconName::Plus))
            .disabled(!editable);
        if let Some(reason) = block_reason {
            add_btn = add_btn.tooltip(reason);
        }

        let mono_px = mono_font_size(cx);

        div()
            .flex()
            .flex_col()
            .gap_2()
            .when(items.is_empty(), |d| {
                d.child(
                    div()
                        .p_3()
                        .corner_md()
                        .border_1()
                        .border_color(rgb(p.border))
                        .bg(rgb(p.bg))
                        .type_role(TypeRole::Secondary)
                        .italic()
                        .text_color(rgb(p.muted))
                        .child(if state.is_null() {
                            tr("Array is NULL.")
                        } else if state.is_default() {
                            tr("Array uses column DEFAULT.")
                        } else {
                            tr("Empty array {}.")
                        }),
                )
            })
            .when(!items.is_empty(), |d| {
                d.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .children(items.iter().enumerate().map(|(idx, item)| {
                            let is_null = item.is_none();
                            let input_opt = self.array_inputs.get(idx);
                            div()
                                .flex()
                                .items_center()
                                .gap_1p5()
                                .child(
                                    div()
                                        .w(ui_rem(30.))
                                        .flex_none()
                                        .font_family(mono.clone())
                                        .type_role(TypeRole::Micro)
                                        .text_color(rgb(p.muted))
                                        .child(format!("[{idx}]")),
                                )
                                .child(if is_null {
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .px_2()
                                        .py_1()
                                        .corner_sm()
                                        .border_1()
                                        .border_color(rgb(p.border))
                                        .bg(rgb(p.bg))
                                        .font_family(mono.clone())
                                        .text_size(px(mono_px))
                                        .italic()
                                        .text_color(rgb(p.muted))
                                        .child("NULL")
                                        .into_any_element()
                                } else if let Some(inp) = input_opt {
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .font_family(mono.clone())
                                        .child(
                                            Input::new(inp)
                                                .manta_input(InputSize::Regular)
                                                .disabled(!editable),
                                        )
                                        .into_any_element()
                                } else {
                                    div().flex_1().into_any_element()
                                })
                                .when(editable, |row| {
                                    row.child(
                                        MantaButton::new(("insp-arr-null", idx))
                                            .label("NULL")
                                            .ghost()
                                            .selected(is_null)
                                            .on_click(cx.listener(
                                                move |this, _: &ClickEvent, window, cx| {
                                                    this.toggle_array_item_null(idx, window, cx);
                                                },
                                            )),
                                    )
                                    .child(
                                        icon_button(
                                            ("insp-arr-del", idx),
                                            IconName::X,
                                            tr("Remove item"),
                                        )
                                        .size(ButtonSize::IconSm)
                                        .on_click(cx.listener(
                                            move |this, _: &ClickEvent, window, cx| {
                                                this.remove_array_item(idx, window, cx);
                                            },
                                        )),
                                    )
                                })
                        })),
                )
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(add_btn.on_click(cx.listener(
                        |this, _: &ClickEvent, window, cx| {
                            this.add_array_item(window, cx);
                        },
                    )))
                    .child(
                        div()
                            .type_role(TypeRole::Secondary)
                            .text_color(rgb(p.muted))
                            .child(trf!("{n} items", n = items.len())),
                    ),
            )
    }

    fn render_binary_cell(
        &self,
        state: &FieldState,
        editable: bool,
        block_reason: Option<&'static str>,
        p: &Palette,
        mono: SharedString,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut load_btn = ghost_button("insp-bin-load", tr("Load from file…"), Some(IconName::FileUp))
            .disabled(!editable);
        if let Some(reason) = block_reason {
            load_btn = load_btn.tooltip(reason);
        }

        let has_bytes = self.cached_binary.is_some();
        let save_btn = ghost_button("insp-bin-save", tr("Save to file…"), Some(IconName::FileDown))
            .disabled(!has_bytes);
        let copy_hex_btn = ghost_button("insp-bin-copy", tr("Copy Hex"), Some(IconName::Copy))
            .disabled(!has_bytes);

        let mono_px = mono_font_size(cx);
        let body = match self.cached_binary.as_ref() {
            None => div()
                .p_3()
                .corner_md()
                .border_1()
                .border_color(rgb(p.border))
                .bg(rgb(p.bg))
                .type_role(TypeRole::Secondary)
                .italic()
                .text_color(rgb(p.muted))
                .child(if state.is_null() {
                    tr("Binary value is NULL. Load a file to populate bytes.")
                } else if state.is_default() {
                    tr("Uses column DEFAULT. Load a file to set bytes.")
                } else {
                    tr("Empty binary payload (0 bytes).")
                }),
            Some(cached) => {
                let image_eligible =
                    cached.detected.is_some() && cached.bytes.len() <= IMAGE_PREVIEW_MAX_BYTES;
                let oversized_image =
                    cached.detected.is_some() && cached.bytes.len() > IMAGE_PREVIEW_MAX_BYTES;

                let mode_bar = image_eligible.then(|| {
                    let toggle = |id: &'static str, label: &'static str, mode: BinaryViewMode| {
                        MantaButton::new(id)
                            .label(label)
                            .ghost()
                            .selected(self.binary_view_mode == mode)
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.binary_view_mode = mode;
                                cx.notify();
                            }))
                    };
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_0p5()
                                .p(px(2.))
                                .corner_md()
                                .bg(rgb(p.bg))
                                .border_1()
                                .border_color(rgb(p.border))
                                .child(toggle("insp-bin-img", tr("Image"), BinaryViewMode::Image))
                                .child(toggle("insp-bin-hex", tr("Hex"), BinaryViewMode::Hex)),
                        )
                        .child(
                            div()
                                .type_role(TypeRole::Secondary)
                                .text_color(rgb(p.muted))
                                .child(binary_summary_label(cached)),
                        )
                });

                let viewer = if image_eligible && self.binary_view_mode == BinaryViewMode::Image {
                    let muted = p.muted;
                    let img_el = match cached.gpui_image.as_ref() {
                        Some(image_arc) => div()
                            .p_2()
                            .corner_md()
                            .border_1()
                            .border_color(rgb(p.border))
                            .bg(rgb(p.bg))
                            .flex()
                            .items_center()
                            .justify_center()
                            .min_h(px(140.))
                            .max_h(px(260.))
                            .child(
                                img(image_arc.clone())
                                    .max_w_full()
                                    .max_h(px(240.))
                                    .object_fit(ObjectFit::Contain)
                                    .with_fallback(move || {
                                        div()
                                            .type_role(TypeRole::Secondary)
                                            .text_color(rgb(muted))
                                            .child(tr("Image preview unavailable"))
                                            .into_any_element()
                                    }),
                            )
                            .into_any_element(),
                        None => div().into_any_element(),
                    };
                    div()
                        .flex()
                        .flex_col()
                        .gap_1p5()
                        .child(img_el)
                        .child(
                            div()
                                .type_role(TypeRole::Secondary)
                                .text_color(rgb(p.muted))
                                .child(binary_summary_label(cached)),
                        )
                } else {
                    let lines: Vec<String> = cached
                        .hex_dump
                        .lines()
                        .map(str::to_string)
                        .collect();
                    let line_count = lines.len();
                    let remaining = cached.bytes.len().saturating_sub(cached.hex_limit);
                    let hex_box = if lines.is_empty() {
                        div()
                            .p_3()
                            .corner_md()
                            .border_1()
                            .border_color(rgb(p.border))
                            .bg(rgb(p.bg))
                            .type_role(TypeRole::Secondary)
                            .italic()
                            .text_color(rgb(p.muted))
                            .child(tr("0 bytes"))
                            .into_any_element()
                    } else {
                        let mono_hex = mono.clone();
                        let text_col = p.text;
                        let hex_row_h = (mono_px * 1.4).round().max(18.0);
                        div()
                            .h(px(240.))
                            .p_1p5()
                            .corner_md()
                            .border_1()
                            .border_color(rgb(p.border))
                            .bg(rgb(p.bg))
                            .child(
                                uniform_list(
                                    "insp-hex-lines",
                                    line_count,
                                    move |range, _, _| {
                                        range
                                            .filter_map(|i| lines.get(i))
                                            .map(|line| {
                                                div()
                                                    .h(px(hex_row_h))
                                                    .font_family(mono_hex.clone())
                                                    .text_size(px(mono_px))
                                                    .text_color(rgb(text_col))
                                                    .whitespace_nowrap()
                                                    .child(line.clone())
                                                    .into_any_element()
                                            })
                                            .collect()
                                    },
                                )
                                .size_full(),
                            )
                            .into_any_element()
                    };

                    div()
                        .flex()
                        .flex_col()
                        .gap_1p5()
                        .when(oversized_image, |d| {
                            d.child(
                                div()
                                    .px_2()
                                    .py_1()
                                    .corner_sm()
                                    .bg(with_alpha(p.warning, 0.12))
                                    .type_role(TypeRole::Secondary)
                                    .text_color(rgb(p.warning))
                                    .child(tr("Image preview disabled (> 10 MiB)")),
                            )
                        })
                        .child(hex_box)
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
                                        .child(trf!(
                                            "Showing {shown} of {total}",
                                            shown = format_bytes_compact(
                                                cached.bytes.len().min(cached.hex_limit)
                                            ),
                                            total = format_bytes_compact(cached.bytes.len())
                                        )),
                                )
                                .when(remaining > 0, |d| {
                                    d.child(
                                        ghost_button("insp-hex-more", tr("Load more"), None)
                                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                                this.load_more_hex(cx);
                                            })),
                                    )
                                }),
                        )
                };

                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .children(mode_bar)
                    .child(viewer)
            }
        };

        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_1()
                    .child(load_btn.on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.load_binary_from_file(window, cx);
                    })))
                    .child(save_btn.on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.save_binary_to_file(window, cx);
                    })))
                    .child(copy_hex_btn.on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        if let Some(cached) = &this.cached_binary {
                            cx.write_to_clipboard(ClipboardItem::new_string(format_cell(
                                &Value::Bytes(cached.bytes.clone()),
                            )));
                            this.binary_status = Some(tr("Copied hex to clipboard").into());
                            cx.notify();
                        }
                    }))),
            )
            .when_some(self.binary_error.clone(), |d, err| {
                d.child(inline_error_banner(p, err))
            })
            .when_some(self.binary_status.clone(), |d, msg| {
                d.child(
                    div()
                        .type_role(TypeRole::Secondary)
                        .text_color(rgb(p.muted))
                        .child(msg),
                )
            })
            .child(body)
    }

    fn render_bool_cell(
        &self,
        col: &ColumnInfo,
        current: &Value,
        editable: bool,
        block_reason: Option<&'static str>,
        mono: SharedString,
        cx: &mut Context<Self>,
    ) -> Div {
        let cur = parse_bool_value(current);
        let col_info = col.clone();
        let current_val = current.clone();
        let bool_btn = |id: &'static str, label: &'static str, target: bool| {
            let active = cur == Some(target);
            let c_info = col_info.clone();
            let c_val = current_val.clone();
            let mut btn = MantaButton::new(id)
                .label(label)
                .outline()
                .selected(active)
                .disabled(!editable);
            if let Some(reason) = block_reason {
                btn = btn.tooltip(reason);
            }
            btn.on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                let val = bool_commit_value(&c_info, &c_val, target);
                cx.emit(CellInspectorEvent::StageValue {
                    col: c_info.name.clone(),
                    value: val,
                });
            }))
        };

        div()
            .flex()
            .items_center()
            .gap_2()
            .font_family(mono)
            .child(bool_btn("insp-bool-true", "true", true))
            .child(bool_btn("insp-bool-false", "false", false))
    }

    #[allow(clippy::too_many_arguments)]
    fn render_enum_cell(
        &self,
        col: &ColumnInfo,
        current: &Value,
        editable: bool,
        block_reason: Option<&'static str>,
        p: &Palette,
        mono: SharedString,
        cx: &mut Context<Self>,
    ) -> Div {
        let query = self.enum_search_input.read(cx).value().to_string();
        let filtered = filter_enum_values(&col.enum_values, &query);
        let cur_str = value_as_option_string(current);
        let col_name = col.name.clone();

        div()
            .flex()
            .flex_col()
            .gap_1p5()
            .when(col.enum_values.len() > ENUM_SEARCH_THRESHOLD, |d| {
                d.child(
                    Input::new(&self.enum_search_input)
                        .manta_input(InputSize::Regular)
                        .cleanable(true)
                        .prefix(Icon::new(IconName::Search).size_3p5()),
                )
            })
            .child(
                div()
                    .p_1()
                    .corner_md()
                    .border_1()
                    .border_color(rgb(p.border))
                    .bg(rgb(p.bg))
                    .flex()
                    .flex_col()
                    .gap_0p5()
                    .when(col.enum_values.is_empty(), |d| {
                        d.child(
                            div()
                                .p_2()
                                .type_role(TypeRole::Secondary)
                                .text_color(rgb(p.muted))
                                .child(tr("No enum values available.")),
                        )
                    })
                    .children(filtered.into_iter().enumerate().map(|(i, val)| {
                        let active = cur_str.as_deref() == Some(val);
                        let chosen = val.to_string();
                        let col_target = col_name.clone();
                        div()
                            .id(("insp-enum-opt", i))
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .px_2()
                            .py_1()
                            .corner_sm()
                            .when(active, |d| d.bg(rgb(p.selected)))
                            .when(editable, |d| {
                                d.cursor_pointer()
                                    .hover(|s| s.bg(rgb(p.hover)))
                                    .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                                        cx.emit(CellInspectorEvent::StageValue {
                                            col: col_target.clone(),
                                            value: Value::Text(chosen.clone()),
                                        });
                                    }))
                            })
                            .when(!editable && block_reason.is_some(), |d| {
                                let tip = block_reason.unwrap_or_default();
                                d.tooltip(move |window, cx| {
                                    tooltip_sized(Tooltip::new(tip)).build(window, cx)
                                })
                            })
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .font_family(mono.clone())
                                    .type_role(TypeRole::Body)
                                    .text_color(rgb(p.text))
                                    .child(val.to_string()),
                            )
                            .when(active, |d| {
                                d.child(
                                    Icon::new(IconName::Check)
                                        .size_3()
                                        .flex_none()
                                        .text_color(rgb(p.accent)),
                                )
                            })
                    })),
            )
    }

    fn render_set_cell(
        &self,
        col: &ColumnInfo,
        editable: bool,
        block_reason: Option<&'static str>,
        p: &Palette,
        mono: SharedString,
        cx: &mut Context<Self>,
    ) -> Div {
        let members = col.enum_values.clone();
        let col_name = col.name.clone();
        let mut apply_btn = primary_button("insp-set-apply", tr("Apply SET"), None)
            .disabled(!editable);
        if let Some(reason) = block_reason {
            apply_btn = apply_btn.tooltip(reason);
        }

        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .p_1p5()
                    .corner_md()
                    .border_1()
                    .border_color(rgb(p.border))
                    .bg(rgb(p.bg))
                    .flex()
                    .flex_col()
                    .gap_0p5()
                    .children(col.enum_values.iter().enumerate().map(|(i, val)| {
                        let checked = self.set_selected.contains(val.as_str());
                        let owned = val.clone();
                        checkbox_sized(Checkbox::new(("insp-set-cb", i)))
                            .w_full()
                            .disabled(!editable)
                            .font_family(mono.clone())
                            .checked(checked)
                            .label(val.clone())
                            .on_change(cx.listener(move |this, is_checked: &bool, _, cx| {
                                if *is_checked {
                                    this.set_selected.insert(owned.clone());
                                } else {
                                    this.set_selected.remove(&owned);
                                }
                                cx.notify();
                            }))
                    })),
            )
            .child(
                div().flex().justify_end().child(apply_btn.on_click(
                    cx.listener(move |this, _: &ClickEvent, _, cx| {
                        let joined = format_set_values(&members, &this.set_selected);
                        cx.emit(CellInspectorEvent::StageValue {
                            col: col_name.clone(),
                            value: Value::Text(joined),
                        });
                    }),
                )),
            )
    }

    fn render_temporal_cell(
        &self,
        kind: RichKind,
        editable: bool,
        block_reason: Option<&'static str>,
        p: &Palette,
        mono: SharedString,
        cx: &mut Context<Self>,
    ) -> Div {
        let show_calendar = matches!(kind, RichKind::Date | RichKind::Timestamp);
        let show_time = matches!(kind, RichKind::Time | RichKind::Timestamp);
        let today = today_for_mode(self.cal_tz_mode);
        let active_offset = if kind == RichKind::Date {
            None
        } else {
            resolve_commit_offset(self.cal_preserved_offset, self.cal_has_tz, self.cal_tz_mode)
        };

        let tz_chip = |id: &'static str, label: &'static str, mode: TzMode| {
            let active = self.cal_tz_mode == mode;
            div()
                .id(id)
                .px_1p5()
                .py_0p5()
                .corner_sm()
                .cursor_pointer()
                .text_role(TypeRole::Micro)
                .font_weight(if active {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::NORMAL
                })
                .when(active, |d| {
                    d.bg(with_alpha(p.accent, 0.16)).text_color(rgb(p.accent))
                })
                .when(!active, |d| {
                    d.text_color(rgb(p.muted)).hover(|s| s.bg(rgb(p.hover)))
                })
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.set_cal_tz_mode(mode, cx);
                }))
                .child(label)
        };

        let tz_row = div()
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(
                        Icon::new(if show_calendar {
                            IconName::Calendar
                        } else {
                            IconName::Clock
                        })
                        .size_3()
                        .text_color(rgb(p.muted)),
                    )
                    .when_some(active_offset, |d, off| {
                        d.child(
                            div()
                                .px_1()
                                .corner_sm()
                                .bg(with_alpha(p.muted, 0.14))
                                .font_family(mono.clone())
                                .type_role(TypeRole::Micro)
                                .text_color(rgb(p.muted))
                                .child(off.to_string()),
                        )
                    }),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_0p5()
                    .p_0p5()
                    .corner_sm()
                    .bg(rgb(p.bg))
                    .border_1()
                    .border_color(rgb(p.border))
                    .child(tz_chip("insp-tz-utc", "UTC", TzMode::Utc))
                    .child(tz_chip("insp-tz-local", tr("Local"), TzMode::Local)),
            );

        let calendar = show_calendar.then(|| {
            let days = calendar_month_cells(self.cal_view_year, self.cal_view_month);
            div()
                .p_2()
                .corner_md()
                .border_1()
                .border_color(rgb(p.border))
                .bg(rgb(p.bg))
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            icon_button("insp-cal-prev", IconName::ChevronLeft, tr("Previous month"))
                                .size(ButtonSize::IconSm)
                                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                    let (y, m) =
                                        step_month(this.cal_view_year, this.cal_view_month, -1);
                                    this.cal_view_year = y;
                                    this.cal_view_month = m;
                                    cx.notify();
                                })),
                        )
                        .child(
                            div()
                                .type_role(TypeRole::Body)
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(p.text))
                                .child(month_year_label(self.cal_view_year, self.cal_view_month)),
                        )
                        .child(
                            icon_button("insp-cal-next", IconName::ChevronRight, tr("Next month"))
                                .size(ButtonSize::IconSm)
                                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                    let (y, m) =
                                        step_month(this.cal_view_year, this.cal_view_month, 1);
                                    this.cal_view_year = y;
                                    this.cal_view_month = m;
                                    cx.notify();
                                })),
                        ),
                )
                .child(div().grid().grid_cols(7).gap_0p5().children(
                    WEEKDAYS.iter().map(|wd| {
                        div()
                            .h(ui_rem(20.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .type_role(TypeRole::Micro)
                            .text_color(rgb(p.muted))
                            .child(tr(wd))
                    }),
                ))
                .child(div().grid().grid_cols(7).gap_0p5().children(
                    days.into_iter().enumerate().map(|(idx, cell)| {
                        let is_selected = cell.date == self.cal_selected_date;
                        let is_today = cell.date == today;
                        let date = cell.date;
                        div()
                            .id(("insp-cal-day", idx))
                            .h(ui_rem(26.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .corner_sm()
                            .font_family(mono.clone())
                            .text_role(TypeRole::Secondary)
                            .when(editable, |d| d.cursor_pointer())
                            .when(is_selected, |d| {
                                d.bg(rgb(p.accent_fill))
                                    .text_color(rgb(p.on_accent))
                                    .font_weight(FontWeight::SEMIBOLD)
                            })
                            .when(!is_selected && is_today, |d| {
                                d.border_1()
                                    .border_color(rgb(p.accent))
                                    .text_color(rgb(p.accent))
                                    .hover(|s| s.bg(rgb(p.hover)))
                            })
                            .when(!is_selected && !is_today && cell.in_current_month, |d| {
                                d.text_color(rgb(p.text)).hover(|s| s.bg(rgb(p.hover)))
                            })
                            .when(!is_selected && !is_today && !cell.in_current_month, |d| {
                                d.text_color(with_alpha(p.muted, 0.5))
                                    .hover(|s| s.bg(rgb(p.hover)))
                            })
                            .when(editable, |d| {
                                d.on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                    this.cal_selected_date = date;
                                    this.cal_view_year = date.year();
                                    this.cal_view_month = date.month();
                                    if kind == RichKind::Date {
                                        this.apply_temporal(cx);
                                    } else {
                                        cx.notify();
                                    }
                                }))
                            })
                            .child(cell.date.day().to_string())
                    }),
                ))
        });

        let time_section = show_time.then(|| {
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(div().type_role(TypeRole::Body).text_color(rgb(p.muted)).child(tr("Time")))
                        .child(
                            div().flex_1().min_w_0().font_family(mono).child(
                                Input::new(&self.cal_time_input)
                                    .manta_input(InputSize::Regular)
                                    .disabled(!editable),
                            ),
                        ),
                )
                .when_some(self.cal_time_error.clone(), |d, err| {
                    d.child(inline_error_banner(p, err))
                })
        });

        let mut apply_btn = primary_button("insp-temp-apply", tr("Stage"), None)
            .disabled(!editable);
        if let Some(reason) = block_reason {
            apply_btn = apply_btn.tooltip(reason);
        }

        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(tz_row)
            .children(calendar)
            .children(time_section)
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_1()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .when(show_calendar, |d| {
                                d.child(
                                    ghost_button("insp-temp-today", tr("Today"), None)
                                        .disabled(!editable)
                                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                            this.set_cal_today(cx);
                                        })),
                                )
                            })
                            .when(show_time, |d| {
                                d.child(
                                    ghost_button("insp-temp-now", tr("Now"), None)
                                        .disabled(!editable)
                                        .on_click(cx.listener(
                                            |this, _: &ClickEvent, window, cx| {
                                                this.set_cal_now(window, cx);
                                            },
                                        )),
                                )
                            }),
                    )
                    .child(apply_btn.on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.apply_temporal(cx);
                    }))),
            )
    }

    fn render_number_cell(&self, editable: bool, p: &Palette, mono: SharedString) -> Div {
        div()
            .flex()
            .flex_col()
            .gap_1p5()
            .child(
                div().font_family(mono).child(
                    Input::new(&self.scalar_input)
                        .manta_input(InputSize::Regular)
                        .readonly(!editable),
                ),
            )
            .when_some(self.scalar_error.clone(), |d, err| {
                d.child(inline_error_banner(p, err))
            })
    }

    fn render_text_cell(
        &self,
        state: &FieldState,
        editable: bool,
        p: &Palette,
        mono: SharedString,
        cx: &mut Context<Self>,
    ) -> Div {
        let text = self.text_input.read(cx).value().to_string();
        let chars = text.chars().count();
        let lines = if text.is_empty() {
            0
        } else {
            text.lines().count() + usize::from(text.ends_with('\n'))
        };

        div()
            .flex()
            .flex_col()
            .gap_1p5()
            .child(
                div().font_family(mono).child(
                    Textarea::new(&self.text_input)
                        .small()
                        .h(px(240.))
                        .readonly(!editable),
                ),
            )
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
                            .child(trf!("{chars} chars · {lines} lines", chars = chars, lines = lines)),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .when(editable && (state.is_null() || state.is_default()), |d| {
                                d.child(
                                    ghost_button("insp-text-empty", tr("Set \"\""), None)
                                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                            this.emit_active_stage(Value::Text(String::new()), cx);
                                        })),
                                )
                            })
                            .child(
                                ghost_button("insp-text-copy", tr("Copy"), Some(IconName::Copy))
                                    .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                                        cx.write_to_clipboard(ClipboardItem::new_string(
                                            text.clone(),
                                        ));
                                    })),
                            ),
                    ),
            )
    }

    // -------------------------------------------------------------------------
    // Rendering: Row Tab
    // -------------------------------------------------------------------------

    fn render_row_tab(
        &self,
        snap: &InspectorSnapshot,
        p: &Palette,
        mono: SharedString,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let is_draft = matches!(snap.target, InspectorTarget::Draft(_));
        let shown_row: Vec<Value> = snap
            .fields
            .iter()
            .map(|(_, st, _)| st.as_value().cloned().unwrap_or(Value::Null))
            .collect();
        let cols: Vec<ColumnInfo> = snap.fields.iter().map(|(c, _, _)| c.clone()).collect();
        let query = self.row_filter_input.read(cx).value().to_string();
        let modified_count = snap.fields.iter().filter(|(_, _, staged)| *staged).count();
        let visible_indices = filter_row_fields(
            &cols,
            |c| snap.fields.get(c).is_some_and(|(_, _, staged)| *staged),
            |c| snap.fields.get(c).is_some_and(|(_, st, _)| st.is_null()),
            self.row_field_filter,
            &query,
        );
        let filter_active = self.row_field_filter != RowFieldFilter::All || !query.trim().is_empty();

        let filter_pill = |id: &'static str,
                           label: SharedString,
                           mode: RowFieldFilter| {
            let active = self.row_field_filter == mode;
            div()
                .id(id)
                .flex_none()
                .px_1p5()
                .py(px(2.))
                .corner_sm()
                .text_role(TypeRole::Micro)
                .cursor_pointer()
                .when(active, |d| {
                    d.bg(rgb(p.selected))
                        .text_color(rgb(p.text))
                        .font_weight(FontWeight::MEDIUM)
                })
                .when(!active, |d| {
                    d.text_color(rgb(p.muted))
                        .font_weight(FontWeight::NORMAL)
                        .hover(|s| s.bg(rgb(p.hover)).text_color(rgb(p.text)))
                })
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    if this.row_field_filter != mode {
                        this.row_field_filter = mode;
                        cx.notify();
                    }
                }))
                .child(label)
        };

        let modified_label: SharedString = if modified_count > 0 {
            trf!("Modified {n}", n = modified_count).into()
        } else {
            tr("Modified").into()
        };

        let filter_strip = div()
            .flex_none()
            .h(ui_rem(SUB_STRIP_HEIGHT))
            .px_2p5()
            .bg(rgb(p.sidebar2))
            .border_b_1()
            .border_color(rgb(p.border))
            .flex()
            .items_center()
            .gap_1p5()
            .child(
                div().flex_1().min_w(px(64.)).child(
                    Input::new(&self.row_filter_input)
                        .manta_input(InputSize::Regular)
                        .cleanable(true)
                        .prefix(Icon::new(IconName::Search).size_3()),
                ),
            )
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap_0p5()
                    .child(filter_pill("insp-row-filter-all", tr("All").into(), RowFieldFilter::All))
                    .child(filter_pill(
                        "insp-row-filter-mod",
                        modified_label,
                        RowFieldFilter::Modified,
                    ))
                    .child(filter_pill(
                        "insp-row-filter-nonnull",
                        tr("Non-Null").into(),
                        RowFieldFilter::NonNull,
                    )),
            );

        let field_rows: Vec<AnyElement> = visible_indices.into_iter().map(|c| {
            let (col, state, staged) = &snap.fields[c];
            let block_reason = cell_edit_block_reason(snap, col);
            let editable = block_reason.is_none();
            let nullable = is_column_nullable(col);
            let current_val = state.as_value().cloned().unwrap_or(Value::Null);
            let kind = classify_column(col, &current_val);
            let is_rich_complex = matches!(kind, RichKind::Json | RichKind::Array | RichKind::Binary)
                || matches!(&current_val, Value::Text(s) if s.contains('\n'));
            let can_use_default = is_draft && editable && !state.is_default();
            let can_set_null = editable && nullable && !state.is_null();
            let can_revert = !is_draft && editable && *staged;

            let fk_links: Vec<(usize, FkTarget)> = snap
                .schema
                .as_ref()
                .map(|schema| {
                    schema
                        .foreign_keys
                        .iter()
                        .enumerate()
                        .filter(|(_, fk)| fk.columns.iter().any(|name| name == &col.name))
                        .filter_map(|(idx, fk)| {
                            fk_target(
                                snap.engine,
                                snap.access,
                                &snap.database,
                                fk,
                                &cols,
                                &shown_row,
                            )
                            .map(|t| (idx, t))
                        })
                        .collect()
                })
                .unwrap_or_default();

            let value_editor = self.render_row_field_control(
                c,
                col,
                state,
                *staged,
                kind,
                editable,
                block_reason,
                p,
                mono.clone(),
                cx,
            );

            div()
                .id(("insp-row-col", c))
                .px_3()
                .py_2()
                .border_b_1()
                .border_color(rgb(p.border))
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_1p5()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .items_center()
                                .gap_1()
                                .when(col.is_primary_key, |d| {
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
                                        .type_role(TypeRole::Body)
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(rgb(p.text))
                                        .child(col.name.clone()),
                                )
                                .when(!col.data_type.is_empty(), |d| {
                                    d.child(
                                        div()
                                            .flex_none()
                                            .type_role(TypeRole::Micro)
                                            .text_color(rgb(p.muted))
                                            .child(col.data_type.to_lowercase()),
                                    )
                                })
                                .when(*staged, |d| {
                                    d.child(
                                        div()
                                            .flex_none()
                                            .w(px(6.))
                                            .h(px(6.))
                                            .rounded_full()
                                            .bg(rgb(p.staged)),
                                    )
                                }),
                        )
                        .child(
                            div()
                                .flex_none()
                                .flex()
                                .items_center()
                                .gap_1()
                                .when(is_rich_complex, |d| {
                                    d.child(
                                        ghost_button(("insp-row-inspect", c), tr("Inspect →"), None)
                                            .on_click(cx.listener(
                                                move |this, _: &ClickEvent, window, cx| {
                                                    this.set_tab(InspectorTab::Cell, window, cx);
                                                    cx.emit(CellInspectorEvent::FocusColumn(c));
                                                },
                                            )),
                                    )
                                })
                                .when(can_use_default, |d| {
                                    let col_name = col.name.clone();
                                    d.child(
                                        ghost_button(("insp-row-def", c), tr("Use DEFAULT"), None)
                                            .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                                                cx.emit(CellInspectorEvent::ClearDraftField {
                                                    col: col_name.clone(),
                                                });
                                            })),
                                    )
                                })
                                .when(can_set_null, |d| {
                                    let col_name = col.name.clone();
                                    d.child(
                                        ghost_button(("insp-row-null", c), tr("Set NULL"), None)
                                            .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                                                cx.emit(CellInspectorEvent::StageValue {
                                                    col: col_name.clone(),
                                                    value: Value::Null,
                                                });
                                            })),
                                    )
                                })
                                .when(can_revert, |d| {
                                    let col_name = col.name.clone();
                                    d.child(
                                        icon_button(
                                            ("insp-row-rev", c),
                                            IconName::RotateCcw,
                                            tr("Revert cell"),
                                        )
                                        .size(ButtonSize::IconSm)
                                        .on_click(cx.listener(
                                            move |_, _: &ClickEvent, _, cx| {
                                                cx.emit(CellInspectorEvent::RevertCell {
                                                    col: col_name.clone(),
                                                });
                                            },
                                        )),
                                    )
                                }),
                        ),
                )
                .child(value_editor)
                .when_some(self.row_errors.get(&c).cloned(), |d, err| {
                    d.child(inline_error_banner(p, err))
                })
                .children(fk_links.into_iter().map(|(fk_idx, target)| {
                    let open = snap.peek_states.contains_key(&fk_idx);
                    let peek_state = snap.peek_states.get(&fk_idx);
                    let toggle_target = target.clone();
                    let jump_target = target.clone();
                    let table_name = target.table.clone();
                    let mono_inner = mono.clone();
                    let accent = p.accent;
                    div()
                        .mt_1()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_1p5()
                                .child(
                                    div()
                                        .id(("insp-fk-peek", c * 1024 + fk_idx))
                                        .w(ui_rem(16.))
                                        .h(ui_rem(16.))
                                        .corner_sm()
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .cursor_pointer()
                                        .type_role(TypeRole::Secondary)
                                        .text_color(rgb(p.muted))
                                        .hover(move |s| {
                                            s.text_color(rgb(accent)).bg(with_alpha(accent, 0.14))
                                        })
                                        .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                                            cx.emit(CellInspectorEvent::PeekFk {
                                                slot: fk_idx,
                                                target: toggle_target.clone(),
                                            });
                                        }))
                                        .child(if open { "▾" } else { "▸" }),
                                )
                                .child(
                                    div()
                                        .id(("insp-fk-jump", c * 1024 + fk_idx))
                                        .type_role(TypeRole::Secondary)
                                        .text_color(rgb(accent))
                                        .cursor_pointer()
                                        .hover(|s| s.underline())
                                        .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                                            cx.emit(CellInspectorEvent::FollowFk(
                                                jump_target.clone(),
                                            ));
                                        }))
                                        .child(format!("→ {table_name}")),
                                ),
                        )
                        .when_some(peek_state, |d, st| {
                            d.child(
                                div()
                                    .ml_3()
                                    .pl_2()
                                    .py_1()
                                    .border_l_2()
                                    .border_color(rgb(p.border))
                                    .child(fk_peek::peek_body(p, st, &table_name, mono_inner, cx)),
                            )
                        })
                }))
                .into_any_element()
        })
        .collect();

        let referenced_by = (!is_draft).then(|| match &snap.referencing {
            ReferencingSnapshot::Loading => Some(
                div()
                    .px_3()
                    .py_2()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .type_role(TypeRole::GroupLabel)
                            .text_color(rgb(p.muted))
                            .child(tr("Referenced by")),
                    )
                    .child(
                        div()
                            .type_role(TypeRole::Secondary)
                            .text_color(rgb(p.muted))
                            .child(tr("Loading…")),
                    ),
            ),
            ReferencingSnapshot::Failed(err) => Some(
                div()
                    .px_3()
                    .py_2()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .type_role(TypeRole::GroupLabel)
                            .text_color(rgb(p.muted))
                            .child(tr("Referenced by")),
                    )
                    .child(
                        div()
                            .type_role(TypeRole::Secondary)
                            .text_color(rgb(p.danger))
                            .child(err.clone()),
                    ),
            ),
            ReferencingSnapshot::Ready(entries) => (!entries.is_empty()).then(|| {
                let accent = p.accent;
                div()
                    .px_3()
                    .py_2()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .type_role(TypeRole::GroupLabel)
                            .text_color(rgb(p.muted))
                            .child(tr("Referenced by")),
                    )
                    .children(entries.iter().enumerate().map(|(i, (label, target))| {
                        let t = target.clone();
                        div()
                            .id(("insp-ref-by", i))
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .py_0p5()
                            .type_role(TypeRole::Secondary)
                            .cursor_pointer()
                            .hover(|s| s.bg(rgb(p.hover)))
                            .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                                cx.emit(CellInspectorEvent::FollowFk(t.clone()));
                            }))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .font_family(mono.clone())
                                    .child(label.clone()),
                            )
                            .child(div().flex_none().text_color(rgb(accent)).child(tr("→ open")))
                    }))
            }),
        });

        let footer = self.render_row_footer(snap, p, cx);
        let no_matches = field_rows.is_empty() && !snap.fields.is_empty();

        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .child(filter_strip)
            .child(
                div()
                    .id("inspector-row-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .when(no_matches, |d| {
                        d.child(
                            div()
                                .px_3()
                                .py_6()
                                .flex()
                                .flex_col()
                                .items_center()
                                .gap_2()
                                .child(
                                    div()
                                        .type_role(TypeRole::Secondary)
                                        .text_color(rgb(p.muted))
                                        .child(tr("No matching columns")),
                                )
                                .when(filter_active, |d| {
                                    d.child(
                                        ghost_button("insp-row-filter-reset", tr("Reset filter"), None)
                                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                                this.row_field_filter = RowFieldFilter::All;
                                                this.row_filter_input.update(cx, |s, cx| {
                                                    s.set_value("", window, cx);
                                                });
                                                cx.notify();
                                            })),
                                    )
                                }),
                        )
                    })
                    .children(field_rows)
                    .when_some(referenced_by.flatten(), |d, sec| d.child(sec)),
            )
            .child(footer)
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn render_row_field_control(
        &self,
        c: usize,
        col: &ColumnInfo,
        state: &FieldState,
        staged: bool,
        kind: RichKind,
        editable: bool,
        block_reason: Option<&'static str>,
        p: &Palette,
        mono: SharedString,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let current_val = state.as_value().cloned().unwrap_or(Value::Null);

        if !editable {
            let preview = match state {
                FieldState::Default => "DEFAULT".to_string(),
                FieldState::Value(Value::Bytes(b)) => {
                    format!("<{}>", format_bytes_compact(b.len()))
                }
                FieldState::Value(v) => v.to_string(),
            };
            let tip = block_reason.unwrap_or(tr("Read-only"));
            return div()
                .id(("insp-row-ro", c))
                .px_2()
                .py_1()
                .corner_sm()
                .font_family(mono)
                .text_size(px(mono_font_size(cx)))
                .when(staged, |d| {
                    d.bg(with_alpha(p.staged, p.staged_bg_alpha))
                        .border_1()
                        .border_color(with_alpha(p.staged, p.staged_border_alpha))
                })
                .when(state.is_default() || state.is_null(), |d| {
                    d.italic().text_color(rgb(p.muted))
                })
                .tooltip(move |window, cx| tooltip_sized(Tooltip::new(tip)).build(window, cx))
                .child(preview)
                .into_any_element();
        }

        match kind {
            RichKind::Bool => {
                let cur = parse_bool_value(&current_val);
                let c_info = col.clone();
                let c_val = current_val.clone();
                let btn = |id: (&'static str, usize), label: &'static str, target: bool| {
                    let info = c_info.clone();
                    let val = c_val.clone();
                    MantaButton::new(id)
                        .label(label)
                        .outline()
                        .selected(cur == Some(target))
                        .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                            cx.emit(CellInspectorEvent::StageValue {
                                col: info.name.clone(),
                                value: bool_commit_value(&info, &val, target),
                            });
                        }))
                };
                div()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .font_family(mono)
                    .child(btn(("insp-row-t", c), "true", true))
                    .child(btn(("insp-row-f", c), "false", false))
                    .into_any_element()
            }
            RichKind::Enum => {
                let open = self.row_popover_col == Some(c);
                let label = match state {
                    FieldState::Default => "DEFAULT".to_string(),
                    FieldState::Value(Value::Null) => "NULL".to_string(),
                    FieldState::Value(v) => v.to_string(),
                };
                let values = col.enum_values.clone();
                let col_name = col.name.clone();
                let current_text = value_as_option_string(&current_val);
                let weak = cx.entity().downgrade();
                let trigger = MantaButton::new(("insp-row-enum-btn", c))
                    .label(label)
                    .dropdown_caret(true)
                    .outline()
                    .w_full();
                Popover::new(("insp-row-enum-pop", c))
                    .anchor(Anchor::TopLeft)
                    .open(open)
                    .on_open_change(move |is_open, _, cx| {
                        weak.update(cx, |this, cx| {
                            this.row_popover_col =
                                next_row_popover_col(this.row_popover_col, c, *is_open);
                            cx.notify();
                        })
                        .ok();
                    })
                    .trigger(trigger)
                    .map(|pop| popover_frame(pop, cx))
                    .when(open, |pop| {
                        pop.child(
                            div()
                                .id(("insp-row-enum-list", c))
                                .w(px(220.))
                                .max_h(px(200.))
                                .overflow_y_scroll()
                                .flex()
                                .flex_col()
                                .children(values.into_iter().enumerate().map(|(oi, val)| {
                                    let active = current_text.as_deref() == Some(val.as_str());
                                    let col_t = col_name.clone();
                                    let chosen = val.clone();
                                    div()
                                        .id(("insp-row-enum-opt", c * 1024 + oi))
                                        .px_2()
                                        .py_1()
                                        .corner_sm()
                                        .cursor_pointer()
                                        .when(active, |d| d.bg(rgb(p.selected)))
                                        .hover(|s| s.bg(rgb(p.hover)))
                                        .flex()
                                        .items_center()
                                        .justify_between()
                                        .on_click(cx.listener(
                                            move |this, _: &ClickEvent, _, cx| {
                                                this.row_popover_col = None;
                                                cx.notify();
                                                cx.emit(CellInspectorEvent::StageValue {
                                                    col: col_t.clone(),
                                                    value: Value::Text(chosen.clone()),
                                                });
                                            },
                                        ))
                                        .child(
                                            div()
                                                .min_w_0()
                                                .truncate()
                                                .font_family(mono.clone())
                                                .type_role(TypeRole::Body)
                                                .child(val),
                                        )
                                        .when(active, |d| {
                                            d.child(
                                                Icon::new(IconName::Check)
                                                    .size_3()
                                                    .text_color(rgb(p.accent)),
                                            )
                                        })
                                })),
                        )
                    })
                    .into_any_element()
            }
            RichKind::Set => {
                let open = self.row_popover_col == Some(c);
                let label = match state {
                    FieldState::Default => "DEFAULT".to_string(),
                    FieldState::Value(Value::Null) => "NULL".to_string(),
                    FieldState::Value(v) => v.to_string(),
                };
                let members = col.enum_values.clone();
                let col_name = col.name.clone();
                let current_set = parse_set_values(&current_val);
                let weak = cx.entity().downgrade();
                let trigger = MantaButton::new(("insp-row-set-btn", c))
                    .label(label)
                    .dropdown_caret(true)
                    .outline()
                    .w_full();
                Popover::new(("insp-row-set-pop", c))
                    .anchor(Anchor::TopLeft)
                    .open(open)
                    .on_open_change(move |is_open, _, cx| {
                        weak.update(cx, |this, cx| {
                            if *is_open {
                                this.row_set_selected = current_set.clone();
                            }
                            this.row_popover_col =
                                next_row_popover_col(this.row_popover_col, c, *is_open);
                            cx.notify();
                        })
                        .ok();
                    })
                    .trigger(trigger)
                    .map(|pop| popover_frame(pop, cx))
                    .when(open, |pop| {
                        let members_apply = members.clone();
                        pop.child(
                            div()
                                .w(px(220.))
                                .flex()
                                .flex_col()
                                .gap_1p5()
                                .child(
                                    div()
                                        .id(("insp-row-set-list", c))
                                        .max_h(px(180.))
                                        .overflow_y_scroll()
                                        .flex()
                                        .flex_col()
                                        .gap_0p5()
                                        .children(members.into_iter().enumerate().map(|(si, val)| {
                                            let checked =
                                                self.row_set_selected.contains(val.as_str());
                                            let owned = val.clone();
                                            let id = ("insp-row-set-cb", c * 1024 + si);
                                            checkbox_sized(Checkbox::new(id))
                                                .font_family(mono.clone())
                                                .checked(checked)
                                                .label(val)
                                                .on_change(cx.listener(
                                                    move |this, on: &bool, _, cx| {
                                                        if *on {
                                                            this.row_set_selected
                                                                .insert(owned.clone());
                                                        } else {
                                                            this.row_set_selected.remove(&owned);
                                                        }
                                                        cx.notify();
                                                    },
                                                ))
                                        })),
                                )
                                .child(
                                    div().flex().justify_end().child(
                                        primary_button(("insp-row-set-apply", c), tr("Apply"), None)
                                            .on_click(cx.listener(
                                                move |this, _: &ClickEvent, _, cx| {
                                                    let joined = format_set_values(
                                                        &members_apply,
                                                        &this.row_set_selected,
                                                    );
                                                    this.row_popover_col = None;
                                                    cx.notify();
                                                    cx.emit(CellInspectorEvent::StageValue {
                                                        col: col_name.clone(),
                                                        value: Value::Text(joined),
                                                    });
                                                },
                                            )),
                                    ),
                                ),
                        )
                    })
                    .into_any_element()
            }
            _ => {
                if let Some(Some(input)) = self.row_inputs.get(c) {
                    div()
                        .font_family(mono)
                        .when(staged, |d| {
                            d.corner_sm()
                                .bg(with_alpha(p.staged, p.staged_bg_alpha))
                        })
                        .child(Input::new(input).manta_input(InputSize::Regular))
                        .into_any_element()
                } else {
                    let summary = match state {
                        FieldState::Default => "DEFAULT".to_string(),
                        FieldState::Value(Value::Null) => "NULL".to_string(),
                        FieldState::Value(Value::Bytes(b)) => match detect_image_format(b) {
                            Some(fmt) => format!(
                                "{} · {}",
                                image_format_tag(fmt),
                                format_bytes_compact(b.len())
                            ),
                            None => format!("<{}>", format_bytes_compact(b.len())),
                        },
                        FieldState::Value(v) => v.to_string(),
                    };
                    div()
                        .id(("insp-row-complex", c))
                        .px_2()
                        .py_1()
                        .corner_sm()
                        .border_1()
                        .border_color(rgb(if staged { p.staged } else { p.border }))
                        .bg(if staged {
                            with_alpha(p.staged, p.staged_bg_alpha)
                        } else {
                            rgb(p.bg)
                        })
                        .cursor_pointer()
                        .hover(|s| s.bg(rgb(p.hover)))
                        .font_family(mono)
                        .text_size(px(mono_font_size(cx)))
                        .truncate()
                        .when(state.is_default() || state.is_null(), |d| {
                            d.italic().text_color(rgb(p.muted))
                        })
                        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                            this.set_tab(InspectorTab::Cell, window, cx);
                            cx.emit(CellInspectorEvent::FocusColumn(c));
                        }))
                        .child(summary)
                        .into_any_element()
                }
            }
        }
    }

    fn render_row_footer(
        &self,
        snap: &InspectorSnapshot,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let is_draft = matches!(snap.target, InspectorTarget::Draft(_));
        let is_read_only = matches!(snap.target, InspectorTarget::ReadOnly(_));
        let can_duplicate = !is_read_only && snap.insert_blocked.is_none() && !snap.committing;
        let can_delete = !is_read_only && snap.edit_blocked.is_none() && !snap.committing;

        let weak = cx.entity().downgrade();
        let copy_menu = MantaButton::new("insp-row-copy-btn")
            .label(tr("Copy"))
            .icon(Icon::new(IconName::Copy))
            .ghost()
            .size(ButtonSize::Regular)
            .tooltip(tr("Copy row as TSV"))
            .on_click(cx.listener(|_, _: &ClickEvent, _, cx| {
                cx.emit(CellInspectorEvent::CopyRow(CopyFormat::Tsv));
            }))
            .split_with_anchor(Anchor::BottomLeft, move |menu, _, _| {
                [
                    ("TSV", CopyFormat::Tsv),
                    ("CSV", CopyFormat::Csv),
                    ("JSON", CopyFormat::Json),
                    ("Markdown", CopyFormat::Markdown),
                    ("XML", CopyFormat::Xml),
                    ("IN (…)", CopyFormat::InList),
                    ("SQL INSERT", CopyFormat::SqlInsert),
                    ("SQL UPDATE", CopyFormat::SqlUpdate),
                ]
                .into_iter()
                .fold(menu, |m, (label, fmt)| {
                    let w = weak.clone();
                    m.item(MenuItem::new(label).on_click(move |_, _, cx| {
                        w.update(cx, |_, cx| {
                            cx.emit(CellInspectorEvent::CopyRow(fmt));
                        })
                        .ok();
                    }))
                })
            });

        div()
            .flex()
            .flex_none()
            .items_center()
            .gap_1p5()
            .px_2p5()
            .py_1p5()
            .border_t_1()
            .border_color(rgb(p.border))
            .bg(rgb(p.tabbar))
            .when(!is_draft && can_duplicate, |d| {
                d.child(
                    MantaButton::new("insp-row-duplicate")
                        .label(tr("Duplicate"))
                        .outline()
                        .on_click(cx.listener(|_, _: &ClickEvent, _, cx| {
                            cx.emit(CellInspectorEvent::DuplicateRow);
                        })),
                )
            })
            .child(copy_menu)
            .child(div().flex_1())
            .when(is_draft, |d| {
                let danger = p.danger;
                let disabled = snap.committing;
                d.child(
                    div()
                        .id("insp-draft-remove")
                        .flex()
                        .flex_none()
                        .items_center()
                        .h(ui_rem(22.))
                        .px_2()
                        .corner_sm()
                        .type_role(TypeRole::Secondary)
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(danger))
                        .when(disabled, |d| d.opacity(0.4))
                        .when(!disabled, |d| {
                            d.cursor_pointer()
                                .hover(move |s| s.bg(with_alpha(danger, 0.14)))
                                .on_click(cx.listener(|_, _: &ClickEvent, _, cx| {
                                    cx.emit(CellInspectorEvent::RemoveDraft);
                                }))
                        })
                        .child(tr("Remove draft")),
                )
            })
            .when(!is_draft && can_delete, |d| {
                if snap.deleted {
                    d.child(
                        MantaButton::new("insp-row-restore")
                            .label(tr("Restore"))
                            .outline()
                            .on_click(cx.listener(|_, _: &ClickEvent, _, cx| {
                                cx.emit(CellInspectorEvent::ToggleDeleteRow);
                            })),
                    )
                } else {
                    d.child(
                        danger_button("insp-row-delete", tr("Delete"), None)
                            .on_click(cx.listener(|_, _: &ClickEvent, _, cx| {
                                cx.emit(CellInspectorEvent::ToggleDeleteRow);
                            })),
                    )
                }
            })
    }
}

impl Render for CellInspector {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette(cx);
        let mono = mono_font(cx);

        let body = match self.snapshot.as_ref() {
            None => empty_inspector_note(&p, tr("Select a cell or row to inspect.")),
            Some(snap) => match self.active_tab {
                InspectorTab::Cell => self.render_cell_tab(snap, &p, mono, cx),
                InspectorTab::Row => self.render_row_tab(snap, &p, mono, cx),
            },
        };

        div()
            .id("cell-inspector-panel")
            .key_context(CELL_INSPECTOR)
            .track_focus(&self.focus_handle)
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(p.sidebar))
            .text_color(rgb(p.text))
            .on_action(cx.listener(|this, _: &Escape, window, cx| {
                this.handle_escape(window, cx);
            }))
            .on_action(cx.listener(|this, _: &CloseOverlay, window, cx| {
                this.handle_escape(window, cx);
            }))
            .on_action(cx.listener(|_, _: &CommitStaged, _, cx| {
                cx.emit(CellInspectorEvent::CommitStaged);
            }))
            .child(self.render_header(&p, cx))
            .child(body)
    }
}

// -----------------------------------------------------------------------------
// Pure Helpers
// -----------------------------------------------------------------------------

/// Pure helper returning indices of `columns` matching `query` (case-insensitive column name)
/// and `filter` (`Modified` checks `is_modified`, `NonNull` checks `!is_null`).
pub fn filter_row_fields(
    columns: &[ColumnInfo],
    is_modified: impl Fn(usize) -> bool,
    is_null: impl Fn(usize) -> bool,
    filter: RowFieldFilter,
    query: &str,
) -> Vec<usize> {
    let needle = query.trim().to_lowercase();
    columns
        .iter()
        .enumerate()
        .filter(|(idx, col)| {
            let mode_ok = match filter {
                RowFieldFilter::All => true,
                RowFieldFilter::Modified => is_modified(*idx),
                RowFieldFilter::NonNull => !is_null(*idx),
            };
            mode_ok && (needle.is_empty() || col.name.to_lowercase().contains(&needle))
        })
        .map(|(idx, _)| idx)
        .collect()
}

/// Returns `Some(reason)` when the cell `col` cannot be edited in `snapshot`, or `None` when
/// editing is permitted.
pub fn cell_edit_block_reason(
    snapshot: &InspectorSnapshot,
    col: &ColumnInfo,
) -> Option<&'static str> {
    if snapshot.committing {
        return Some(tr("Committing staged changes…"));
    }
    match snapshot.target {
        InspectorTarget::ReadOnly(_) => Some(snapshot.edit_blocked.unwrap_or(tr("Read-only result"))),
        InspectorTarget::Draft(_) => {
            if let Some(reason) = snapshot.insert_blocked {
                return Some(reason);
            }
            if col.is_generated {
                return Some(tr("Generated columns are read-only"));
            }
            None
        }
        InspectorTarget::Loaded(_) => {
            if let Some(reason) = snapshot.edit_blocked {
                return Some(reason);
            }
            if snapshot.deleted {
                return Some(tr("Restore row before editing"));
            }
            if col.is_primary_key
                || snapshot.locked_key_columns.iter().any(|k| k == &col.name)
            {
                return Some(if col.is_primary_key {
                    tr("Primary key columns are read-only")
                } else {
                    tr("Unique key columns are read-only")
                });
            }
            if col.is_generated {
                return Some(tr("Generated columns are read-only"));
            }
            None
        }
    }
}

fn is_column_nullable(col: &ColumnInfo) -> bool {
    col.nullable && !col.is_primary_key
}

fn is_row_inline_text_kind(kind: RichKind, val: &Value) -> bool {
    match kind {
        RichKind::Number | RichKind::Date | RichKind::Time | RichKind::Timestamp => true,
        RichKind::Text => !matches!(val, Value::Text(s) if s.contains('\n')),
        _ => false,
    }
}

fn row_field_input_text(state: &FieldState) -> String {
    match state {
        FieldState::Default => String::new(),
        FieldState::Value(Value::Null) => String::new(),
        FieldState::Value(Value::Text(s)) => s.clone(),
        FieldState::Value(other) => other.to_string(),
    }
}

/// Returns `true` when `current_buffer` must be overwritten by `incoming_state` (on cell switch
/// or when external/button changes diverge from what `current_buffer` parses to). Keeps partial
/// decimal/numeric input like `"1."` or `"1.0"` intact while it still parses to the same `Value`.
pub(crate) fn should_sync_scalar_input(
    cell_changed: bool,
    target: InspectorTarget,
    col: &ColumnInfo,
    incoming_state: &FieldState,
    current_buffer: &str,
) -> bool {
    if cell_changed {
        return true;
    }
    let expected = row_field_input_text(incoming_state);
    if current_buffer == expected {
        return false;
    }
    if let FieldState::Value(incoming_val) = incoming_state
        && parse_field_text(target, col, Some(incoming_val), current_buffer)
            .is_ok_and(|parsed| parsed == *incoming_val)
    {
        return false;
    }
    true
}

/// Returns `true` when `sync_active_cell_widgets` should re-read the snapshot field (on cell
/// switch, when the snapshot `FieldState` changes externally, or when schema loading changes
/// `RichKind`). Unrelated snapshot updates with identical `FieldState` skip resetting local
/// uncommitted widget edits.
fn should_sync_active_cell(
    cell_changed: bool,
    prev_state: Option<&FieldState>,
    incoming_state: &FieldState,
    prev_kind: Option<RichKind>,
    incoming_kind: RichKind,
) -> bool {
    cell_changed || prev_state != Some(incoming_state) || prev_kind != Some(incoming_kind)
}

/// Returns `true` when `sync_row_widgets` should update column `c` (on row switch, `FieldState`
/// change, `RichKind` change, or single-line <-> multiline `Text` transition).
fn should_sync_row_field(
    row_changed: bool,
    prev_state: Option<&FieldState>,
    incoming_state: &FieldState,
    prev_kind: Option<RichKind>,
    incoming_kind: RichKind,
    wants_inline: bool,
    has_inline: bool,
) -> bool {
    row_changed
        || prev_state != Some(incoming_state)
        || prev_kind != Some(incoming_kind)
        || wants_inline != has_inline
}

/// Returns `true` when a field's inline parse error should be cleared during snapshot sync:
/// either the input buffer was rewritten or the field transitioned to `NULL` / `DEFAULT`.
fn should_clear_field_error_on_sync(sync_input: bool, state: &FieldState) -> bool {
    sync_input || state.is_null() || state.is_default()
}

fn next_binary_view_mode(
    current: BinaryViewMode,
    cell_changed: bool,
    was_empty: bool,
    image_eligible: bool,
) -> BinaryViewMode {
    if cell_changed || (was_empty && image_eligible) {
        if image_eligible {
            BinaryViewMode::Image
        } else {
            BinaryViewMode::Hex
        }
    } else {
        current
    }
}

fn next_row_popover_col(
    current_open: Option<usize>,
    col: usize,
    is_open: bool,
) -> Option<usize> {
    if is_open {
        Some(col)
    } else if current_open == Some(col) {
        None
    } else {
        current_open
    }
}

fn json_raw_validation_error(raw: &str) -> Option<String> {
    if raw.trim().is_empty() {
        None
    } else {
        serde_json::from_str::<serde_json::Value>(raw)
            .err()
            .map(|e| trf!("Invalid JSON: {err}", err = e))
    }
}

fn can_stage_json_raw(
    editable: bool,
    raw: &str,
    json_raw_error: Option<&str>,
) -> bool {
    editable && !raw.trim().is_empty() && json_raw_error.is_none()
}

/// Returns `true` when `array_inputs` must be rebuilt to match `expected_items`, comparing `None`
/// slots via `current_nulls` so editing a non-NULL sibling does not drop focus next to `NULL`.
pub(crate) fn array_items_need_rebuild(
    cell_changed: bool,
    expected_items: &[Option<String>],
    current_texts: &[String],
    current_nulls: &[bool],
) -> bool {
    if cell_changed
        || current_texts.len() != expected_items.len()
        || current_nulls.len() != expected_items.len()
    {
        return true;
    }
    expected_items
        .iter()
        .zip(current_texts.iter().zip(current_nulls.iter()))
        .any(|(expected, (text, is_null))| {
            let cur: Option<&str> = if *is_null { None } else { Some(text.as_str()) };
            expected.as_deref() != cur
        })
}

fn parse_field_text(
    target: InspectorTarget,
    col: &ColumnInfo,
    current_val: Option<&Value>,
    raw: &str,
) -> Result<Value, String> {
    match target {
        InspectorTarget::Draft(_) => parse_new_cell_input(&col.data_type, raw),
        InspectorTarget::Loaded(_) | InspectorTarget::ReadOnly(_) => {
            let reference = match current_val {
                Some(Value::Null) | None => typed_reference_value(&col.data_type),
                Some(other) => other.clone(),
            };
            parse_cell_input(&reference, raw)
        }
    }
}

fn typed_reference_value(data_type: &str) -> Value {
    let base = data_type
        .split('(')
        .next()
        .unwrap_or(data_type)
        .trim()
        .to_ascii_lowercase();
    let word = base.split_whitespace().next().unwrap_or("");
    match word {
        "int" | "int2" | "int4" | "int8" | "integer" | "smallint" | "bigint" | "tinyint"
        | "mediumint" | "serial" | "bigserial" | "smallserial" | "oid" => Value::Int(0),
        "real" | "float" | "float4" | "float8" | "double" => Value::Float(0.0),
        "bool" | "boolean" => Value::Bool(false),
        "json" | "jsonb" => Value::Json(serde_json::Value::Null),
        _ => Value::Text(String::new()),
    }
}

pub(crate) fn json_commit_value(
    engine: EngineKind,
    current: &Value,
    json: serde_json::Value,
) -> Value {
    match current {
        Value::Json(_) => Value::Json(json),
        _ if engine.spec().sql.is_some_and(|s| s.json_stored_as_text) => {
            Value::Text(serde_json::to_string(&json).unwrap_or_else(|_| json.to_string()))
        }
        _ => Value::Json(json),
    }
}

pub(crate) fn to_gpui_image_format(fmt: DetectedImage) -> ImageFormat {
    match fmt {
        DetectedImage::Png => ImageFormat::Png,
        DetectedImage::Jpeg => ImageFormat::Jpeg,
        DetectedImage::Gif => ImageFormat::Gif,
        DetectedImage::Webp => ImageFormat::Webp,
    }
}

fn image_format_tag(fmt: DetectedImage) -> &'static str {
    match fmt {
        DetectedImage::Png => "PNG",
        DetectedImage::Jpeg => "JPEG",
        DetectedImage::Gif => "GIF",
        DetectedImage::Webp => "WebP",
    }
}

fn binary_summary_label(cached: &CachedBinary) -> String {
    let size = format_bytes_compact(cached.bytes.len());
    match (cached.detected, cached.dimensions) {
        (Some(fmt), Some((w, h))) => format!("{} · {w}×{h} px · {size}", image_format_tag(fmt)),
        (Some(fmt), None) => format!("{} · {size}", image_format_tag(fmt)),
        (None, _) => format!("{} · {size}", tr("Binary")),
    }
}

fn rich_kind_label(kind: RichKind) -> &'static str {
    match kind {
        RichKind::Bool => tr("Boolean"),
        RichKind::Enum => tr("Enum"),
        RichKind::Set => tr("Set"),
        RichKind::Date => tr("Date"),
        RichKind::Time => tr("Time"),
        RichKind::Timestamp => tr("Timestamp"),
        RichKind::Json => "JSON",
        RichKind::Array => tr("Array"),
        RichKind::Binary => tr("Binary"),
        RichKind::Number => tr("Number"),
        RichKind::Text => tr("Text"),
    }
}

fn json_path_key(path: &[JsonPathSegment]) -> String {
    let mut out = String::from("$");
    for seg in path {
        match seg {
            JsonPathSegment::Key(k) => {
                out.push('.');
                out.push_str(k);
            }
            JsonPathSegment::Index(i) => {
                out.push('[');
                out.push_str(&i.to_string());
                out.push(']');
            }
        }
    }
    out
}

fn json_path_display(path: &[JsonPathSegment]) -> String {
    if path.is_empty() {
        "root".to_string()
    } else {
        json_path_key(path)
    }
}

fn json_leaf_edit_text(val: &serde_json::Value) -> String {
    match val {
        serde_json::Value::String(s) => {
            // Quote strings that parse_json_leaf would otherwise coerce to non-strings.
            if matches!(
                parse_json_leaf(s),
                serde_json::Value::String(ref parsed) if parsed == s
            ) {
                s.clone()
            } else {
                serde_json::to_string(s).unwrap_or_else(|_| s.clone())
            }
        }
        other => other.to_string(),
    }
}

fn bson_wrapper_kind(val: &serde_json::Value) -> Option<BsonDisplayKind> {
    if !val.is_object() {
        return None;
    }
    let kind = classify_extjson(val);
    (kind != BsonDisplayKind::Object).then_some(kind)
}

fn bson_badge_color(kind: BsonDisplayKind, p: &Palette) -> u32 {
    match kind {
        BsonDisplayKind::ObjectId
        | BsonDisplayKind::Uuid
        | BsonDisplayKind::Int32
        | BsonDisplayKind::Int64
        | BsonDisplayKind::Double
        | BsonDisplayKind::Decimal128 => p.accent,
        BsonDisplayKind::Date | BsonDisplayKind::Regex => p.warning,
        BsonDisplayKind::Binary => p.muted,
        _ => p.text,
    }
}

fn bson_leaf_edit_text(kind: BsonDisplayKind, val: &serde_json::Value) -> String {
    if kind == BsonDisplayKind::Binary
        && let Some(bin) = val.get("$binary").and_then(serde_json::Value::as_object)
    {
        let sub = bin
            .get("subType")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("00");
        let b64 = bin
            .get("base64")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default();
        return format!("{sub}:{b64}");
    }
    format_bson_badge(val).1
}

fn json_leaf_style(val: &serde_json::Value, p: &Palette) -> (String, u32, bool) {
    if let Some(kind) = bson_wrapper_kind(val) {
        let (_, text) = format_bson_badge(val);
        return (text, bson_badge_color(kind, p), false);
    }
    match val {
        serde_json::Value::String(s) => (format!("\"{s}\""), p.success, false),
        serde_json::Value::Number(n) => (n.to_string(), p.accent, false),
        serde_json::Value::Bool(b) => (b.to_string(), p.warning, false),
        serde_json::Value::Null => ("null".to_string(), p.muted, true),
        other => (other.to_string(), p.text, false),
    }
}

fn flatten_json_tree(
    val: &serde_json::Value,
    path: Vec<JsonPathSegment>,
    depth: usize,
    label: String,
    collapsed: &HashSet<String>,
    out: &mut Vec<JsonTreeRow>,
) {
    let (is_container, child_count) = match val {
        serde_json::Value::Object(m) if bson_wrapper_kind(val).is_none() => (true, m.len()),
        serde_json::Value::Array(a) => (true, a.len()),
        _ => (false, 0),
    };
    let key = json_path_key(&path);
    out.push(JsonTreeRow {
        path: path.clone(),
        depth,
        label,
        value: val.clone(),
        is_container,
        child_count,
    });
    if !is_container || collapsed.contains(&key) {
        return;
    }
    match val {
        serde_json::Value::Object(map) => {
            for (k, child) in map {
                let mut child_path = path.clone();
                child_path.push(JsonPathSegment::Key(k.clone()));
                flatten_json_tree(child, child_path, depth + 1, k.clone(), collapsed, out);
            }
        }
        serde_json::Value::Array(arr) => {
            for (i, child) in arr.iter().enumerate() {
                let mut child_path = path.clone();
                child_path.push(JsonPathSegment::Index(i));
                flatten_json_tree(child, child_path, depth + 1, format!("[{i}]"), collapsed, out);
            }
        }
        _ => {}
    }
}

fn pill_badge(text: &'static str, color: u32) -> Div {
    div()
        .px_1p5()
        .py(px(1.))
        .corner_sm()
        .bg(with_alpha(color, 0.14))
        .type_role(TypeRole::Micro)
        .italic()
        .text_color(rgb(color))
        .child(text)
}

fn inline_error_banner(p: &Palette, message: String) -> Div {
    div()
        .px_2()
        .py_1()
        .corner_sm()
        .bg(with_alpha(p.danger, 0.12))
        .border_1()
        .border_color(with_alpha(p.danger, 0.35))
        .type_role(TypeRole::Secondary)
        .text_color(rgb(p.danger))
        .child(message)
}

fn empty_inspector_note(p: &Palette, msg: &'static str) -> AnyElement {
    div()
        .flex_1()
        .flex()
        .items_center()
        .justify_center()
        .p_4()
        .type_role(TypeRole::Body)
        .text_color(rgb(p.muted))
        .child(msg)
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use gpui_kit::ImageFormat;
    use manta_app::rich_value::{DetectedImage, RichKind, classify_column, parse_json_leaf};
    use manta_core::connection::{AccessMode, EngineKind};
    use manta_core::driver::{ColumnInfo, Value};

    use super::{
        BinaryViewMode, FieldState, InspectorSnapshot, InspectorTarget, ReferencingSnapshot,
        RowFieldFilter, array_items_need_rebuild, can_stage_json_raw, cell_edit_block_reason,
        filter_row_fields, is_row_inline_text_kind, json_commit_value, json_leaf_edit_text,
        json_raw_validation_error, next_binary_view_mode, next_row_popover_col,
        should_clear_field_error_on_sync, should_sync_active_cell, should_sync_row_field,
        should_sync_scalar_input, to_gpui_image_format,
    };

    fn col(name: &str, data_type: &str, pk: bool, generated: bool) -> ColumnInfo {
        ColumnInfo {
            name: name.into(),
            data_type: data_type.into(),
            nullable: !pk,
            is_primary_key: pk,
            default_value: None,
            is_auto_generated: false,
            origin: None,
            is_generated: generated,
            on_update_expr: None,
            enum_values: Vec::new(),
        }
    }

    fn base_snapshot(target: InspectorTarget) -> InspectorSnapshot {
        InspectorSnapshot {
            target,
            row_label: "#1".into(),
            active_col: 0,
            engine: EngineKind::Postgres,
            access: AccessMode::AutoApprove,
            database: "app".into(),
            schema: None,
            fields: vec![
                (
                    col("id", "int4", true, false),
                    FieldState::Value(Value::Int(1)),
                    false,
                ),
                (
                    col("total", "int4", false, true),
                    FieldState::Value(Value::Int(10)),
                    false,
                ),
                (
                    col("note", "text", false, false),
                    FieldState::Value(Value::Text("hi".into())),
                    false,
                ),
            ],
            locked_key_columns: vec!["id".into()],
            edit_blocked: None,
            insert_blocked: None,
            committing: false,
            deleted: false,
            peek_states: HashMap::new(),
            referencing: ReferencingSnapshot::Ready(Vec::new()),
        }
    }

    #[test]
    fn edit_block_reason_locks_pk_on_loaded_but_unlocks_pk_on_draft() {
        let loaded = base_snapshot(InspectorTarget::Loaded(0));
        assert_eq!(
            cell_edit_block_reason(&loaded, &loaded.fields[0].0),
            Some("Primary key columns are read-only")
        );
        assert_eq!(
            cell_edit_block_reason(&loaded, &loaded.fields[1].0),
            Some("Generated columns are read-only")
        );
        assert_eq!(cell_edit_block_reason(&loaded, &loaded.fields[2].0), None);

        let mut deleted_loaded = base_snapshot(InspectorTarget::Loaded(0));
        deleted_loaded.deleted = true;
        assert_eq!(
            cell_edit_block_reason(&deleted_loaded, &deleted_loaded.fields[2].0),
            Some("Restore row before editing")
        );

        let draft = base_snapshot(InspectorTarget::Draft(1));
        assert_eq!(cell_edit_block_reason(&draft, &draft.fields[0].0), None);
        assert_eq!(
            cell_edit_block_reason(&draft, &draft.fields[1].0),
            Some("Generated columns are read-only")
        );
        assert_eq!(cell_edit_block_reason(&draft, &draft.fields[2].0), None);

        // Unique-index key column is locked on loaded rows and unlocked on drafts.
        let mut unique_loaded = base_snapshot(InspectorTarget::Loaded(0));
        unique_loaded.locked_key_columns = vec!["note".into()];
        assert_eq!(
            cell_edit_block_reason(&unique_loaded, &unique_loaded.fields[2].0),
            Some("Unique key columns are read-only")
        );
        let mut unique_draft = base_snapshot(InspectorTarget::Draft(1));
        unique_draft.locked_key_columns = vec!["note".into()];
        assert_eq!(
            cell_edit_block_reason(&unique_draft, &unique_draft.fields[2].0),
            None
        );
    }

    #[test]
    fn json_commit_value_preserves_sqlite_text_vs_native_json() {
        let doc = serde_json::json!({"a": 1});
        assert_eq!(
            json_commit_value(EngineKind::Postgres, &Value::Null, doc.clone()),
            Value::Json(doc.clone())
        );
        assert_eq!(
            json_commit_value(EngineKind::Sqlite, &Value::Text("{}".into()), doc.clone()),
            Value::Text(r#"{"a":1}"#.into())
        );
        assert_eq!(
            json_commit_value(EngineKind::Sqlite, &Value::Json(serde_json::json!({})), doc.clone()),
            Value::Json(doc.clone())
        );
        assert_eq!(
            json_commit_value(EngineKind::MsSql, &Value::Text("{}".into()), doc.clone()),
            Value::Json(doc)
        );
    }

    #[test]
    fn json_leaf_edit_text_round_trips_ambiguous_strings() {
        for raw in ["hello", "42", "true", "null"] {
            let s = serde_json::Value::String(raw.into());
            let edit_text = json_leaf_edit_text(&s);
            assert_eq!(parse_json_leaf(&edit_text), s);
        }
        assert_eq!(json_leaf_edit_text(&serde_json::json!(42)), "42");
        assert_eq!(json_leaf_edit_text(&serde_json::Value::Null), "null");
    }

    #[test]
    fn gpui_image_format_maps_all_detected_variants() {
        assert_eq!(to_gpui_image_format(DetectedImage::Png), ImageFormat::Png);
        assert_eq!(to_gpui_image_format(DetectedImage::Jpeg), ImageFormat::Jpeg);
        assert_eq!(to_gpui_image_format(DetectedImage::Gif), ImageFormat::Gif);
        assert_eq!(to_gpui_image_format(DetectedImage::Webp), ImageFormat::Webp);
    }

    #[test]
    fn scalar_input_sync_skips_decimal_typing_but_syncs_external_changes() {
        let float_col = col("amount", "float8", false, false);
        let int_col = col("qty", "int4", false, false);

        // Partial/trailing decimal representations parsing to Float(1.0) keep buffer intact.
        for buf in ["1.", "1.0", "1.00"] {
            assert!(!should_sync_scalar_input(
                false,
                InspectorTarget::Loaded(0),
                &float_col,
                &FieldState::Value(Value::Float(1.0)),
                buf,
            ));
            assert!(!should_sync_scalar_input(
                false,
                InspectorTarget::Draft(1),
                &float_col,
                &FieldState::Value(Value::Float(1.0)),
                buf,
            ));
        }
        assert!(!should_sync_scalar_input(
            false,
            InspectorTarget::Loaded(0),
            &float_col,
            &FieldState::Value(Value::Float(0.0)),
            "-0.",
        ));
        assert!(!should_sync_scalar_input(
            false,
            InspectorTarget::Loaded(0),
            &int_col,
            &FieldState::Value(Value::Int(7)),
            "007",
        ));

        // External/button transitions or switching cells overwrite the buffer.
        assert!(should_sync_scalar_input(
            false,
            InspectorTarget::Loaded(0),
            &float_col,
            &FieldState::Value(Value::Float(2.0)),
            "1.",
        ));
        assert!(should_sync_scalar_input(
            false,
            InspectorTarget::Loaded(0),
            &float_col,
            &FieldState::Value(Value::Null),
            "1.",
        ));
        assert!(should_sync_scalar_input(
            false,
            InspectorTarget::Draft(1),
            &float_col,
            &FieldState::Default,
            "1.",
        ));
        assert!(should_sync_scalar_input(
            true,
            InspectorTarget::Loaded(0),
            &float_col,
            &FieldState::Value(Value::Float(1.0)),
            "1.",
        ));
    }

    #[test]
    fn array_rebuild_skips_typing_next_to_null_but_rebuilds_on_structural_changes() {
        let texts = vec![String::new(), "foob".to_string(), "bar".to_string()];
        let nulls = vec![true, false, false];
        let matching = vec![None, Some("foob".to_string()), Some("bar".to_string())];

        assert!(!array_items_need_rebuild(false, &matching, &texts, &nulls));

        // External text edit, NULL toggle, add/remove, or cell change must rebuild.
        let external_text = vec![None, Some("other".to_string()), Some("bar".to_string())];
        assert!(array_items_need_rebuild(
            false,
            &external_text,
            &texts,
            &nulls
        ));

        let toggled_null = vec![
            Some(String::new()),
            Some("foob".to_string()),
            Some("bar".to_string()),
        ];
        assert!(array_items_need_rebuild(
            false,
            &toggled_null,
            &texts,
            &nulls
        ));

        let removed_item = vec![None, Some("foob".to_string())];
        assert!(array_items_need_rebuild(
            false,
            &removed_item,
            &texts,
            &nulls
        ));

        let added_item = vec![
            None,
            Some("foob".to_string()),
            Some("bar".to_string()),
            Some(String::new()),
        ];
        assert!(array_items_need_rebuild(
            false,
            &added_item,
            &texts,
            &nulls
        ));

        assert!(array_items_need_rebuild(true, &matching, &texts, &nulls));
    }

    #[test]
    fn unchanged_field_state_skips_reset_while_external_change_syncs() {
        let initial = FieldState::Value(Value::Text("{\"a\":1}".into()));
        // Unrelated refresh (e.g. referencing/PeekFk/sibling edit) keeps local uncommitted edits
        assert!(!should_sync_active_cell(
            false,
            Some(&initial),
            &initial,
            Some(RichKind::Json),
            RichKind::Json,
        ));
        assert!(!should_sync_row_field(
            false,
            Some(&initial),
            &initial,
            Some(RichKind::Text),
            RichKind::Text,
            true,
            true,
        ));

        // External FieldState change or RichKind change from schema loading DOES sync
        let external = FieldState::Value(Value::Text("{\"a\":2}".into()));
        assert!(should_sync_active_cell(
            false,
            Some(&initial),
            &external,
            Some(RichKind::Json),
            RichKind::Json,
        ));
        assert!(should_sync_active_cell(
            false,
            Some(&initial),
            &initial,
            Some(RichKind::Text),
            RichKind::Json,
        ));
        assert!(should_sync_row_field(
            false,
            Some(&initial),
            &external,
            Some(RichKind::Text),
            RichKind::Text,
            true,
            true,
        ));

        // Null/Default transition clears stale error even when buffer was already ""
        assert!(should_clear_field_error_on_sync(
            false,
            &FieldState::Value(Value::Null)
        ));
        assert!(should_clear_field_error_on_sync(false, &FieldState::Default));
        assert!(!should_clear_field_error_on_sync(
            false,
            &FieldState::Value(Value::Int(5))
        ));
    }

    #[test]
    fn binary_view_mode_switches_to_image_when_loaded_into_empty_cell() {
        assert_eq!(
            next_binary_view_mode(BinaryViewMode::Hex, false, true, true),
            BinaryViewMode::Image
        );
        assert_eq!(
            next_binary_view_mode(BinaryViewMode::Hex, false, true, false),
            BinaryViewMode::Hex
        );
        // Existing image toggled to Hex by the user stays in Hex on unrelated refreshes
        assert_eq!(
            next_binary_view_mode(BinaryViewMode::Hex, false, false, true),
            BinaryViewMode::Hex
        );
        assert_eq!(
            next_binary_view_mode(BinaryViewMode::Hex, true, false, true),
            BinaryViewMode::Image
        );
    }

    #[test]
    fn row_enum_popover_guard_and_text_multiline_transitions() {
        // Closing col 0 must not clobber newly opened col 1
        assert_eq!(next_row_popover_col(Some(1), 0, false), Some(1));
        assert_eq!(next_row_popover_col(Some(0), 0, false), None);
        assert_eq!(next_row_popover_col(Some(0), 1, true), Some(1));

        // Single-line <-> multiline Text transitions force per-column row_inputs rebuild/clear
        let text_col = col("bio", "text", false, false);
        let single = FieldState::Value(Value::Text("one line".into()));
        let multi = FieldState::Value(Value::Text("line1\nline2".into()));
        let kind_single = classify_column(&text_col, single.as_value().unwrap());
        let kind_multi = classify_column(&text_col, multi.as_value().unwrap());
        let wants_multi = is_row_inline_text_kind(kind_multi, multi.as_value().unwrap());
        let wants_single = is_row_inline_text_kind(kind_single, single.as_value().unwrap());
        assert!(!wants_multi);
        assert!(wants_single);

        assert!(should_sync_row_field(
            false,
            Some(&single),
            &multi,
            Some(kind_single),
            kind_multi,
            wants_multi,
            true,
        ));
        assert!(should_sync_row_field(
            false,
            Some(&multi),
            &single,
            Some(kind_multi),
            kind_single,
            wants_single,
            false,
        ));
    }

    #[test]
    fn json_raw_empty_buffer_cannot_stage_and_has_no_syntax_error() {
        assert_eq!(json_raw_validation_error(""), None);
        assert_eq!(json_raw_validation_error("   \n\t "), None);
        assert!(!can_stage_json_raw(true, "", None));
        assert!(!can_stage_json_raw(true, "   \n ", None));

        assert!(json_raw_validation_error("{invalid").is_some());
        assert!(!can_stage_json_raw(true, "{invalid", Some("Invalid JSON")));

        assert_eq!(json_raw_validation_error(r#"{"ok":true}"#), None);
        assert!(can_stage_json_raw(true, r#"{"ok":true}"#, None));
        assert!(!can_stage_json_raw(false, r#"{"ok":true}"#, None));
    }

    #[test]
    fn filter_row_fields_combines_search_and_mode() {
        let columns = vec![
            col("id", "int4", true, false),
            col("customer_email", "text", false, false),
            col("notes", "text", false, false),
            col("total", "int4", false, false),
        ];
        let is_modified = |c: usize| c == 3;
        let is_null = |c: usize| c == 2;

        assert_eq!(
            filter_row_fields(&columns, is_modified, is_null, RowFieldFilter::Modified, ""),
            vec![3]
        );
        assert_eq!(
            filter_row_fields(&columns, is_modified, is_null, RowFieldFilter::NonNull, ""),
            vec![0, 1, 3]
        );
        assert_eq!(
            filter_row_fields(&columns, is_modified, is_null, RowFieldFilter::All, "email"),
            vec![1]
        );
        assert_eq!(
            filter_row_fields(&columns, is_modified, is_null, RowFieldFilter::All, "EMAIL"),
            vec![1]
        );
        assert_eq!(
            filter_row_fields(
                &columns,
                is_modified,
                is_null,
                RowFieldFilter::NonNull,
                "total"
            ),
            vec![3]
        );
        assert_eq!(
            filter_row_fields(
                &columns,
                is_modified,
                is_null,
                RowFieldFilter::Modified,
                "email"
            ),
            Vec::<usize>::new()
        );
    }

    #[test]
    fn read_only_inspector_target_blocks_edits_cleanly() {
        let snap = base_snapshot(InspectorTarget::ReadOnly(0));
        for (column, _, _) in &snap.fields {
            assert_eq!(
                cell_edit_block_reason(&snap, column),
                Some("Read-only result")
            );
        }
    }

    #[test]
    fn json_tree_recognizes_bson_wrappers_as_typed_leaves_and_preserves_types() {
        use std::collections::HashSet;
        use super::{bson_leaf_edit_text, bson_wrapper_kind, flatten_json_tree};
        use manta_app::document::bson_view::{classify_extjson, parse_typed_bson_input};

        let doc = serde_json::json!({
            "_id": { "$oid": "507f1f77bcf86cd799439011" },
            "created": { "$date": { "$numberLong": "1705320000000" } },
            "i32": { "$numberInt": "42" },
            "i64": { "$numberLong": "9000000000" },
            "dbl": { "$numberDouble": "3.14" },
            "dec": { "$numberDecimal": "99.95" },
            "bin": { "$binary": { "base64": "AQID", "subType": "00" } },
            "uid": { "$uuid": "550e8400-e29b-41d4-a716-446655440000" },
            "nested": { "plain": "hello" }
        });

        let mut rows = Vec::new();
        flatten_json_tree(&doc, Vec::new(), 0, "root".into(), &HashSet::new(), &mut rows);

        for key in ["_id", "created", "i32", "i64", "dbl", "dec", "bin", "uid"] {
            let row = rows
                .iter()
                .find(|r| r.label == key)
                .unwrap_or_else(|| panic!("missing row for {key}"));
            assert!(!row.is_container, "BSON wrapper `{key}` must be a leaf");
            let kind = bson_wrapper_kind(&row.value).expect("should classify as BSON wrapper");
            let edit_text = bson_leaf_edit_text(kind, &row.value);
            let reparsed = parse_typed_bson_input(kind, &edit_text)
                .unwrap_or_else(|e| panic!("failed round-trip for {key}: {e}"));
            assert_eq!(classify_extjson(&reparsed), kind);
        }

        // Plain nested object stays a container
        let nested = rows.iter().find(|r| r.label == "nested").unwrap();
        assert!(nested.is_container);
        assert!(bson_wrapper_kind(&nested.value).is_none());
    }
}
