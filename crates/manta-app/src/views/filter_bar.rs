//! Compact 32px SubStrip filter pill bar, visual filter builder, saved filters, and
//! conditional row/cell highlight rules for the Data Grid (`TableView`).

use manta_app::i18n::{mark, tr};
use manta_app::trf;
use manta_app::ui::chrome::CornerExt as _;
use manta_app::ui::components::{
    InputSize, MantaInputExt as _, checkbox_sized, popover_frame, tooltip_sized,
};
use std::collections::{HashMap, HashSet};
use std::time::Duration;

use gpui_kit::assets::IconName;
use manta_app::ui::button::{ButtonSize, MantaButton};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Escape, Input, InputEvent, InputState};
use gpui_kit::component::popover::Popover;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::Icon;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use manta_app::grid::check_filter;
use manta_app::grid_filter::{
    FilterCombinator, FilterOp, FilterRule, HighlightColor, HighlightRule, HighlightScope,
    compile_filter_sql, rule_chip_label,
};
use manta_app::rich_value::{RichKind, classify_column};
use manta_app::table_prefs::{SavedFilter, SavedFilterBody, TablePrefsHandle};
use manta_app::ui::chrome::{TypeStyleExt, ui_rem};
use manta_app::ui::components::{ghost_button, icon_button, primary_button};
use manta_app::ui::shortcuts::CloseOverlay;
use manta_app::ui::theme_runtime::{mono_font, palette, with_alpha};
use manta_app::ui::tokens::{Palette, SUB_STRIP_HEIGHT, TypeRole, highlight_swatch_rgb};
use manta_core::connection::{AccessMode, EngineKind};
use manta_core::engine_spec::FilterSyntax;
use manta_core::driver::{ColumnInfo, Value};
use uuid::Uuid;

const BUILDER_POPOVER_WIDTH: f32 = 600.;
const SAVED_POPOVER_WIDTH: f32 = 340.;
const HIGHLIGHTS_POPOVER_WIDTH: f32 = 520.;
const POPOVER_LIST_MAX_HEIGHT: f32 = 240.;
const HIGHLIGHT_SAVE_DEBOUNCE: Duration = Duration::from_millis(250);

const HIGHLIGHT_COLORS: [(HighlightColor, &str, &str); 7] = [
    (HighlightColor::Red, mark("Red"), "hi-sw-red"),
    (HighlightColor::Amber, mark("Amber"), "hi-sw-amber"),
    (HighlightColor::Green, mark("Green"), "hi-sw-green"),
    (HighlightColor::Blue, mark("Blue"), "hi-sw-blue"),
    (HighlightColor::Purple, mark("Purple"), "hi-sw-purple"),
    (HighlightColor::Cyan, mark("Cyan"), "hi-sw-cyan"),
    (HighlightColor::Pink, mark("Pink"), "hi-sw-pink"),
];

