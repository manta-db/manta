//! The rows of the value editor: the elements of a collection, and the tree of a JSON document.

use manta_app::i18n::tr;
use std::ops::Range;
use std::time::Instant;

use gpui_kit::assets::IconName;
use gpui_kit::component::scroll::Scrollbar;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use manta_app::keyvalue::json_tree::JsonKind;
use manta_app::keyvalue::staged::KvElement;
use manta_app::keyvalue::value::{RowState, RowValue, cell_text, next_row};
use manta_app::ui::button::ButtonSize;
use manta_app::ui::chrome::ui_rem;
use manta_app::ui::components::icon_button;
use manta_app::ui::theme_runtime::{
    current_ui_prefs, mono_font, mono_font_size, palette, ui_scale_factor, with_alpha,
};
use manta_app::ui::tokens::{GridMetrics, Palette};
use manta_core::keyvalue::{KvBytes, KvType};

use crate::views::data_grid::{RowTone, body_row_with_metrics, header_row_with_metrics};
use crate::views::keyvalue_editor::{KeyValueEditor, Target};
use crate::views::keyvalue_list::focus_ring;

/// Widths at 100% UI scale.
const TTL_WIDTH: f32 = 64.0;
const SCORE_WIDTH: f32 = 120.0;
const INDEX_WIDTH: f32 = 72.0;
const ID_WIDTH: f32 = 180.0;
const ACTION_WIDTH: f32 = 34.0;
const INDENT: f32 = 14.0;
/// Deeper levels are not indented further, so that they stay visible.
const MAX_INDENTS: usize = 24;
/// What a tree row shows of a long value.
const MAX_LEAF_CHARS: usize = 400;

fn metrics(cx: &App) -> GridMetrics {
    current_ui_prefs(cx)
        .grid_density
        .metrics(mono_font_size(cx), ui_scale_factor(cx))
}

/// The fields of a stream entry on one line.
fn fields_text(fields: &[(KvBytes, KvBytes)]) -> String {
    let field =
        |(name, value): &(KvBytes, KvBytes)| format!("{}: {}", cell_text(name), cell_text(value));
    let mut text = fields.iter().take(8).map(field).collect::<Vec<_>>();
    text.extend((fields.len() > 8).then(|| "…".into()));
    text.join(", ")
}

