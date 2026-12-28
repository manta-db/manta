//! The left side of the key browser: the loaded keys as a tree or a flat list, and how far the
//! scan came.

use manta_app::i18n::tr;
use manta_app::trf;
use std::ops::Range;
use std::time::Instant;

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::component::scroll::Scrollbar;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use manta_app::db_tree::NavKey;
use manta_app::grid::thousands;
use manta_app::keyvalue::keys::{KeyRow, KeyTtl, MAX_LOADED_KEYS, RowId, RowNav};
use manta_app::keyvalue::type_name;
use manta_app::ui::button::ButtonSize;
use manta_app::ui::chrome::{
    CornerExt as _, TypeStyleExt as _, empty_state, pane_footer_frame, ui_rem,
};
use manta_app::ui::components::{error_state, ghost_button, tooltip_sized};
use manta_app::ui::menu::ContextMenuExt as _;
use manta_app::ui::theme_runtime::{
    current_ui_prefs, mono_font, mono_font_size, palette, ui_scale_factor, with_alpha,
};
use manta_app::ui::tokens::{GridMetrics, Palette, TypeRole};
use manta_core::keyvalue::KvType;

use crate::views::keyvalue_delete::folder_menu;
use crate::views::keyvalue_dialogs::key_menu;
use crate::views::keyvalue_view::KeyValueView;

const LOAD_MORE_KEYS: usize = 5_000;
/// Widths at 100% UI scale.
const INDENT: f32 = 14.0;
const CHEVRON_WIDTH: f32 = 12.0;
const TYPE_WIDTH: f32 = 58.0;
const TTL_WIDTH: f32 = 54.0;

/// The type of a key, in the colours of the Document tab's types.
pub(super) fn type_badge(kv_type: &KvType, p: &Palette) -> Div {
    let color = match kv_type {
        KvType::String => p.success,
        KvType::Hash
        | KvType::List
        | KvType::Set
        | KvType::ZSet
        | KvType::Stream
        | KvType::Json => p.text,
        KvType::Other(_) => p.muted,
    };
    div()
        .min_w_0()
        .truncate()
        .px_1p5()
        .py(px(1.))
        .corner_sm()
        .bg(with_alpha(color, 0.14))
        .type_role(TypeRole::Micro)
        .text_color(rgb(color))
        .child(type_name(kv_type).to_string())
}

impl KeyValueView {
    /// Takes the rows again after the list changed. Rows that came in above the first visible one
    /// do not move what the user looks at.
    pub(super) fn update_rows(&mut self) {
        let handle = self.scroll.0.borrow().base_handle.clone();
        let mut offset = handle.offset();
        let top = (-offset.y / self.row_height.max(px(1.))) as usize;
        let first = (top > 0)
            .then(|| self.rows.get(top).map(KeyRow::id))
            .flatten();
        self.rows = self.scan.list.rows(self.tree);
        let place = |id: &RowId| self.rows.iter().position(|row| row.is(id));
        self.cursor_ix = self.cursor.as_ref().and_then(place);
        if let Some(now) = first.as_ref().and_then(place) {
            offset.y -= self.row_height * (now as f32 - top as f32);
            handle.set_offset(offset);
        }
    }

    pub(super) fn scroll_to_top(&mut self) {
        let handle = self.scroll.0.borrow().base_handle.clone();
        handle.set_offset(point(px(0.), px(0.)));
    }

    pub(super) fn set_tree(&mut self, tree: bool, cx: &mut Context<Self>) {
        self.tree = tree;
        self.scroll_to_top();
        self.update_rows();
        if let Some(ix) = self.cursor_ix {
            self.scroll.scroll_to_item(ix, ScrollStrategy::Center);
        }
        cx.notify();
    }

    fn toggle_folder(&mut self, path: &str, cx: &mut Context<Self>) {
        self.scan.list.toggle(path);
        self.update_rows();
        cx.notify();
    }

    /// Puts the cursor on row `ix`. A key is also selected; a folder leaves the selected key.
    fn go_to_row(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.rows.get(ix).map(KeyRow::id) else {
            return;
        };
        self.cursor_ix = Some(ix);
        self.cursor = Some(id.clone());
        self.scroll.scroll_to_item(ix, ScrollStrategy::Nearest);
        cx.notify();
        if let RowId::Key(key) = id {
            self.select_key(key, window, cx);
        }
    }

    fn click_row(&mut self, id: &RowId, window: &mut Window, cx: &mut Context<Self>) {
        self.list_focus.focus(window, cx);
        let Some(ix) = self.rows.iter().position(|row| row.is(id)) else {
            return;
        };
        self.go_to_row(ix, window, cx);
        if let RowId::Folder(path) = id {
            self.toggle_folder(path, cx);
        }
    }