/// Events emitted by [`FilterBar`] for its host grid (`TableView`).
pub enum FilterBarEvent {
    /// Emitted when the active SQL `WHERE` filter is applied or cleared.
    ApplySql(Option<String>),
    /// Emitted whenever conditional highlight rules are added, edited, reordered, or toggled.
    HighlightsChanged(Vec<HighlightRule>),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum FilterMode {
    Visual,
    RawSql,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ActivePopover {
    FilterBuilder,
    SavedFilters,
    Highlights,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum NestedPopover {
    FilterCombinator(u64),
    FilterColumn(u64),
    FilterOp(u64),
    FilterSuggestions(u64),
    HighlightColumn(u64),
    HighlightOp(u64),
    HighlightSuggestions(u64),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum SaveTarget {
    FilterBuilder,
    SavedPopover,
}

#[derive(Clone, Copy)]
enum RuleKind {
    Filter,
    Highlight,
}

struct RuleInputs {
    value: Entity<InputState>,
    value_end: Entity<InputState>,
    _subs: Vec<Subscription>,
}

/// Compact 32px SubStrip toolbar hosting visual filter chips, the Filter Builder popover,
/// one-way Raw SQL mode, per-table Saved Filters, and conditional Highlight rules.
pub struct FilterBar {
    engine: EngineKind,
    access: AccessMode,
    object: String,
    prefs_key: String,
    prefs: TablePrefsHandle,
    columns: Vec<ColumnInfo>,
    mode: FilterMode,
    busy: bool,
    draft_rules: Vec<FilterRule>,
    applied_rules: Vec<FilterRule>,
    active_raw_sql: Option<String>,
    raw_sql_input: Entity<InputState>,
    filter_error: Option<String>,
    builder_error: Option<String>,
    page_error: Option<String>,
    saved_filters: Vec<SavedFilter>,
    highlight_rules: Vec<HighlightRule>,
    filter_inputs: HashMap<u64, RuleInputs>,
    highlight_inputs: HashMap<u64, RuleInputs>,
    next_filter_id: u64,
    next_highlight_id: u64,
    active_popover: Option<ActivePopover>,
    nested_popover: Option<NestedPopover>,
    popover_focus: FocusHandle,
    saving_target: Option<SaveTarget>,
    save_name_input: Entity<InputState>,
    save_error: Option<String>,
    highlights_dirty: bool,
    highlight_save_seq: u64,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<FilterBarEvent> for FilterBar {}

impl Drop for FilterBar {
    fn drop(&mut self) {
        if self.highlights_dirty {
            self.flush_highlight_prefs();
        }
    }
}

impl FilterBar {
    /// Constructs a new [`FilterBar`] bound to `prefs_key` in `prefs`.
    ///
    /// Opens in Raw SQL mode pre-filled when `initial_filter` is `Some(...)`; otherwise opens
    /// in Visual mode.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        engine: EngineKind,
        access: AccessMode,
        object: String,
        prefs_key: String,
        prefs: TablePrefsHandle,
        initial_filter: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let loaded = prefs.get(&prefs_key);
        let filter_syntax = engine.spec().filter_syntax;
        let raw_placeholder = match filter_syntax {
            FilterSyntax::RedisGlob => tr("Key pattern e.g. user:* or session:*"),
            FilterSyntax::MongoJson => tr("JSON filter e.g. {\"status\": \"active\"}"),
            FilterSyntax::SqlWhere => tr("e.g. amount > 10 AND kind = 'x'"),
        };
        let raw_sql_input =
            cx.new(|cx| InputState::new(window, cx).placeholder(raw_placeholder));
        let save_name_input =
            cx.new(|cx| InputState::new(window, cx).placeholder(tr("Filter name…")));

        let mode = if let Some(ref sql) = initial_filter {
            raw_sql_input.update(cx, |s, cx| s.set_value(sql.clone(), window, cx));
            FilterMode::RawSql
        } else if filter_syntax != FilterSyntax::SqlWhere {
            FilterMode::RawSql
        } else {
            FilterMode::Visual
        };

        let active_raw_sql = initial_filter.and_then(|s| {
            let trimmed = s.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        });

        let subscriptions = vec![
            cx.subscribe(
                &raw_sql_input,
                |this: &mut Self, _, event: &InputEvent, cx| match event {
                    InputEvent::Change => {
                        this.filter_error = None;
                        cx.notify();
                    }
                    InputEvent::PressEnter { .. } => {
                        this.apply_raw_sql(cx);
                    }
                    _ => {}
                },
            ),
            cx.subscribe(
                &save_name_input,
                |this: &mut Self, _, event: &InputEvent, cx| match event {
                    InputEvent::Change => {
                        this.save_error = None;
                        cx.notify();
                    }
                    InputEvent::PressEnter { .. } => {
                        this.commit_save(cx);
                    }
                    _ => {}
                },
            ),
        ];

        let next_highlight_id = loaded
            .highlight_rules
            .iter()
            .map(|r| r.id)
            .max()
            .unwrap_or(0)
            + 1;

        let mut bar = Self {
            engine,
            access,
            object,
            prefs_key,
            prefs,
            columns: Vec::new(),
            mode,
            busy: false,
            draft_rules: Vec::new(),
            applied_rules: Vec::new(),
            active_raw_sql,
            raw_sql_input,
            filter_error: None,
            builder_error: None,
            page_error: None,
            saved_filters: loaded.saved_filters,
            highlight_rules: loaded.highlight_rules,
            filter_inputs: HashMap::new(),
            highlight_inputs: HashMap::new(),
            next_filter_id: 1,
            next_highlight_id,
            active_popover: None,
            nested_popover: None,
            popover_focus: cx.focus_handle(),
            saving_target: None,
            save_name_input,
            save_error: None,
            highlights_dirty: false,
            highlight_save_seq: 0,
            _subscriptions: subscriptions,
        };

        let initial_highlights = bar.highlight_rules.clone();
        for rule in &initial_highlights {
            bar.ensure_highlight_inputs(rule, window, cx);
        }

        bar
    }

    /// Updates available table/query columns used by the Visual Filter and Highlight pickers.
    pub fn set_columns(&mut self, columns: Vec<ColumnInfo>, cx: &mut Context<Self>) {
        self.columns = columns;
        if let Some(first) = self.columns.first() {
            for rule in &mut self.draft_rules {
                if rule.column.is_empty() {
                    rule.column = first.name.clone();
                }
            }
        }
        cx.notify();
    }

    /// Updates the connection's access mode for subsequent SQL filter policy checks.
    pub fn set_access(&mut self, access: AccessMode, cx: &mut Context<Self>) {
        if self.access != access {
            self.access = access;
            cx.notify();
        }
    }

    /// Updates the target object reference and preferences key (e.g. after renaming a table).
    pub fn set_object(&mut self, object: String, prefs_key: String, cx: &mut Context<Self>) {
        self.object = object;
        self.prefs_key = prefs_key;
        cx.notify();
    }

    /// Marks whether the host grid is busy committing changes (disables filter mutations).
    pub fn set_busy(&mut self, busy: bool, cx: &mut Context<Self>) {
        if self.busy != busy {
            self.busy = busy;
            cx.notify();
        }
    }

    /// Displays or clears the page-load error banner below the filter strip.
    pub fn set_page_error(&mut self, err: Option<String>, cx: &mut Context<Self>) {
        if self.page_error != err {
            self.page_error = err;
            cx.notify();
        }
    }

    /// The bar's height (the strip and its bottom border) while no error line shows, so a
    /// parent can lay it out as a cached view without rendering it.
    pub fn fixed_height(&self) -> Option<Rems> {
        (self.filter_error.is_none() && self.page_error.is_none())
            .then(|| ui_rem(SUB_STRIP_HEIGHT + 1.))
    }

    /// Closes any open FilterBar popovers; returns `true` if a popover was open (for `Esc` chains).
    pub fn close_popovers(&mut self, cx: &mut Context<Self>) -> bool {
        if self.nested_popover.is_none() && self.active_popover.is_none() {
            return false;
        }
        if self.highlights_dirty {
            self.flush_highlight_prefs();
        }
        self.nested_popover = None;
        self.active_popover = None;
        self.saving_target = None;
        self.save_error = None;
        cx.notify();
        true
    }

    fn escape_popover(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.nested_popover.take().is_some() {
            self.popover_focus.focus(window, cx);
            cx.notify();
        } else if self.saving_target.is_some() {
            self.cancel_save(window, cx);
        } else {
            self.close_popovers(cx);
        }
    }

    /// Returns the currently configured conditional highlight rules.
    pub fn highlights(&self) -> &[HighlightRule] {
        &self.highlight_rules
    }

    // -------------------------------------------------------------------------
    // Input State Lifecycle Helpers
    // -------------------------------------------------------------------------

    fn ensure_filter_inputs(
        &mut self,
        rule: &FilterRule,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.filter_inputs.contains_key(&rule.id) {
            let inputs = self.create_rule_inputs(
                RuleKind::Filter,
                rule.id,
                rule.op,
                &rule.value,
                &rule.value_end,
                window,
                cx,
            );
            self.filter_inputs.insert(rule.id, inputs);
        }
    }

    fn ensure_highlight_inputs(
        &mut self,
        rule: &HighlightRule,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.highlight_inputs.contains_key(&rule.id) {
            let inputs = self.create_rule_inputs(
                RuleKind::Highlight,
                rule.id,
                rule.op,
                &rule.value,
                &rule.value_end,
                window,
                cx,
            );
            self.highlight_inputs.insert(rule.id, inputs);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn create_rule_inputs(
        &self,
        rule_kind: RuleKind,
        id: u64,
        op: FilterOp,
        initial_value: &str,
        initial_value_end: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> RuleInputs {
        let value = cx.new(|cx| InputState::new(window, cx).placeholder(value_placeholder(op)));
        let value_end = cx.new(|cx| InputState::new(window, cx).placeholder(tr("end")));
        if !initial_value.is_empty() {
            let v = initial_value.to_string();
            value.update(cx, |s, cx| s.set_value(v, window, cx));
        }
        if !initial_value_end.is_empty() {
            let v_end = initial_value_end.to_string();
            value_end.update(cx, |s, cx| s.set_value(v_end, window, cx));
        }
        let subs = vec![
            self.subscribe_rule_input(&value, rule_kind, id, false, cx),
            self.subscribe_rule_input(&value_end, rule_kind, id, true, cx),
        ];
        RuleInputs {
            value,
            value_end,
            _subs: subs,
        }
    }

    fn subscribe_rule_input(
        &self,
        input: &Entity<InputState>,
        rule_kind: RuleKind,
        id: u64,
        is_end: bool,
        cx: &mut Context<Self>,
    ) -> Subscription {
        cx.subscribe(input, move |this: &mut Self, input, event: &InputEvent, cx| {
            match (rule_kind, event) {
                (RuleKind::Filter, InputEvent::Change) => {
                    let text = input.read(cx).value().to_string();
                    if let Some(r) = this.draft_rules.iter_mut().find(|r| r.id == id) {
                        if is_end {
                            r.value_end = text;
                        } else {
                            r.value = text;
                        }
                    }
                    this.builder_error = None;
                    cx.notify();
                }
                (RuleKind::Filter, InputEvent::PressEnter { .. }) => {
                    this.apply_visual_rules(cx);
                }
                (RuleKind::Highlight, InputEvent::Change) => {
                    let text = input.read(cx).value().to_string();
                    if let Some(r) = this.highlight_rules.iter_mut().find(|r| r.id == id) {
                        let slot = if is_end {
                            &mut r.value_end
                        } else {
                            &mut r.value
                        };
                        if *slot != text {
                            *slot = text;
                            this.emit_highlights_debounced(cx);
                        }
                    }
                }
                (RuleKind::Highlight, InputEvent::Blur | InputEvent::PressEnter { .. })
                    if this.highlights_dirty =>
                {
                    this.flush_highlight_prefs();
                }
                _ => {}
            }
        })
    }

    fn prune_filter_inputs(&mut self) {
        let active: HashSet<u64> = self.draft_rules.iter().map(|r| r.id).collect();
        self.filter_inputs.retain(|id, _| active.contains(id));
    }

    fn focus_input_next_frame(
        &self,
        input: Entity<InputState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.on_next_frame(window, move |this, window, cx| {
            if this.active_popover.is_some() {
                input.update(cx, |s, cx| s.focus(window, cx));
            }
        });
    }

    // -------------------------------------------------------------------------
    // Visual Filter Actions
    // -------------------------------------------------------------------------

    fn default_column_name(&self) -> String {
        self.columns
            .first()
            .map(|c| c.name.clone())
            .unwrap_or_default()
    }

    fn alloc_filter_id(&mut self) -> u64 {
        let id = self.next_filter_id;
        self.next_filter_id += 1;
        id
    }

    fn add_filter_rule(&mut self, window: &mut Window, cx: &mut Context<Self>) -> u64 {
        self.add_filter_rule_for(self.default_column_name(), window, cx)
    }

    fn add_filter_rule_for(
        &mut self,
        column: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> u64 {
        let id = self.alloc_filter_id();
        let rule = FilterRule {
            id,
            enabled: true,
            combinator: FilterCombinator::And,
            column,
            op: FilterOp::Eq,
            value: String::new(),
            value_end: String::new(),
        };
        self.ensure_filter_inputs(&rule, window, cx);
        self.draft_rules.push(rule);
        self.builder_error = None;
        if let Some(inputs) = self.filter_inputs.get(&id) {
            self.focus_input_next_frame(inputs.value.clone(), window, cx);
        }
        cx.notify();
        id
    }

    /// Opens the Visual Filter Builder with a draft rule targeting `column`.
    pub fn open_filter_for_column(
        &mut self,
        column: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.mode = FilterMode::Visual;
        self.active_popover = Some(ActivePopover::FilterBuilder);
        self.nested_popover = None;
        self.saving_target = None;
        self.save_error = None;
        self.builder_error = None;
        if let Some(existing) = self
            .draft_rules
            .iter()
            .find(|r| r.column == column && !r.op.is_unary() && r.value.is_empty())
        {
            let id = existing.id;
            if let Some(inputs) = self.filter_inputs.get(&id) {
                self.focus_input_next_frame(inputs.value.clone(), window, cx);
            }
            cx.notify();
        } else {
            self.add_filter_rule_for(column, window, cx);
        }
    }

    fn open_filter_builder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.active_popover = Some(ActivePopover::FilterBuilder);
        self.nested_popover = None;
        self.saving_target = None;
        self.save_error = None;
        self.builder_error = None;
        if self.draft_rules.is_empty() {
            self.add_filter_rule(window, cx);
        } else {
            cx.notify();
        }
    }

    fn open_rule_in_builder(&mut self, rule_id: u64, window: &mut Window, cx: &mut Context<Self>) {
        // Restore from applied_rules if the user previously deleted the draft without applying.
        if !self.draft_rules.iter().any(|r| r.id == rule_id)
            && let Some(rule) = self.applied_rules.iter().find(|r| r.id == rule_id).cloned()
        {
            self.ensure_filter_inputs(&rule, window, cx);
            self.draft_rules.push(rule);
        }
        self.active_popover = Some(ActivePopover::FilterBuilder);
        self.nested_popover = None;
        self.saving_target = None;
        self.save_error = None;
        self.builder_error = None;
        let is_unary = self
            .draft_rules
            .iter()
            .find(|r| r.id == rule_id)
            .is_some_and(|r| r.op.is_unary());
        if !is_unary && let Some(inputs) = self.filter_inputs.get(&rule_id) {
            self.focus_input_next_frame(inputs.value.clone(), window, cx);
        }
        cx.notify();
    }

    fn remove_draft_rule(&mut self, rule_id: u64, cx: &mut Context<Self>) {
        self.draft_rules.retain(|r| r.id != rule_id);
        self.prune_filter_inputs();
        self.nested_popover = None;
        self.builder_error = None;
        cx.notify();
    }

    fn quick_remove_applied_rule(&mut self, rule_id: u64, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.applied_rules.retain(|r| r.id != rule_id);
        self.draft_rules.retain(|r| r.id != rule_id);
        self.prune_filter_inputs();
        match compile_filter_sql(self.engine, &self.columns, &self.applied_rules)
            .and_then(|sql| self.validate_sql(sql))
        {
            Ok(checked) => {
                self.filter_error = None;
                cx.emit(FilterBarEvent::ApplySql(checked));
            }
            Err(err) => {
                self.filter_error = Some(err);
            }
        }
        cx.notify();
    }

    fn validate_sql(&self, sql: Option<String>) -> Result<Option<String>, String> {
        match sql {
            Some(raw) => check_filter(self.engine, self.access, &self.object, &raw),
            None => Ok(None),
        }
    }

    fn apply_visual_rules(&mut self, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        match compile_filter_sql(self.engine, &self.columns, &self.draft_rules)
            .and_then(|sql| self.validate_sql(sql))
        {
            Ok(checked) => {
                self.applied_rules = self.draft_rules.clone();
                self.active_raw_sql = None;
                self.builder_error = None;
                self.filter_error = None;
                self.close_popovers(cx);
                cx.emit(FilterBarEvent::ApplySql(checked));
                cx.notify();
            }
            Err(err) => {
                self.builder_error = Some(err);
                cx.notify();
            }
        }
    }

    fn clear_visual_rules(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.draft_rules.clear();
        self.applied_rules.clear();
        self.active_raw_sql = None;
        self.filter_inputs.clear();
        self.raw_sql_input
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.builder_error = None;
        self.filter_error = None;
        self.close_popovers(cx);
        cx.emit(FilterBarEvent::ApplySql(None));
        cx.notify();
    }

    fn set_filter_rule_op(
        &mut self,
        rule_id: u64,
        op: FilterOp,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(rule) = self.draft_rules.iter_mut().find(|r| r.id == rule_id) {
            rule.op = op;
        }
        if let Some(inputs) = self.filter_inputs.get(&rule_id) {
            inputs
                .value
                .update(cx, |s, cx| s.set_placeholder(value_placeholder(op), window, cx));
        }
        self.nested_popover = None;
        self.builder_error = None;
        cx.notify();
    }

    fn set_filter_rule_value(
        &mut self,
        rule_id: u64,
        val: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(rule) = self.draft_rules.iter_mut().find(|r| r.id == rule_id) {
            rule.value = val.clone();
        }
        if let Some(inputs) = self.filter_inputs.get(&rule_id) {
            inputs
                .value
                .update(cx, |s, cx| s.set_value(val, window, cx));
        }
        self.nested_popover = None;
        self.builder_error = None;
        cx.notify();
    }

    // -------------------------------------------------------------------------
    // Raw SQL Mode & One-Way Switching
    // -------------------------------------------------------------------------

    fn switch_to_raw_sql(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let prefill = if let Some(ref raw) = self.active_raw_sql {
            raw.clone()
        } else {
            compile_filter_sql(self.engine, &self.columns, &self.applied_rules)
                .ok()
                .flatten()
                .unwrap_or_default()
        };
        self.raw_sql_input
            .update(cx, |s, cx| s.set_value(prefill, window, cx));
        self.mode = FilterMode::RawSql;
        self.filter_error = None;
        self.close_popovers(cx);
        let input = self.raw_sql_input.clone();
        cx.on_next_frame(window, move |_, window, cx| {
            input.update(cx, |s, cx| s.focus(window, cx));
        });
        cx.notify();
    }

    fn switch_to_visual(&mut self, cx: &mut Context<Self>) {
        self.mode = FilterMode::Visual;
        self.filter_error = None;
        self.close_popovers(cx);
        cx.notify();
    }

    fn apply_raw_sql(&mut self, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let text = self.raw_sql_input.read(cx).value().to_string();
        match check_filter(self.engine, self.access, &self.object, &text) {
            Ok(checked) => {
                self.filter_error = None;
                self.active_raw_sql = checked.clone();
                self.applied_rules.clear();
                cx.emit(FilterBarEvent::ApplySql(checked));
            }
            Err(err) => {
                self.filter_error = Some(err);
            }
        }
        cx.notify();
    }

    fn clear_raw_sql(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.raw_sql_input
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.active_raw_sql = None;
        self.applied_rules.clear();
        self.filter_error = None;
        cx.emit(FilterBarEvent::ApplySql(None));
        cx.notify();
    }

    // -------------------------------------------------------------------------
    // Saved Filters
    // -------------------------------------------------------------------------

    fn current_saveable_body(&self, cx: &App) -> Result<SavedFilterBody, String> {
        let raw_sql_input = self.raw_sql_input.read(cx).value();
        resolve_saveable_body(
            self.saving_target == Some(SaveTarget::FilterBuilder),
            self.mode,
            self.engine,
            self.access,
            &self.object,
            &self.columns,
            &self.applied_rules,
            &self.draft_rules,
            self.active_raw_sql.as_deref(),
            raw_sql_input.as_ref(),
        )
    }

    fn can_save_from_saved_popover(&self, cx: &App) -> bool {
        match self.mode {
            FilterMode::RawSql => !self.raw_sql_input.read(cx).value().trim().is_empty(),
            FilterMode::Visual => {
                self.applied_rules.iter().any(|r| r.enabled)
                    || self.active_raw_sql.is_some()
                    || self.draft_rules.iter().any(|r| r.enabled)
            }
        }
    }

    fn begin_save(&mut self, target: SaveTarget, window: &mut Window, cx: &mut Context<Self>) {
        self.saving_target = Some(target);
        self.save_error = None;
        self.save_name_input
            .update(cx, |s, cx| s.set_value("", window, cx));
        let input = self.save_name_input.clone();
        cx.on_next_frame(window, move |this, window, cx| {
            if this.saving_target.is_some() {
                input.update(cx, |s, cx| s.focus(window, cx));
            }
        });
        cx.notify();
    }

    fn cancel_save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.saving_target = None;
        self.save_error = None;
        if self.active_popover.is_some() {
            self.popover_focus.focus(window, cx);
        }
        cx.notify();
    }

    fn commit_save(&mut self, cx: &mut Context<Self>) {
        let name = self.save_name_input.read(cx).value().trim().to_string();
        if name.is_empty() {
            self.save_error = Some(tr("Enter a name for this filter").into());
            cx.notify();
            return;
        }
        let body = match self.current_saveable_body(cx) {
            Ok(body) => body,
            Err(err) => {
                self.save_error = Some(err);
                cx.notify();
                return;
            }
        };
        let saved = SavedFilter {
            id: Uuid::new_v4().to_string(),
            name,
            body,
        };
        self.saved_filters.push(saved);
        self.persist_saved_filters();
        self.saving_target = None;
        self.save_error = None;
        cx.notify();
    }

    fn delete_saved_filter(&mut self, id: &str, cx: &mut Context<Self>) {
        let before = self.saved_filters.len();
        self.saved_filters.retain(|f| f.id != id);
        if self.saved_filters.len() != before {
            self.persist_saved_filters();
            cx.notify();
        }
    }

    fn apply_saved_filter(
        &mut self,
        saved: &SavedFilter,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy {
            return;
        }
        match &saved.body {
            SavedFilterBody::Visual { rules } => {
                let mut loaded_rules = rules.clone();
                // Re-assign fresh rule IDs to avoid colliding with existing draft input keys.
                self.draft_rules.clear();
                self.filter_inputs.clear();
                for r in &mut loaded_rules {
                    r.id = self.alloc_filter_id();
                    self.ensure_filter_inputs(r, window, cx);
                }
                self.draft_rules = loaded_rules;
                self.mode = FilterMode::Visual;
                match compile_filter_sql(self.engine, &self.columns, &self.draft_rules)
                    .and_then(|sql| self.validate_sql(sql))
                {
                    Ok(checked) => {
                        self.applied_rules = self.draft_rules.clone();
                        self.active_raw_sql = None;
                        self.filter_error = None;
                        self.builder_error = None;
                        self.close_popovers(cx);
                        cx.emit(FilterBarEvent::ApplySql(checked));
                    }
                    Err(err) => {
                        self.builder_error = Some(err);
                        self.active_popover = Some(ActivePopover::FilterBuilder);
                        self.nested_popover = None;
                        self.saving_target = None;
                    }
                }
            }
            SavedFilterBody::RawSql { sql } => {
                self.mode = FilterMode::RawSql;
                self.raw_sql_input
                    .update(cx, |s, cx| s.set_value(sql.clone(), window, cx));
                match check_filter(self.engine, self.access, &self.object, sql) {
                    Ok(checked) => {
                        self.active_raw_sql = checked.clone();
                        self.applied_rules.clear();
                        self.filter_error = None;
                        self.close_popovers(cx);
                        cx.emit(FilterBarEvent::ApplySql(checked));
                    }
                    Err(err) => {
                        self.filter_error = Some(err);
                        self.close_popovers(cx);
                    }
                }
            }
        }
        cx.notify();
    }

    fn persist_saved_filters(&self) {
        let filters = self.saved_filters.clone();
        self.prefs.update(&self.prefs_key, |prefs| {
            prefs.saved_filters = filters;
        });
    }

    // -------------------------------------------------------------------------
    // Conditional Highlight Rules
    // -------------------------------------------------------------------------

    fn add_highlight_rule(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let id = self.next_highlight_id;
        self.next_highlight_id += 1;
        let color = HIGHLIGHT_COLORS[self.highlight_rules.len() % HIGHLIGHT_COLORS.len()].0;
        let rule = HighlightRule {
            id,
            enabled: true,
            column: self.default_column_name(),
            op: FilterOp::Eq,
            value: String::new(),
            value_end: String::new(),
            scope: HighlightScope::Row,
            color,
        };
        self.ensure_highlight_inputs(&rule, window, cx);
        self.highlight_rules.push(rule);
        if let Some(inputs) = self.highlight_inputs.get(&id) {
            self.focus_input_next_frame(inputs.value.clone(), window, cx);
        }
        self.commit_highlight_change(cx);
    }

    fn remove_highlight_rule(&mut self, rule_id: u64, cx: &mut Context<Self>) {
        self.highlight_rules.retain(|r| r.id != rule_id);
        self.highlight_inputs.remove(&rule_id);
        self.nested_popover = None;
        self.commit_highlight_change(cx);
    }

    fn move_highlight_rule(&mut self, idx: usize, delta: isize, cx: &mut Context<Self>) {
        let target = idx as isize + delta;
        if target < 0 || (target as usize) >= self.highlight_rules.len() {
            return;
        }
        self.highlight_rules.swap(idx, target as usize);
        self.commit_highlight_change(cx);
    }

    fn set_highlight_rule_op(
        &mut self,
        rule_id: u64,
        op: FilterOp,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(rule) = self.highlight_rules.iter_mut().find(|r| r.id == rule_id) {
            rule.op = op;
        }
        if let Some(inputs) = self.highlight_inputs.get(&rule_id) {
            inputs
                .value
                .update(cx, |s, cx| s.set_placeholder(value_placeholder(op), window, cx));
        }
        self.nested_popover = None;
        self.commit_highlight_change(cx);
    }

    fn set_highlight_rule_value(
        &mut self,
        rule_id: u64,
        val: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(rule) = self.highlight_rules.iter_mut().find(|r| r.id == rule_id) {
            rule.value = val.clone();
        }
        if let Some(inputs) = self.highlight_inputs.get(&rule_id) {
            inputs
                .value
                .update(cx, |s, cx| s.set_value(val, window, cx));
        }
        self.nested_popover = None;
        self.commit_highlight_change(cx);
    }

    fn commit_highlight_change(&mut self, cx: &mut Context<Self>) {
        self.flush_highlight_prefs();
        cx.emit(FilterBarEvent::HighlightsChanged(
            self.highlight_rules.clone(),
        ));
        cx.notify();
    }

    fn emit_highlights_debounced(&mut self, cx: &mut Context<Self>) {
        self.highlights_dirty = true;
        self.highlight_save_seq = self.highlight_save_seq.wrapping_add(1);
        let seq = self.highlight_save_seq;
        cx.emit(FilterBarEvent::HighlightsChanged(
            self.highlight_rules.clone(),
        ));
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(HIGHLIGHT_SAVE_DEBOUNCE)
                .await;
            let _ = this.update(cx, |this, _| {
                if this.highlight_save_seq == seq && this.highlights_dirty {
                    this.flush_highlight_prefs();
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn flush_highlight_prefs(&mut self) {
        self.highlights_dirty = false;
        let rules = self.highlight_rules.clone();
        self.prefs.update(&self.prefs_key, |prefs| {
            prefs.highlight_rules = rules;
        });
    }

    // -------------------------------------------------------------------------
    // Rendering: Top 36px Strip
    // -------------------------------------------------------------------------

    fn render_visual_left(&self, p: &Palette, mono: SharedString, cx: &mut Context<Self>) -> Div {
        let enabled_applied: Vec<&FilterRule> =
            self.applied_rules.iter().filter(|r| r.enabled).collect();
        let has_chips = !enabled_applied.is_empty() || self.active_raw_sql.is_some();

        let builder_open = self.active_popover == Some(ActivePopover::FilterBuilder);
        let weak = cx.entity().downgrade();
        let filter_trigger = MantaButton::new("filter-add-btn")
            .icon(Icon::new(IconName::Plus))
            .label(tr("Filter"))
            .outline();

        let filter_popover = Popover::new("filter-builder-popover")
            .anchor(Anchor::TopLeft)
            .open(builder_open)
            .on_open_change(move |is_open, window, cx| {
                weak.update(cx, |this, cx| {
                    if *is_open {
                        this.open_filter_builder(window, cx);
                    } else if this.active_popover == Some(ActivePopover::FilterBuilder) {
                        this.close_popovers(cx);
                    }
                })
                .ok();
            })
            .trigger(filter_trigger)
            .map(|pop| popover_frame(pop, cx))
            .when(builder_open, |pop| {
                pop.child(self.render_filter_builder_popover(p, mono.clone(), cx))
            });

        div()
            .flex_1()
            .min_w_0()
            .flex()
            .items_center()
            .gap_1p5()
            .when(has_chips, |d| {
                let raw_chip = self.active_raw_sql.as_ref().map(|sql| {
                    let display = format!("SQL: {}", sql_chip_summary(sql));
                    let tip = trf!("Raw SQL: {sql}", sql = sql);
                    render_filter_chip(
                        ("raw-sql-active-chip", 0u64),
                        ("raw-sql-chip-clear", 0u64),
                        display,
                        tip,
                        p.muted,
                        p,
                        mono.clone(),
                        cx.listener(|this, _: &ClickEvent, window, cx| {
                            this.switch_to_raw_sql(window, cx);
                        }),
                        cx.listener(|this, _: &ClickEvent, window, cx| {
                            cx.stop_propagation();
                            this.clear_raw_sql(window, cx);
                        }),
                    )
                });

                d.child(
                    div()
                        .id("filter-chips-scroll")
                        .min_w_0()
                        .overflow_x_scroll()
                        .flex()
                        .items_center()
                        .gap_1()
                        .children(raw_chip)
                        .children(enabled_applied.into_iter().map(|rule| {
                            let id = rule.id;
                            let label = rule_chip_label(rule);
                            render_filter_chip(
                                ("filter-chip", id),
                                ("filter-chip-remove", id),
                                label.clone(),
                                label,
                                p.accent,
                                p,
                                mono.clone(),
                                cx.listener(move |this, _: &ClickEvent, window, cx| {
                                    this.open_rule_in_builder(id, window, cx);
                                }),
                                cx.listener(move |this, _: &ClickEvent, _, cx| {
                                    cx.stop_propagation();
                                    this.quick_remove_applied_rule(id, cx);
                                }),
                            )
                        })),
                )
            })
            .child(div().flex_none().child(filter_popover))
            .child(
                MantaButton::new("filter-mode-sql")
                    .icon(Icon::new(IconName::Code))
                    .label("SQL")
                    .ghost()
                    .flex_none()
                    .tooltip(tr("Switch to raw SQL WHERE editor (one-way)"))
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.switch_to_raw_sql(window, cx);
                    })),
            )
    }

    fn render_raw_sql_left(&self, p: &Palette, mono: SharedString, cx: &mut Context<Self>) -> Div {
        let has_text = !self.raw_sql_input.read(cx).value().trim().is_empty();
        div()
            .flex_1()
            .min_w_0()
            .flex()
            .items_center()
            .gap_1p5()
            .child(
                div().flex_1().min_w_0().font_family(mono).child(
                    Input::new(&self.raw_sql_input).manta_input(InputSize::Regular).prefix(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .type_role(TypeRole::GroupLabel)
                            .text_color(rgb(p.muted))
                            .child(Icon::new(IconName::Funnel).size_3p5())
                            .child("WHERE"),
                    ),
                ),
            )
            .child(
                MantaButton::new("filter-raw-apply")
                    .label(tr("Apply"))
                    .outline()
                    .flex_none()
                    .disabled(self.busy)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.apply_raw_sql(cx);
                    })),
            )
            .child(
                MantaButton::new("filter-raw-clear")
                    .label(tr("Clear"))
                    .ghost()
                    .flex_none()
                    .disabled(self.busy || (!has_text && self.active_raw_sql.is_none()))
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.clear_raw_sql(window, cx);
                    })),
            )
            .child(
                MantaButton::new("filter-mode-visual")
                    .icon(Icon::new(IconName::ListFilter))
                    .label(tr("Visual"))
                    .ghost()
                    .flex_none()
                    .tooltip(tr("Return to Visual Filter mode"))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.switch_to_visual(cx);
                    })),
            )
    }

    fn render_pinned_right(&self, p: &Palette, mono: SharedString, cx: &mut Context<Self>) -> Div {
        let saved_open = self.active_popover == Some(ActivePopover::SavedFilters);
        let highlights_open = self.active_popover == Some(ActivePopover::Highlights);
        let enabled_highlights = self.highlight_rules.iter().filter(|r| r.enabled).count();

        let weak_saved = cx.entity().downgrade();
        let saved_btn = MantaButton::new("filter-saved-btn")
            .icon(Icon::new(IconName::Star))
            .label(tr("Saved"))
            .dropdown_caret(true)
            .ghost();
        let saved_popover = Popover::new("filter-saved-popover")
            .anchor(Anchor::TopRight)
            .open(saved_open)
            .on_open_change(move |is_open, _, cx| {
                weak_saved
                    .update(cx, |this, cx| {
                        if *is_open {
                            this.active_popover = Some(ActivePopover::SavedFilters);
                            this.nested_popover = None;
                            this.saving_target = None;
                            this.save_error = None;
                            cx.notify();
                        } else if this.active_popover == Some(ActivePopover::SavedFilters) {
                            this.close_popovers(cx);
                        }
                    })
                    .ok();
            })
            .trigger(saved_btn)
            .map(|pop| popover_frame(pop, cx))
            .when(saved_open, |pop| {
                pop.child(self.render_saved_filters_popover(p, mono.clone(), cx))
            });

        let weak_hi = cx.entity().downgrade();
        let hi_label = trf!("Highlights ({n})", n = enabled_highlights);
        let hi_btn = MantaButton::new("filter-highlights-btn")
            .icon(Icon::new(IconName::Palette))
            .label(hi_label)
            .dropdown_caret(true)
            .ghost()
            .when(enabled_highlights > 0, |b| b.text_color(rgb(p.accent)));
        let hi_popover = Popover::new("filter-highlights-popover")
            .anchor(Anchor::TopRight)
            .open(highlights_open)
            .on_open_change(move |is_open, _, cx| {
                weak_hi
                    .update(cx, |this, cx| {
                        if *is_open {
                            this.active_popover = Some(ActivePopover::Highlights);
                            this.nested_popover = None;
                            this.saving_target = None;
                            cx.notify();
                        } else if this.active_popover == Some(ActivePopover::Highlights) {
                            this.close_popovers(cx);
                        }
                    })
                    .ok();
            })
            .trigger(hi_btn)
            .map(|pop| popover_frame(pop, cx))
            .when(highlights_open, |pop| {
                pop.child(self.render_highlights_popover(p, mono, cx))
            });

        div()
            .flex_none()
            .flex()
            .items_center()
            .gap_1()
            .child(saved_popover)
            .child(hi_popover)
    }

    // -------------------------------------------------------------------------
    // Rendering: Filter Builder Popover
    // -------------------------------------------------------------------------

    fn render_filter_builder_popover(
        &self,
        p: &Palette,
        mono: SharedString,
        cx: &mut Context<Self>,
    ) -> Div {
        let preview_result = compile_filter_sql(self.engine, &self.columns, &self.draft_rules);
        let can_save = matches!(preview_result, Ok(Some(_)));

        let rows_view = if self.draft_rules.is_empty() {
            div()
                .py_4()
                .type_role(TypeRole::Secondary)
                .text_color(rgb(p.muted))
                .text_center()
                .child(tr("No filter rules. Add a rule or click Clear to show all rows."))
                .into_any_element()
        } else {
            div()
                .id("filter-builder-rules-list")
                .max_h(px(POPOVER_LIST_MAX_HEIGHT))
                .overflow_y_scroll()
                .flex()
                .flex_col()
                .gap_1p5()
                .children(
                    self.draft_rules
                        .iter()
                        .enumerate()
                        .map(|(idx, rule)| self.render_filter_rule_row(idx, rule, p, mono.clone(), cx)),
                )
                .into_any_element()
        };

        let preview_line = match &preview_result {
            Ok(Some(sql)) => {
                let tip = sql.clone();
                div()
                    .id("filter-builder-sql-preview")
                    .px_2()
                    .py_1()
                    .corner_sm()
                    .bg(rgb(p.bg))
                    .border_1()
                    .border_color(rgb(p.border))
                    .font_family(mono.clone())
                    .type_role(TypeRole::Secondary)
                    .text_color(rgb(p.muted))
                    .truncate()
                    .tooltip(move |window, cx| {
                        tooltip_sized(Tooltip::new(tip.clone())).build(window, cx)
                    })
                    .child(format!("WHERE {sql}"))
                    .into_any_element()
            }
            Ok(None) => div()
                .px_2()
                .py_1()
                .type_role(TypeRole::Secondary)
                .italic()
                .text_color(rgb(p.muted))
                .child(tr("All rows (no enabled conditions)"))
                .into_any_element(),
            Err(err) => div()
                .px_2()
                .py_1()
                .type_role(TypeRole::Secondary)
                .text_color(rgb(p.warning))
                .truncate()
                .child(err.clone())
                .into_any_element(),
        };

        self.popover_body_container(cx)
            .w(ui_rem(BUILDER_POPOVER_WIDTH))
            .max_w(ui_rem(660.))
            .gap_2p5()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .type_role(TypeRole::SectionTitle)
                            .text_color(rgb(p.text))
                            .child(tr("Filter Builder")),
                    )
                    .child(
                        div()
                            .type_role(TypeRole::Secondary)
                            .text_color(rgb(p.muted))
                            .child(tr("Enter to apply · Esc to close")),
                    ),
            )
            .child(rows_view)
            .child(preview_line)
            .when_some(self.builder_error.clone(), |d, err| {
                d.child(
                    div()
                        .px_2()
                        .py_1()
                        .corner_sm()
                        .bg(with_alpha(p.danger, 0.10))
                        .type_role(TypeRole::Secondary)
                        .text_color(rgb(p.danger))
                        .child(err),
                )
            })
            .when(self.saving_target == Some(SaveTarget::FilterBuilder), |d| {
                d.child(self.render_inline_save_row("fb-save", p, cx))
            })
            .child(
                div()
                    .pt_1p5()
                    .border_t_1()
                    .border_color(rgb(p.border))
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
                                ghost_button("fb-add-rule", tr("Add rule"), Some(IconName::Plus))
                                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                        this.add_filter_rule(window, cx);
                                    })),
                            )
                            .child(
                                ghost_button("fb-save-btn", tr("Save…"), Some(IconName::Save))
                                    .disabled(!can_save)
                                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                        this.begin_save(SaveTarget::FilterBuilder, window, cx);
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .child(
                                ghost_button("fb-clear-btn", tr("Clear"), None)
                                    .disabled(self.busy)
                                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                        this.clear_visual_rules(window, cx);
                                    })),
                            )
                            .child(
                                primary_button("fb-apply-btn", tr("Apply"), None)
                                    .disabled(self.busy)
                                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                        this.apply_visual_rules(cx);
                                    })),
                            ),
                    ),
            )
    }

    fn render_filter_rule_row(
        &self,
        idx: usize,
        rule: &FilterRule,
        p: &Palette,
        mono: SharedString,
        cx: &mut Context<Self>,
    ) -> Div {
        let id = rule.id;
        let first_enabled = self
            .draft_rules
            .iter()
            .position(|r| r.enabled)
            .is_some_and(|pos| pos == idx);

        let combinator_slot: AnyElement = if idx == 0 || first_enabled {
            div()
                .w(ui_rem(64.))
                .flex_none()
                .px_1p5()
                .type_role(TypeRole::GroupLabel)
                .text_color(rgb(p.muted))
                .child("WHERE")
                .into_any_element()
        } else {
            self.render_combinator_picker(id, rule.combinator, p, cx)
        };

        let col_picker = self.render_column_picker(
            RuleKind::Filter,
            id,
            &rule.column,
            false,
            px(138.),
            p,
            mono.clone(),
            cx,
        );
        let op_picker = self.render_op_picker(RuleKind::Filter, id, rule.op, p, cx);
        let value_slot = self.render_value_inputs(
            RuleKind::Filter,
            id,
            &rule.column,
            rule.op,
            self.filter_inputs.get(&id),
            p,
            mono,
            cx,
        );

        div()
            .flex()
            .items_center()
            .gap_1p5()
            .opacity(if rule.enabled { 1.0 } else { 0.55 })
            .child(
                checkbox_sized(Checkbox::new(("fb-rule-en", id)))
                    .checked(rule.enabled)
                    .on_change(cx.listener(move |this, checked: &bool, _, cx| {
                        if let Some(r) = this.draft_rules.iter_mut().find(|r| r.id == id) {
                            r.enabled = *checked;
                        }
                        this.builder_error = None;
                        cx.notify();
                    })),
            )
            .child(combinator_slot)
            .child(col_picker)
            .child(op_picker)
            .child(value_slot)
            .child(
                icon_button(("fb-rule-del", id), IconName::X, tr("Remove rule"))
                    .size(ButtonSize::IconSm)
                    .flex_none()
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.remove_draft_rule(id, cx);
                    })),
            )
    }

    fn render_combinator_picker(
        &self,
        rule_id: u64,
        combinator: FilterCombinator,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let label = match combinator {
            FilterCombinator::And => "AND",
            FilterCombinator::Or => "OR",
        };
        let trigger = MantaButton::new(("fb-comb-btn", rule_id))
            .label(label)
            .dropdown_caret(true)
            .outline()
            .w(px(64.));

        self.nested_picker_popover(
            ("fb-comb-pop", rule_id),
            Anchor::TopLeft,
            NestedPopover::FilterCombinator(rule_id),
            trigger,
            cx,
            |_this, cx| {
                div()
                    .w(px(86.))
                    .flex()
                    .flex_col()
                    .children([(FilterCombinator::And, "AND"), (FilterCombinator::Or, "OR")].iter().enumerate().map(
                        |(oi, (opt, text))| {
                            let opt = *opt;
                            let selected = opt == combinator;
                            picker_option_row(("fb-comb-opt", oi), selected, p)
                                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                    if let Some(r) =
                                        this.draft_rules.iter_mut().find(|r| r.id == rule_id)
                                    {
                                        r.combinator = opt;
                                    }
                                    this.nested_popover = None;
                                    this.builder_error = None;
                                    cx.notify();
                                }))
                                .child(div().type_role(TypeRole::Body).child(*text))
                                .when(selected, |d| {
                                    d.child(
                                        Icon::new(IconName::Check)
                                            .size_3()
                                            .text_color(rgb(p.accent)),
                                    )
                                })
                        },
                    ))
                    .into_any_element()
            },
        )
    }

    // -------------------------------------------------------------------------
    // Rendering: Saved Filters Popover
    // -------------------------------------------------------------------------

    fn render_saved_filters_popover(
        &self,
        p: &Palette,
        mono: SharedString,
        cx: &mut Context<Self>,
    ) -> Div {
        let can_save = self.can_save_from_saved_popover(cx);
        let list_view = if self.saved_filters.is_empty() {
            div()
                .py_4()
                .type_role(TypeRole::Secondary)
                .text_color(rgb(p.muted))
                .text_center()
                .child(tr("No saved filters for this table yet."))
                .into_any_element()
        } else {
            div()
                .id("saved-filters-list")
                .max_h(px(POPOVER_LIST_MAX_HEIGHT))
                .overflow_y_scroll()
                .flex()
                .flex_col()
                .gap_1()
                .children(self.saved_filters.iter().enumerate().map(|(i, sf)| {
                    let sf_apply = sf.clone();
                    let sf_del = sf.id.clone();
                    let (badge, preview) = saved_filter_summary(&sf.body);
                    div()
                        .id(("saved-filter-row", i))
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .px_2()
                        .py_1p5()
                        .corner_md()
                        .cursor_pointer()
                        .hover(|s| s.bg(rgb(p.hover)))
                        .when(!self.busy, |d| {
                            d.on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                this.apply_saved_filter(&sf_apply, window, cx);
                            }))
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
                                        .flex()
                                        .items_center()
                                        .gap_1p5()
                                        .child(
                                            div()
                                                .flex_none()
                                                .px_1()
                                                .corner_sm()
                                                .bg(with_alpha(p.muted, 0.15))
                                                .type_role(TypeRole::Micro)
                                                .text_color(rgb(p.muted))
                                                .child(badge),
                                        )
                                        .child(
                                            div()
                                                .min_w_0()
                                                .truncate()
                                                .type_role(TypeRole::Body)
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(rgb(p.text))
                                                .child(sf.name.clone()),
                                        ),
                                )
                                .child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .font_family(mono.clone())
                                        .type_role(TypeRole::Secondary)
                                        .text_color(rgb(p.muted))
                                        .child(preview),
                                ),
                        )
                        .child(
                            icon_button(("saved-filter-del", i), IconName::Trash, tr("Delete saved filter"))
                                .size(ButtonSize::IconSm)
                                .flex_none()
                                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                    cx.stop_propagation();
                                })
                                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                    cx.stop_propagation();
                                    this.delete_saved_filter(&sf_del, cx);
                                })),
                        )
                }))
                .into_any_element()
        };

        self.popover_body_container(cx)
            .w(ui_rem(SAVED_POPOVER_WIDTH))
            .gap_2()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .type_role(TypeRole::SectionTitle)
                            .text_color(rgb(p.text))
                            .child(tr("Saved Filters")),
                    )
                    .child(
                        div()
                            .type_role(TypeRole::Secondary)
                            .text_color(rgb(p.muted))
                            .child(format!("{}", self.saved_filters.len())),
                    ),
            )
            .child(list_view)
            .when(self.saving_target == Some(SaveTarget::SavedPopover), |d| {
                d.child(self.render_inline_save_row("saved-pop-save", p, cx))
            })
            .when(self.saving_target != Some(SaveTarget::SavedPopover), |d| {
                d.child(
                    div()
                        .pt_1p5()
                        .border_t_1()
                        .border_color(rgb(p.border))
                        .flex()
                        .items_center()
                        .child(
                            ghost_button(
                                "saved-add-current",
                                tr("Save current filter…"),
                                Some(IconName::Plus),
                            )
                            .w_full()
                            .disabled(!can_save)
                            .when(!can_save, |b| {
                                b.tooltip(tr("Apply or add a filter rule first"))
                            })
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.begin_save(SaveTarget::SavedPopover, window, cx);
                            })),
                        ),
                )
            })
    }

    // -------------------------------------------------------------------------
    // Rendering: Highlights Popover
    // -------------------------------------------------------------------------

    fn render_highlights_popover(
        &self,
        p: &Palette,
        mono: SharedString,
        cx: &mut Context<Self>,
    ) -> Div {
        let len = self.highlight_rules.len();
        let list_view = if len == 0 {
            div()
                .py_4()
                .type_role(TypeRole::Secondary)
                .text_color(rgb(p.muted))
                .text_center()
                .child(tr("No highlight rules yet. Rules tint matching rows or cells client-side."))
                .into_any_element()
        } else {
            div()
                .id("highlight-rules-list")
                .max_h(px(290.))
                .overflow_y_scroll()
                .flex()
                .flex_col()
                .gap_2()
                .children(self.highlight_rules.iter().enumerate().map(|(idx, rule)| {
                    self.render_highlight_rule_card(idx, len, rule, p, mono.clone(), cx)
                }))
                .into_any_element()
        };

        self.popover_body_container(cx)
            .w(ui_rem(HIGHLIGHTS_POPOVER_WIDTH))
            .max_w(ui_rem(580.))
            .gap_2p5()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .type_role(TypeRole::SectionTitle)
                            .text_color(rgb(p.text))
                            .child(tr("Conditional Highlights")),
                    )
                    .child(
                        div()
                            .type_role(TypeRole::Secondary)
                            .text_color(rgb(p.muted))
                            .child(tr("Cell rules override Row rules; first match wins")),
                    ),
            )
            .child(list_view)
            .child(
                div()
                    .pt_1p5()
                    .border_t_1()
                    .border_color(rgb(p.border))
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        ghost_button("hi-add-rule", tr("Add Rule"), Some(IconName::Plus))
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.add_highlight_rule(window, cx);
                            })),
                    )
                    .child(
                        div()
                            .type_role(TypeRole::Secondary)
                            .text_color(rgb(p.muted))
                            .child(tr("Saved automatically")),
                    ),
            )
    }

    fn render_highlight_rule_card(
        &self,
        idx: usize,
        total: usize,
        rule: &HighlightRule,
        p: &Palette,
        mono: SharedString,
        cx: &mut Context<Self>,
    ) -> Div {
        let id = rule.id;
        let col_picker = self.render_column_picker(
            RuleKind::Highlight,
            id,
            &rule.column,
            true,
            px(130.),
            p,
            mono.clone(),
            cx,
        );
        let op_picker = self.render_op_picker(RuleKind::Highlight, id, rule.op, p, cx);
        let value_slot = self.render_value_inputs(
            RuleKind::Highlight,
            id,
            &rule.column,
            rule.op,
            self.highlight_inputs.get(&id),
            p,
            mono,
            cx,
        );

        let scope_toggle = div()
            .flex()
            .items_center()
            .corner_sm()
            .border_1()
            .border_color(rgb(p.border))
            .overflow_hidden()
            .children(
                [
                    (HighlightScope::Row, tr("Row"), "hi-scope-row"),
                    (HighlightScope::Cell, tr("Cell"), "hi-scope-cell"),
                ]
                .map(|(scope, label, scope_id)| {
                    let active = rule.scope == scope;
                    div()
                        .id((scope_id, id))
                        .px_2()
                        .py_0p5()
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
                                .hover(|s| s.bg(rgb(p.hover)))
                        })
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            if let Some(r) = this.highlight_rules.iter_mut().find(|r| r.id == id)
                                && r.scope != scope
                            {
                                r.scope = scope;
                                this.commit_highlight_change(cx);
                            }
                        }))
                        .child(label)
                }),
            );

        let swatches = div().flex().items_center().gap_1().children(
            HIGHLIGHT_COLORS.iter().map(|(color, name, swatch_id)| {
                let selected = rule.color == *color;
                let color_val = *color;
                let swatch_rgb = highlight_swatch_rgb(color_val);
                let tip = tr(name).to_string();
                div()
                    .id((*swatch_id, id))
                    .w(px(16.))
                    .h(px(16.))
                    .rounded_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .bg(rgb(swatch_rgb))
                    .when(selected, |d| d.border_2().border_color(rgb(p.text)))
                    .when(!selected, |d| {
                        d.border_1()
                            .border_color(with_alpha(p.text, 0.2))
                            .hover(|s| s.border_color(rgb(p.text)))
                    })
                    .tooltip(move |window, cx| {
                        tooltip_sized(Tooltip::new(tip.clone())).build(window, cx)
                    })
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        if let Some(r) = this.highlight_rules.iter_mut().find(|r| r.id == id)
                            && r.color != color_val
                        {
                            r.color = color_val;
                            this.commit_highlight_change(cx);
                        }
                    }))
                    .when(selected, |d| {
                        d.child(div().w(px(4.)).h(px(4.)).rounded_full().bg(rgb(p.on_accent)))
                    })
            }),
        );

        div()
            .p_2()
            .corner_md()
            .border_1()
            .border_color(rgb(p.border))
            .bg(rgb(p.bg))
            .flex()
            .flex_col()
            .gap_1p5()
            .opacity(if rule.enabled { 1.0 } else { 0.58 })
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .child(
                        checkbox_sized(Checkbox::new(("hi-rule-en", id)))
                            .checked(rule.enabled)
                            .on_change(cx.listener(move |this, checked: &bool, _, cx| {
                                if let Some(r) =
                                    this.highlight_rules.iter_mut().find(|r| r.id == id)
                                {
                                    r.enabled = *checked;
                                    this.commit_highlight_change(cx);
                                }
                            })),
                    )
                    .child(col_picker)
                    .child(op_picker)
                    .child(value_slot)
                    .child(
                        icon_button(("hi-up", id), IconName::ChevronUp, tr("Move up"))
                            .size(ButtonSize::IconSm)
                            .flex_none()
                            .disabled(idx == 0)
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.move_highlight_rule(idx, -1, cx);
                            })),
                    )
                    .child(
                        icon_button(("hi-down", id), IconName::ChevronDown, tr("Move down"))
                            .size(ButtonSize::IconSm)
                            .flex_none()
                            .disabled(idx + 1 >= total)
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.move_highlight_rule(idx, 1, cx);
                            })),
                    )
                    .child(
                        icon_button(("hi-del", id), IconName::X, tr("Delete rule"))
                            .size(ButtonSize::IconSm)
                            .flex_none()
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.remove_highlight_rule(id, cx);
                            })),
                    ),
            )
            .child(
                div()
                    .pl(px(22.))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(scope_toggle)
                    .child(swatches),
            )
    }

    // -------------------------------------------------------------------------
    // Shared Picker & Input Helpers
    // -------------------------------------------------------------------------

    fn nested_picker_popover(
        &self,
        pop_id: (&'static str, u64),
        anchor: Anchor,
        nested_kind: NestedPopover,
        trigger: MantaButton,
        cx: &mut Context<Self>,
        build_content: impl FnOnce(&Self, &mut Context<Self>) -> AnyElement,
    ) -> AnyElement {
        let open = self.nested_popover == Some(nested_kind);
        let weak = cx.entity().downgrade();
        Popover::new(pop_id)
            .anchor(anchor)
            .open(open)
            .on_open_change(move |is_open, _, cx| {
                weak.update(cx, |this, cx| {
                    if *is_open {
                        this.nested_popover = Some(nested_kind);
                    } else if this.nested_popover == Some(nested_kind) {
                        this.nested_popover = None;
                    }
                    cx.notify();
                })
                .ok();
            })
            .trigger(trigger)
            .map(|pop| popover_frame(pop, cx))
            .when(open, |pop| pop.child(build_content(self, cx)))
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn render_column_picker(
        &self,
        rule_kind: RuleKind,
        rule_id: u64,
        current: &str,
        allow_any: bool,
        width: Pixels,
        p: &Palette,
        mono: SharedString,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let nested_kind = match rule_kind {
            RuleKind::Filter => NestedPopover::FilterColumn(rule_id),
            RuleKind::Highlight => NestedPopover::HighlightColumn(rule_id),
        };
        let label = if current.is_empty() {
            if allow_any { tr("Any column") } else { tr("Column…") }
        } else {
            current
        };
        let trigger = MantaButton::new((
            match rule_kind {
                RuleKind::Filter => "fb-col",
                RuleKind::Highlight => "hi-col",
            },
            rule_id,
        ))
        .label(label.to_string())
        .dropdown_caret(true)
        .outline()
        .w(width);

        let columns = self.columns.clone();
        let current_owned = current.to_string();

        self.nested_picker_popover(
            (
                match rule_kind {
                    RuleKind::Filter => "fb-col-pop",
                    RuleKind::Highlight => "hi-col-pop",
                },
                rule_id,
            ),
            Anchor::TopLeft,
            nested_kind,
            trigger,
            cx,
            move |_this, cx| {
                let any_row = allow_any.then(|| {
                    let selected = current_owned.is_empty();
                    picker_option_row(("col-opt-any", rule_id), selected, p)
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.set_rule_column(rule_kind, rule_id, String::new(), cx);
                        }))
                        .child(div().type_role(TypeRole::Body).italic().child(tr("Any column")))
                        .when(selected, |d| {
                            d.child(Icon::new(IconName::Check).size_3().text_color(rgb(p.accent)))
                        })
                });

                let empty_msg = (!allow_any && columns.is_empty()).then(|| {
                    div()
                        .px_2()
                        .py_1p5()
                        .type_role(TypeRole::Secondary)
                        .text_color(rgb(p.muted))
                        .child(tr("No columns loaded"))
                });

                div()
                    .id((
                        match rule_kind {
                            RuleKind::Filter => "fb-col-list",
                            RuleKind::Highlight => "hi-col-list",
                        },
                        rule_id,
                    ))
                    .w(px(230.))
                    .max_h(px(POPOVER_LIST_MAX_HEIGHT))
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .children(any_row)
                    .children(empty_msg)
                    .children(columns.into_iter().enumerate().map(|(ci, col)| {
                        let selected = col.name == current_owned;
                        let chosen = col.name.clone();
                        let col_type = col.data_type.clone();
                        picker_option_row(("col-opt", ci), selected, p)
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.set_rule_column(rule_kind, rule_id, chosen.clone(), cx);
                            }))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap_2()
                                    .child(
                                        div()
                                            .min_w_0()
                                            .truncate()
                                            .font_family(mono.clone())
                                            .type_role(TypeRole::Body)
                                            .child(col.name),
                                    )
                                    .child(
                                        div()
                                            .flex_none()
                                            .type_role(TypeRole::Micro)
                                            .text_color(rgb(p.muted))
                                            .child(col_type),
                                    ),
                            )
                            .when(selected, |d| {
                                d.child(
                                    Icon::new(IconName::Check)
                                        .size_3()
                                        .text_color(rgb(p.accent)),
                                )
                            })
                    }))
                    .into_any_element()
            },
        )
    }

    fn set_rule_column(
        &mut self,
        rule_kind: RuleKind,
        rule_id: u64,
        column: String,
        cx: &mut Context<Self>,
    ) {
        self.nested_popover = None;
        match rule_kind {
            RuleKind::Filter => {
                if let Some(r) = self.draft_rules.iter_mut().find(|r| r.id == rule_id) {
                    r.column = column;
                }
                self.builder_error = None;
                cx.notify();
            }
            RuleKind::Highlight => {
                if let Some(r) = self.highlight_rules.iter_mut().find(|r| r.id == rule_id) {
                    r.column = column;
                }
                self.commit_highlight_change(cx);
            }
        }
    }

    fn render_op_picker(
        &self,
        rule_kind: RuleKind,
        rule_id: u64,
        current: FilterOp,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let nested_kind = match rule_kind {
            RuleKind::Filter => NestedPopover::FilterOp(rule_id),
            RuleKind::Highlight => NestedPopover::HighlightOp(rule_id),
        };
        let trigger = MantaButton::new((
            match rule_kind {
                RuleKind::Filter => "fb-op-btn",
                RuleKind::Highlight => "hi-op-btn",
            },
            rule_id,
        ))
        .label(current.label())
        .dropdown_caret(true)
        .outline()
        .w(px(102.));

        self.nested_picker_popover(
            (
                match rule_kind {
                    RuleKind::Filter => "fb-op-pop",
                    RuleKind::Highlight => "hi-op-pop",
                },
                rule_id,
            ),
            Anchor::TopLeft,
            nested_kind,
            trigger,
            cx,
            |_this, cx| {
                div()
                    .id((
                        match rule_kind {
                            RuleKind::Filter => "fb-op-list",
                            RuleKind::Highlight => "hi-op-list",
                        },
                        rule_id,
                    ))
                    .w(px(145.))
                    .max_h(px(POPOVER_LIST_MAX_HEIGHT))
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .children(FilterOp::ALL.iter().enumerate().map(|(oi, op)| {
                        let op = *op;
                        let selected = op == current;
                        picker_option_row(("op-opt", oi), selected, p)
                            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                match rule_kind {
                                    RuleKind::Filter => {
                                        this.set_filter_rule_op(rule_id, op, window, cx);
                                    }
                                    RuleKind::Highlight => {
                                        this.set_highlight_rule_op(rule_id, op, window, cx);
                                    }
                                }
                            }))
                            .child(div().type_role(TypeRole::Body).child(op.label()))
                            .when(selected, |d| {
                                d.child(
                                    Icon::new(IconName::Check)
                                        .size_3()
                                        .text_color(rgb(p.accent)),
                                )
                            })
                    }))
                    .into_any_element()
            },
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn render_value_inputs(
        &self,
        rule_kind: RuleKind,
        rule_id: u64,
        column_name: &str,
        op: FilterOp,
        inputs: Option<&RuleInputs>,
        p: &Palette,
        mono: SharedString,
        cx: &mut Context<Self>,
    ) -> Div {
        let slot = div().flex_1().min_w_0().flex().items_center().gap_1();
        if op.is_unary() {
            return slot.child(
                div()
                    .px_2()
                    .type_role(TypeRole::Secondary)
                    .text_color(rgb(p.muted))
                    .child("—"),
            );
        }
        let Some(inputs) = inputs else {
            return slot;
        };

        if op.is_range() {
            return slot
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .font_family(mono.clone())
                        .child(Input::new(&inputs.value).manta_input(InputSize::Regular)),
                )
                .child(
                    div()
                        .type_role(TypeRole::Secondary)
                        .text_color(rgb(p.muted))
                        .child(tr("and")),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .font_family(mono)
                        .child(Input::new(&inputs.value_end).manta_input(InputSize::Regular)),
                );
        }

        let suggestions = column_suggestions(&self.columns, column_name, op);
        slot.child(
            div()
                .flex_1()
                .min_w_0()
                .font_family(mono.clone())
                .child(Input::new(&inputs.value).manta_input(InputSize::Regular)),
        )
        .when(!suggestions.is_empty(), |d| {
            let nested_kind = match rule_kind {
                RuleKind::Filter => NestedPopover::FilterSuggestions(rule_id),
                RuleKind::Highlight => NestedPopover::HighlightSuggestions(rule_id),
            };
            let trigger = MantaButton::new((
                match rule_kind {
                    RuleKind::Filter => "fb-sug-btn",
                    RuleKind::Highlight => "hi-sug-btn",
                },
                rule_id,
            ))
            .icon(Icon::new(IconName::ChevronDown))
            .size(ButtonSize::Icon)
            .outline()
            .tooltip(tr("Pick suggested value"));

            let mono_sug = mono.clone();
            d.child(self.nested_picker_popover(
                (
                    match rule_kind {
                        RuleKind::Filter => "fb-sug-pop",
                        RuleKind::Highlight => "hi-sug-pop",
                    },
                    rule_id,
                ),
                Anchor::TopRight,
                nested_kind,
                trigger,
                cx,
                move |_this, cx| {
                    div()
                        .id((
                            match rule_kind {
                                RuleKind::Filter => "fb-sug-list",
                                RuleKind::Highlight => "hi-sug-list",
                            },
                            rule_id,
                        ))
                        .w(px(170.))
                        .max_h(px(POPOVER_LIST_MAX_HEIGHT))
                        .overflow_y_scroll()
                        .flex()
                        .flex_col()
                        .children(suggestions.into_iter().enumerate().map(|(si, val)| {
                            let chosen = val.clone();
                            picker_option_row(("sug-opt", si), false, p)
                                .on_click(cx.listener(
                                    move |this, _: &ClickEvent, window, cx| match rule_kind {
                                        RuleKind::Filter => {
                                            this.set_filter_rule_value(
                                                rule_id,
                                                chosen.clone(),
                                                window,
                                                cx,
                                            );
                                        }
                                        RuleKind::Highlight => {
                                            this.set_highlight_rule_value(
                                                rule_id,
                                                chosen.clone(),
                                                window,
                                                cx,
                                            );
                                        }
                                    },
                                ))
                                .child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .font_family(mono_sug.clone())
                                        .type_role(TypeRole::Body)
                                        .child(val),
                                )
                        }))
                        .into_any_element()
                },
            ))
        })
    }

    fn popover_body_container(&self, cx: &mut Context<Self>) -> Div {
        div()
            .track_focus(&self.popover_focus)
            .flex()
            .flex_col()
            .on_action(cx.listener(|this, _: &Escape, window, cx| {
                this.escape_popover(window, cx);
            }))
            .on_action(cx.listener(|this, _: &CloseOverlay, window, cx| {
                this.escape_popover(window, cx);
            }))
    }

    fn render_inline_save_row(
        &self,
        id_prefix: &'static str,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        div()
            .pt_1()
            .flex()
            .flex_col()
            .gap_1()
            .on_action(cx.listener(|this, _: &Escape, window, cx| {
                this.cancel_save(window, cx);
            }))
            .on_action(cx.listener(|this, _: &CloseOverlay, window, cx| {
                this.cancel_save(window, cx);
            }))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .child(
                        div().flex_1().min_w_0().child(
                            Input::new(&self.save_name_input).manta_input(InputSize::Regular),
                        ),
                    )
                    .child(
                        primary_button((id_prefix, 1usize), tr("Save"), None)
                            .flex_none()
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.commit_save(cx);
                            })),
                    )
                    .child(
                        ghost_button((id_prefix, 2usize), tr("Cancel"), None)
                            .flex_none()
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.cancel_save(window, cx);
                            })),
                    ),
            )
            .when_some(self.save_error.clone(), |d, err| {
                d.child(
                    div()
                        .type_role(TypeRole::Secondary)
                        .text_color(rgb(p.danger))
                        .child(err),
                )
            })
    }
}