impl KeyValueEditor {
    fn on_grid_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if !self.grid_focus.is_focused(window) || event.keystroke.modifiers.modified() {
            return;
        }
        let is_tree = self.tree.is_some();
        let count = match is_tree {
            true => self.nodes.len(),
            false => self.value.row_count(),
        };
        let now = (0..count).find(|ix| self.target.is_some() && self.target_at(*ix) == self.target);
        let next = match event.keystroke.key.as_str() {
            key @ ("up" | "down") => next_row(now, key == "down", count, |ix| {
                self.target_at(*ix).is_some()
            }),
            "left" | "right" | "enter" if is_tree => {
                if let Some(Target::Node(id)) = self.target {
                    self.toggle_node(id, cx);
                }
                None
            }
            "delete" | "backspace" if self.edit_block().is_none() => {
                match self.target.clone() {
                    Some(Target::Row(element)) => self.delete_row(&element, cx),
                    Some(Target::Node(id)) if self.node(id) != Some(0) => self.delete_node(id, cx),
                    _ => {}
                }
                None
            }
            _ => return,
        };
        cx.stop_propagation();
        if let Some(ix) = next
            && let Some(target) = self.target_at(ix)
            && self.open(Some(target), cx)
        {
            self.scroll.scroll_to_item(ix, ScrollStrategy::Nearest);
        }
    }

    /// What a click on row `ix` opens. `None` for a new item or entry, which can only be undone.
    fn target_at(&self, ix: usize) -> Option<Target> {
        match &self.tree {
            Some(Ok(tree)) => Some(Target::Node(tree.nodes()[*self.nodes.get(ix)?].id)),
            Some(Err(_)) => None,
            None => self.value.row(ix)?.element.cloned().map(Target::Row),
        }
    }

    fn click_row(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.grid_focus.focus(window, cx);
        if let Some(target) = self.target_at(ix) {
            self.open(Some(target), cx);
        }
    }

    /// The scrolling part with its keyboard focus.
    fn rows_frame(&self, rows: UniformList, window: &Window, cx: &mut Context<Self>) -> Div {
        let ring = self.target.is_none()
            && self.grid_focus.is_focused(window)
            && window.last_input_was_keyboard();
        let p = palette(cx);
        div().flex_1().min_h_0().child(
            div()
                .id("kv-grid")
                .size_full()
                .relative()
                .overflow_hidden()
                .track_focus(&self.grid_focus)
                .on_key_down(cx.listener(Self::on_grid_key))
                .font_family(mono_font(cx))
                .text_size(px(metrics(cx).mono_px))
                .text_color(rgb(p.text))
                .child(rows.size_full().track_scroll(&self.scroll))
                .child(
                    div()
                        .absolute()
                        .top_0()
                        .right_0()
                        .bottom_0()
                        .w(Scrollbar::width())
                        .child(Scrollbar::vertical(&self.scroll).viewport_from_layout()),
                )
                .when(ring, |d| d.child(focus_ring(&p))),
        )
    }

    pub(super) fn render_grid(
        &self,
        kv_type: &KvType,
        p: &Palette,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let m = metrics(cx);
        let titles = match kv_type {
            KvType::Hash => (tr("Field"), Some(tr("Value"))),
            KvType::List => (tr("Index"), Some(tr("Value"))),
            KvType::ZSet => (tr("Member"), Some(tr("Score"))),
            KvType::Stream => ("ID", Some(tr("Fields"))),
            KvType::Set | KvType::String | KvType::Json | KvType::Other(_) => (tr("Member"), None),
        };
        let ttl = self.field_ttl && *kv_type == KvType::Hash;
        let cells = lanes(kv_type, m, p).map(|lane| lane.text_color(rgb(p.muted)));
        let [name, value] = cells;
        let header = header_row_with_metrics(
            p,
            m,
            [
                Some(name.child(titles.0)),
                titles.1.map(|title| value.child(title)),
                ttl.then(|| ttl_lane(m, p).text_color(rgb(p.muted)).child("TTL")),
                Some(div().flex_none().w(ui_rem(ACTION_WIDTH))),
            ]
            .into_iter()
            .flatten(),
        )
        .font_family(mono_font(cx))
        .text_size(px(m.mono_px));
        let row_type = kv_type.clone();
        let rows = uniform_list(
            "kv-value-rows",
            self.value.row_count(),
            cx.processor(move |this, range: Range<usize>, _, cx| {
                let p = palette(cx);
                range
                    .map(|ix| this.render_value_row(ix, &row_type, ttl, m, &p, cx))
                    .collect()
            }),
        );
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .child(header)
            .child(self.rows_frame(rows, window, cx))
    }

    fn render_value_row(
        &mut self,
        ix: usize,
        kv_type: &KvType,
        ttl: bool,
        m: GridMetrics,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(row) = self.value.row(ix) else {
            return div().into_any_element();
        };
        let name = match row.element {
            Some(KvElement::Field(name) | KvElement::Member(name)) => cell_text(name),
            Some(KvElement::Index(index)) => index.to_string(),
            Some(KvElement::EntryId(id)) => id.clone(),
            Some(KvElement::Whole) | None => tr("new").into(),
        };
        let value = match row.value {
            RowValue::Nothing => None,
            RowValue::Bytes(value) => Some(cell_text(value)),
            RowValue::Score(score) => Some(score.to_string()),
            RowValue::Fields(fields) => Some(fields_text(fields)),
        };
        let (state, element) = (row.state, row.element.cloned());
        let time_left = ttl.then(|| row.ttl_at(Instant::now()));
        let time_left = time_left.map(|left| match left {
            Some(left) => self.ttl_text(left, cx),
            None => "?".into(),
        });
        let open = element
            .as_ref()
            .is_some_and(|element| self.target == Some(Target::Row(element.clone())));
        let tone = match state {
            RowState::Deleted => RowTone::Deleted,
            RowState::Added => RowTone::Draft,
            RowState::Changed | RowState::Unchanged if open => RowTone::Selected,
            RowState::Changed | RowState::Unchanged => RowTone::Normal,
        };
        let can_delete = state != RowState::Deleted && self.edit_block().is_none();
        let [name_lane, value_lane] = lanes(kv_type, m, p);
        let text = |text: String| div().min_w_0().truncate().child(text);
        body_row_with_metrics(p, ix, tone, m)
            .id(("kv-value-row", ix))
            .w_full()
            .cursor_pointer()
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                this.click_row(ix, window, cx);
            }))
            .child(name_lane.child(text(name)))
            .children(value.map(|value| {
                value_lane
                    .when(state == RowState::Changed, |d| {
                        d.bg(with_alpha(p.staged, p.staged_bg_alpha))
                            .text_color(rgb(p.staged_text))
                    })
                    .child(text(value))
            }))
            .children(time_left.map(|left| ttl_lane(m, p).text_color(rgb(p.muted)).child(left)))
            .child(quiet_actions().w(ui_rem(ACTION_WIDTH)).h_full().children(
                element.filter(|_| can_delete).map(|element| {
                    icon_button(("kv-row-delete", ix), IconName::Trash, tr("Delete"))
                        .size(ButtonSize::IconSm)
                        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                            cx.stop_propagation();
                            this.grid_focus.focus(window, cx);
                            this.delete_row(&element, cx);
                        }))
                }),
            ))
            // The colour of its state hides that it is the open one.
            .when(open && tone != RowTone::Selected, |d| {
                d.child(
                    div()
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .left_0()
                        .w(px(2.))
                        .bg(rgb(p.accent)),
                )
            })
            .into_any_element()
    }

    pub(super) fn render_tree(&self, p: &Palette, window: &Window, cx: &mut Context<Self>) -> Div {
        let m = metrics(cx);
        let rows = uniform_list(
            "kv-json-rows",
            self.nodes.len(),
            cx.processor(move |this, range: Range<usize>, _, cx| {
                let p = palette(cx);
                range.map(|row| this.render_node(row, m, &p, cx)).collect()
            }),
        );
        self.rows_frame(rows, window, cx).bg(rgb(p.panel))
    }

    fn render_node(
        &self,
        row: usize,
        m: GridMetrics,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (Some(ix), Some(Ok(tree))) = (self.nodes.get(row).copied(), &self.tree) else {
            return div().into_any_element();
        };
        let node = &tree.nodes()[ix];
        let id = node.id;
        let open = self.target == Some(Target::Node(id));
        let editable = self.edit_block().is_none();
        let color = match node.kind {
            JsonKind::Object | JsonKind::Array | JsonKind::Null => p.muted,
            JsonKind::String => p.success,
            JsonKind::Number => p.accent,
            JsonKind::Bool => p.warning,
        };
        let value = match node.kind {
            JsonKind::Object => format!("{{{}}}", node.children),
            JsonKind::Array => format!("[{}]", node.children),
            JsonKind::String | JsonKind::Number | JsonKind::Bool | JsonKind::Null => {
                let source = tree.source(ix);
                match source.char_indices().nth(MAX_LEAF_CHARS) {
                    Some((end, _)) => format!("{}…", &source[..end]),
                    None => source.into(),
                }
            }
        };
        let label = match ix {
            0 => tr("Document").into(),
            _ => cell_text(&KvBytes(node.label.clone().into())),
        };
        let chevron = node.is_container().then(|| {
            let (icon, tip) = match self.closed.contains(&id) {
                true => (IconName::ChevronRight, tr("Open")),
                false => (IconName::ChevronDown, tr("Close")),
            };
            icon_button(("kv-node-toggle", row), icon, tip)
                .size(ButtonSize::IconSm)
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    cx.stop_propagation();
                    this.toggle_node(id, cx);
                }))
        });
        div()
            .id(("kv-node", row))
            .group("grid-row")
            .h(px(m.row_height))
            .w_full()
            .pl(ui_rem(8. + INDENT * node.depth.min(MAX_INDENTS) as f32))
            .pr(Scrollbar::width())
            .flex()
            .items_center()
            .gap_1p5()
            .cursor_pointer()
            .when(open, |d| d.bg(rgb(p.selected)))
            .when(!open, |d| d.hover(|s| s.bg(rgb(p.hover))))
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                this.click_row(row, window, cx);
            }))
            .child(div().flex_none().w(ui_rem(22.)).children(chevron))
            .child(
                div()
                    .flex_none()
                    .max_w(relative(0.5))
                    .truncate()
                    .child(label),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_color(rgb(color))
                    .child(value),
            )
            .child(
                quiet_actions()
                    .when(editable && node.is_container(), |d| {
                        d.child(
                            icon_button(("kv-node-add", row), IconName::Plus, tr("Add a value"))
                                .size(ButtonSize::IconSm)
                                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                    cx.stop_propagation();
                                    this.add_to_node(id, window, cx);
                                })),
                        )
                    })
                    .when(editable && ix > 0, |d| {
                        d.child(
                            icon_button(("kv-node-delete", row), IconName::Trash, tr("Delete"))
                                .size(ButtonSize::IconSm)
                                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                    cx.stop_propagation();
                                    this.grid_focus.focus(window, cx);
                                    this.delete_node(id, cx);
                                })),
                        )
                    }),
            )
            .into_any_element()
    }
}