    fn on_list_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if !self.list_focus.is_focused(window) || event.keystroke.modifiers.modified() {
            return;
        }
        let key = match event.keystroke.key.as_str() {
            "up" => NavKey::Up,
            "down" => NavKey::Down,
            "left" => NavKey::Left,
            "right" => NavKey::Right,
            "enter" => {
                if let (Some(_), Some(RowId::Folder(path))) = (self.cursor_ix, self.cursor.clone())
                {
                    self.toggle_folder(&path, cx);
                }
                cx.stop_propagation();
                return;
            }
            _ => return,
        };
        cx.stop_propagation();
        match self
            .scan
            .list
            .navigate(&self.rows, self.cursor.as_ref(), key)
        {
            RowNav::Select(ix) => self.go_to_row(ix, window, cx),
            RowNav::Toggle(path) => self.toggle_folder(&path, cx),
            RowNav::Stay => {}
        }
    }

    pub(super) fn render_list(
        &mut self,
        p: &Palette,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let status = self.scan.list.status();
        let scanning = self.scan.running();
        let metrics = current_ui_prefs(cx)
            .grid_density
            .metrics(mono_font_size(cx), ui_scale_factor(cx));
        self.row_height = px(metrics.row_height);
        let retry = |cx: &mut Context<Self>, error: String| {
            let retry = cx.listener(|this, _: &ClickEvent, _, cx| this.retry(cx));
            error_state(error, "kv-retry", retry, cx)
        };

        let body = if !self.rows.is_empty() {
            self.render_rows(metrics, cx).into_any_element()
        } else if let Some(error) = self.scan.error.clone() {
            retry(cx, error).into_any_element()
        } else if scanning {
            div().into_any_element()
        } else {
            let text = if !status.complete {
                match status.examined {
                    0 => tr("No keys loaded").into(),
                    _ => tr("No matching keys so far").into(),
                }
            } else if self.scan.pattern == "*" && self.scan.type_filter.is_none() {
                trf!("{database} has no keys", database = self.key.database)
            } else {
                tr("No matching keys").into()
            };
            empty_state(p, text).into_any_element()
        };
        // Without a cursor row, the whole list shows that Tab reached it.
        let ring = self.cursor_ix.is_none()
            && self.list_focus.is_focused(window)
            && window.last_input_was_keyboard();
        let strip = || div().flex_none().border_t_1().border_color(rgb(p.border));
        let note = |text: String| {
            strip()
                .px_3()
                .py_1p5()
                .type_role(TypeRole::Secondary)
                .text_color(rgb(p.text))
                .child(text)
        };
        div()
            .size_full()
            .min_w_0()
            .flex()
            .flex_col()
            .child(
                div()
                    .id("kv-list")
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .overflow_hidden()
                    .track_focus(&self.list_focus)
                    .on_key_down(cx.listener(Self::on_list_key))
                    .child(body)
                    .when(ring, |d| d.child(focus_ring(p))),
            )
            .when_some(
                self.scan.error.clone().filter(|_| !self.rows.is_empty()),
                |d, error| d.child(strip().child(retry(cx, error))),
            )
            .children(self.scan.notice().map(|notice| note(notice.into())))
            .when(status.at_cap && !status.complete, |d| {
                d.child(note(trf!("Showing the first {count} keys. Use a narrower pattern.", count = thousands(MAX_LOADED_KEYS as u64))))
            })
            .child(
                pane_footer_frame(p)
                    .justify_between()
                    .child(div().min_w_0().truncate().child(status.footer()))
                    .when(scanning || status.next_target(usize::MAX).is_some(), |d| {
                        let label = if scanning { tr("Loading…") } else { tr("Load more") };
                        d.child(
                            ghost_button("kv-load-more", label, None)
                                .size(ButtonSize::Compact)
                                .loading(scanning)
                                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                    this.load_more(LOAD_MORE_KEYS, cx);
                                })),
                        )
                    }),
            )
    }

    fn render_rows(&self, metrics: GridMetrics, cx: &mut Context<Self>) -> Div {
        let rows = uniform_list(
            "kv-rows",
            self.rows.len(),
            cx.processor(move |this, range: Range<usize>, window, cx| {
                let p = palette(cx);
                let focused = this.list_focus.is_focused(window);
                range
                    .map(|ix| this.render_row(ix, focused, metrics, &p, cx))
                    .collect()
            }),
        )
        .size_full()
        .track_scroll(&self.scroll);
        div().size_full().relative().child(rows).child(
            div()
                .absolute()
                .top_0()
                .right_0()
                .bottom_0()
                .w(Scrollbar::width())
                .child(Scrollbar::vertical(&self.scroll).viewport_from_layout()),
        )
    }

    fn render_row(
        &mut self,
        ix: usize,
        focused: bool,
        metrics: GridMetrics,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(row) = self.rows.get(ix).cloned() else {
            return div().into_any_element();
        };
        let id = row.id();
        let depth = row.depth() as f32;
        let small = |d: Div| {
            d.flex_none()
                .text_size(px(metrics.row_num_px))
                .text_color(rgb(p.muted))
        };
        let chevron = |open: Option<bool>| {
            let icon = open.map(|open| match open {
                true => IconName::ChevronDown,
                false => IconName::ChevronRight,
            });
            div()
                .w(ui_rem(CHEVRON_WIDTH))
                .flex_none()
                .children(icon.map(|i| Icon::new(i).size(ui_rem(12.)).text_color(rgb(p.muted))))
        };
        let element_id = match &id {
            RowId::Folder(path) => format!("folder {path}"),
            RowId::Key(key) => format!("key {}", key.display()),
        };
        let base = div()
            .id(SharedString::from(element_id))
            .relative()
            .h(px(metrics.row_height))
            .w_full()
            .pl_3()
            .pr(Scrollbar::width())
            .cursor_pointer()
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                this.click_row(&id, window, cx);
            }))
            .when(focused && self.cursor_ix == Some(ix), |d| {
                d.child(focus_ring(p))
            });
        // Not around the row: its menu would get this font too.
        let line = div()
            .size_full()
            .font_family(mono_font(cx))
            .text_size(px(metrics.mono_px))
            .flex()
            .items_center()
            .gap_1p5()
            .pl(ui_rem(INDENT * depth));
        match row {
            KeyRow::Folder {
                path,
                label,
                count,
                partial,
                open,
                ..
            } => {
                let more = if partial { "+" } else { "" };
                base.hover(|s| s.bg(rgb(p.hover)))
                    .child(
                        line.child(chevron(Some(open)))
                            .child(div().flex_1().min_w_0().truncate().child(label))
                            .child(
                                small(div()).child(format!("{}{more}", thousands(count as u64))),
                            ),
                    )
                    .context_menu(folder_menu(cx.weak_entity(), path))
                    .into_any_element()
            }
            KeyRow::Key { info, label, .. } => {
                let selected = self.selected.as_ref() == Some(&info.key);
                let ttl = self.scan.list.ttl_at(&info.key, Instant::now());
                // What the row has left for the name, against the name in the fixed-width font.
                let lanes = INDENT * depth + CHEVRON_WIDTH + TYPE_WIDTH + TTL_WIDTH + 4. * 6. + 28.;
                let width = self
                    .split
                    .read(cx)
                    .sizes()
                    .first()
                    .copied()
                    .unwrap_or_default();
                let room = width - px(lanes * ui_scale_factor(cx));
                let cut = px(label.chars().count() as f32 * metrics.char_px) > room;
                let name = info.key.display();
                base.when(selected, |d| d.bg(rgb(p.selected)))
                    .when(!selected, |d| d.hover(|s| s.bg(rgb(p.hover))))
                    .when(cut, |d| {
                        d.tooltip(move |window, cx| {
                            tooltip_sized(Tooltip::new(name.clone())).build(window, cx)
                        })
                    })
                    .child(
                        line.when(ttl == KeyTtl::Expired, |d| d.opacity(0.5))
                            .when(self.tree, |d| d.child(chevron(None)))
                            .child(div().flex_1().min_w_0().truncate().child(label))
                            .child(
                                div()
                                    .w(ui_rem(TYPE_WIDTH))
                                    .flex_none()
                                    .flex()
                                    .child(type_badge(&info.kv_type, p)),
                            )
                            .child(
                                small(div())
                                    .w(ui_rem(TTL_WIDTH))
                                    .text_right()
                                    .child(self.ttl_text(ttl, cx)),
                            ),
                    )
                    .context_menu(key_menu(cx.weak_entity(), info.key))
                    .into_any_element()
            }
        }
    }
}

/// The accent line around what the arrow keys act on, as in the sidebar tree.
pub(super) fn focus_ring(p: &Palette) -> Div {
    div()
        .absolute()
        .inset_0()
        .border_1()
        .border_color(rgb(p.accent))
        .corner_md()
}