impl Render for FilterBar {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette(cx);
        let mono = mono_font(cx);

        let left = match self.mode {
            FilterMode::Visual => self.render_visual_left(&p, mono.clone(), cx),
            FilterMode::RawSql => self.render_raw_sql_left(&p, mono.clone(), cx),
        };
        let right = self.render_pinned_right(&p, mono, cx);

        // `w_full`: as a cached view the bar is laid out as a root, which would otherwise
        // shrink to its content.
        div()
            .w_full()
            .flex()
            .flex_none()
            .flex_col()
            .border_b_1()
            .border_color(rgb(p.border))
            .child(
                div()
                    .h(ui_rem(SUB_STRIP_HEIGHT))
                    .px_3()
                    .bg(rgb(p.sidebar2))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(left)
                    .child(right),
            )
            .when_some(self.filter_error.clone(), |d, err| {
                d.child(error_line(&p, trf!("Filter rejected: {err}", err = err)))
            })
            .when_some(self.page_error.clone(), |d, err| {
                d.child(error_line(&p, err))
            })
    }
}

#[allow(clippy::too_many_arguments)]
fn render_filter_chip(
    chip_id: (&'static str, u64),
    remove_id: (&'static str, u64),
    label: String,
    tooltip: String,
    tint_color: u32,
    p: &Palette,
    mono: SharedString,
    on_open: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    on_remove: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    div()
        .id(chip_id)
        .flex_none()
        .h(ui_rem(22.))
        .pl_2()
        .pr_1()
        .rounded_full()
        .bg(with_alpha(tint_color, 0.14))
        .border_1()
        .border_color(with_alpha(tint_color, 0.35))
        .flex()
        .items_center()
        .gap_1()
        .type_role(TypeRole::Body)
        .font_family(mono)
        .text_color(rgb(p.text))
        .cursor_pointer()
        .hover(move |s| s.bg(with_alpha(tint_color, 0.22)))
        .tooltip(move |window, cx| tooltip_sized(Tooltip::new(tooltip.clone())).build(window, cx))
        .on_click(on_open)
        .child(label)
        .child(
            div()
                .id(remove_id)
                .w(px(14.))
                .h(px(14.))
                .rounded_full()
                .flex()
                .items_center()
                .justify_center()
                .text_color(rgb(p.muted))
                .hover(|s| s.bg(rgb(p.hover)).text_color(rgb(p.text)))
                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                    cx.stop_propagation();
                })
                .on_click(on_remove)
                .child(Icon::new(IconName::Close).size(px(10.))),
        )
}