/// The buttons of a row, which stand back until the pointer is on the row.
fn quiet_actions() -> Div {
    div()
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .gap_1()
        .opacity(0.4)
        .group_hover("grid-row", |s| s.opacity(1.))
}

fn lane(m: GridMetrics, p: &Palette) -> Div {
    div()
        .flex()
        .items_center()
        .min_w_0()
        .h_full()
        .px(px(m.cell_px))
        .border_r_1()
        .border_color(rgb(p.grid_line))
}

/// The empty cells for the name and the value of a row.
fn lanes(kv_type: &KvType, m: GridMetrics, p: &Palette) -> [Div; 2] {
    let fixed = |width: f32| lane(m, p).flex_none().w(ui_rem(width));
    match kv_type {
        KvType::List => [fixed(INDEX_WIDTH), lane(m, p).flex_1()],
        KvType::Stream => [fixed(ID_WIDTH), lane(m, p).flex_1()],
        KvType::ZSet => [lane(m, p).flex_1(), fixed(SCORE_WIDTH)],
        KvType::Hash => [
            lane(m, p).flex_none().w(relative(0.35)),
            lane(m, p).flex_1(),
        ],
        KvType::Set | KvType::String | KvType::Json | KvType::Other(_) => {
            [lane(m, p).flex_1(), lane(m, p).flex_1()]
        }
    }
}

fn ttl_lane(m: GridMetrics, p: &Palette) -> Div {
    lane(m, p).flex_none().w(ui_rem(TTL_WIDTH)).justify_end()
}