fn picker_option_row(
    id: impl Into<ElementId>,
    selected: bool,
    p: &Palette,
) -> Stateful<Div> {
    div()
        .id(id.into())
        .flex()
        .items_center()
        .justify_between()
        .gap_2()
        .px_2()
        .py_1()
        .corner_sm()
        .cursor_pointer()
        .when(selected, |d| d.bg(rgb(p.selected)))
        .hover(|s| s.bg(rgb(p.hover)))
}

fn error_line(p: &Palette, text: impl Into<SharedString>) -> Div {
    div()
        .px_3()
        .py_1()
        .type_role(TypeRole::Secondary)
        .text_color(rgb(p.danger))
        .child(text.into())
}

fn value_placeholder(op: FilterOp) -> &'static str {
    match op {
        FilterOp::In | FilterOp::NotIn => "a, b, c",
        FilterOp::Between => tr("start"),
        FilterOp::Regex => tr("regex pattern"),
        _ => tr("value"),
    }
}

fn column_suggestions(columns: &[ColumnInfo], col_name: &str, op: FilterOp) -> Vec<String> {
    if !matches!(op, FilterOp::Eq | FilterOp::Neq) {
        return Vec::new();
    }
    let Some(col) = columns.iter().find(|c| c.name == col_name) else {
        return Vec::new();
    };
    match classify_column(col, &Value::Null) {
        RichKind::Bool => vec!["true".to_string(), "false".to_string()],
        RichKind::Enum | RichKind::Set => col.enum_values.clone(),
        _ => Vec::new(),
    }
}

fn saved_filter_summary(body: &SavedFilterBody) -> (&'static str, String) {
    match body {
        SavedFilterBody::RawSql { sql } => ("SQL", sql.trim().to_string()),
        SavedFilterBody::Visual { rules } => {
            let mut parts = Vec::new();
            for (i, r) in rules.iter().filter(|r| r.enabled).enumerate() {
                if i > 0 {
                    parts.push(match r.combinator {
                        FilterCombinator::And => "AND".to_string(),
                        FilterCombinator::Or => "OR".to_string(),
                    });
                }
                parts.push(rule_chip_label(r));
            }
            let summary = if parts.is_empty() {
                tr("No active conditions").to_string()
            } else {
                parts.join(" ")
            };
            (tr("Visual"), summary)
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn resolve_saveable_body(
    saving_from_builder: bool,
    mode: FilterMode,
    engine: EngineKind,
    access: AccessMode,
    object: &str,
    columns: &[ColumnInfo],
    applied_rules: &[FilterRule],
    draft_rules: &[FilterRule],
    active_raw_sql: Option<&str>,
    raw_sql_input: &str,
) -> Result<SavedFilterBody, String> {
    let validate_visual = |rules: &[FilterRule]| -> Result<SavedFilterBody, String> {
        let compiled = compile_filter_sql(engine, columns, rules)?;
        let checked = match compiled {
            Some(sql) => check_filter(engine, access, object, &sql)?,
            None => None,
        };
        if checked.is_none() {
            return Err(tr("Enable at least one filter rule before saving").into());
        }
        Ok(SavedFilterBody::Visual {
            rules: rules.to_vec(),
        })
    };

    if saving_from_builder {
        return validate_visual(draft_rules);
    }

    match mode {
        FilterMode::RawSql => {
            let trimmed = raw_sql_input.trim();
            if trimmed.is_empty() {
                return Err(tr("Enter a WHERE filter before saving").into());
            }
            let checked = check_filter(engine, access, object, trimmed)?
                .ok_or_else(|| tr("Enter a WHERE filter before saving").to_string())?;
            Ok(SavedFilterBody::RawSql { sql: checked })
        }
        FilterMode::Visual => {
            if applied_rules.iter().any(|r| r.enabled) {
                validate_visual(applied_rules)
            } else if let Some(raw) = active_raw_sql.map(str::trim).filter(|s| !s.is_empty()) {
                let checked = check_filter(engine, access, object, raw)?
                    .ok_or_else(|| tr("Apply or add a filter rule before saving").to_string())?;
                Ok(SavedFilterBody::RawSql { sql: checked })
            } else if draft_rules.iter().any(|r| r.enabled) {
                validate_visual(draft_rules)
            } else {
                Err(tr("Apply or add a filter rule before saving").into())
            }
        }
    }
}

fn sql_chip_summary(sql: &str) -> String {
    const MAX_LEN: usize = 36;
    let trimmed = sql.trim();
    if trimmed.chars().count() <= MAX_LEN {
        trimmed.to_string()
    } else {
        let mut out: String = trimmed.chars().take(MAX_LEN - 1).collect();
        out.push('…');
        out
    }
}

#[cfg(test)]
mod tests {
    use manta_app::grid_filter::{FilterCombinator, FilterOp, FilterRule};
    use manta_app::table_prefs::SavedFilterBody;
    use manta_core::connection::{AccessMode, EngineKind};
    use manta_core::driver::ColumnInfo;

    use super::{
        FilterMode, column_suggestions, resolve_saveable_body, saved_filter_summary,
        sql_chip_summary,
    };

    fn col(name: &str, data_type: &str, enum_values: Vec<&str>) -> ColumnInfo {
        ColumnInfo {
            name: name.into(),
            data_type: data_type.into(),
            nullable: true,
            is_primary_key: false,
            default_value: None,
            is_auto_generated: false,
            origin: None,
            is_generated: false,
            on_update_expr: None,
            enum_values: enum_values.into_iter().map(String::from).collect(),
        }
    }

    #[test]
    fn column_suggestions_handle_bool_enum_and_text() {
        let cols = vec![
            col("active", "boolean", vec![]),
            col("status", "status_enum", vec!["open", "paid", "failed"]),
            col("note", "text", vec![]),
        ];

        assert_eq!(
            column_suggestions(&cols, "active", FilterOp::Eq),
            vec!["true", "false"]
        );
        assert_eq!(
            column_suggestions(&cols, "status", FilterOp::Neq),
            vec!["open", "paid", "failed"]
        );
        assert!(column_suggestions(&cols, "status", FilterOp::Contains).is_empty());
        assert!(column_suggestions(&cols, "note", FilterOp::Eq).is_empty());
    }

    #[test]
    fn saved_filter_summary_and_sql_chip_truncation() {
        let raw = SavedFilterBody::RawSql {
            sql: "  amount > 100  ".into(),
        };
        assert_eq!(saved_filter_summary(&raw), ("SQL", "amount > 100".into()));

        let visual = SavedFilterBody::Visual {
            rules: vec![
                FilterRule {
                    id: 1,
                    enabled: true,
                    combinator: FilterCombinator::And,
                    column: "status".into(),
                    op: FilterOp::Neq,
                    value: "refunded".into(),
                    value_end: String::new(),
                },
                FilterRule {
                    id: 2,
                    enabled: false,
                    combinator: FilterCombinator::Or,
                    column: "ignored".into(),
                    op: FilterOp::IsNull,
                    value: String::new(),
                    value_end: String::new(),
                },
                FilterRule {
                    id: 3,
                    enabled: true,
                    combinator: FilterCombinator::Or,
                    column: "amount".into(),
                    op: FilterOp::Gte,
                    value: "500".into(),
                    value_end: String::new(),
                },
            ],
        };
        assert_eq!(
            saved_filter_summary(&visual),
            ("Visual", "status != refunded OR amount >= 500".into())
        );

        assert_eq!(sql_chip_summary("id = 1"), "id = 1");
        let long = "a".repeat(50);
        let summary = sql_chip_summary(&long);
        assert_eq!(summary.chars().count(), 36);
        assert!(summary.ends_with('…'));
    }

    #[test]
    fn saveable_body_prefers_active_raw_sql_over_stale_draft_rules() {
        let cols = vec![col("status", "text", vec![]), col("id", "integer", vec![])];
        let stale_draft = vec![FilterRule {
            id: 1,
            enabled: true,
            combinator: FilterCombinator::And,
            column: "status".into(),
            op: FilterOp::Eq,
            value: "stale".into(),
            value_end: String::new(),
        }];

        // When an active Raw SQL filter is applied and user switched back to Visual mode,
        // saving from `[★ Saved ▾]` must capture the active SQL filter rather than stale drafts.
        let body = resolve_saveable_body(
            false,
            FilterMode::Visual,
            EngineKind::Postgres,
            AccessMode::ReadOnly,
            "orders",
            &cols,
            &[],
            &stale_draft,
            Some("id = 42"),
            "",
        )
        .expect("should save active raw SQL");
        assert_eq!(
            body,
            SavedFilterBody::RawSql {
                sql: "id = 42".into()
            }
        );

        // When saving from inside Filter Builder (`saving_from_builder = true`), draft_rules
        // are explicitly what the user is editing.
        let builder_body = resolve_saveable_body(
            true,
            FilterMode::Visual,
            EngineKind::Postgres,
            AccessMode::ReadOnly,
            "orders",
            &cols,
            &[],
            &stale_draft,
            Some("id = 42"),
            "",
        )
        .expect("builder save should save draft rules");
        assert_eq!(
            builder_body,
            SavedFilterBody::Visual {
                rules: stale_draft.clone()
            }
        );

        // When neither applied_rules nor active_raw_sql is set, unapplied draft_rules
        // still validate through compile_filter_sql + check_filter.
        let invalid_draft = vec![FilterRule {
            id: 2,
            enabled: true,
            combinator: FilterCombinator::And,
            column: "id".into(),
            op: FilterOp::Eq,
            value: "not-a-number".into(),
            value_end: String::new(),
        }];
        assert!(
            resolve_saveable_body(
                false,
                FilterMode::Visual,
                EngineKind::Postgres,
                AccessMode::ReadOnly,
                "orders",
                &cols,
                &[],
                &invalid_draft,
                None,
                "",
            )
            .is_err()
        );
    }
}
