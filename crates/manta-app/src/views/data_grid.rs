//! Grid rendering shared by the Table tab's data grid and the Query editor's results: column
//! sizing, header and body cells, and the frame that scrolls virtualized rows vertically and
//! the whole grid sideways, with scrollbar overlays.
//!
//! Style (spec §5.2): `thead` header with name, muted type and a key icon on primary keys;
//! zebra rows; cells in the mono font with numbers right-aligned and NULL italic muted;
//! staged cells get the accent tint with an inset border; the selected row is `selected`.

use manta_app::i18n::tr;
use manta_app::trf;
use manta_app::ui::chrome::CornerExt as _;
use manta_app::ui::components::{InputSize, MantaInputExt as _, checkbox_sized, tooltip_sized};
use std::cell::{Cell, RefCell};
use std::ops::Range;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui_kit::assets::IconName;
use manta_app::ui::button::{ButtonSize, MantaButton};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use manta_app::ui::menu::{ContextMenuExt as _, Menu};
use gpui_kit::component::scroll::{Scrollbar, ScrollbarMode};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Disableable as _, Icon};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use manta_app::grid::{
    CellKind, ColumnSpan, GRID_CELL_PADDING_PX, GRID_GAP_PX, GRID_KEY_ICON_PX,
    GRID_RESIZE_MAX_COL_PX, GRID_RESIZE_MIN_COL_PX, GRID_SORT_ICON_PX, ResolvedColumns,
    SelectionStats, cell_preview, cell_style_kind, column_width_with_metrics,
    format_stats_clipboard, format_stats_pill, format_stats_tooltip, gutter_row_at_y,
    header_name_budget, row_is_zebra, row_number_column_width_with_metrics, row_number_label,
    visible_columns,
};
use manta_app::grid_scroll::{
    AXIS_LOCK_MS, Axis, AxisLock, WheelInput, classify_lines, event_axis, glide_offset, notch_target,
};
use manta_app::rich_value::{DetectedImage, RichKind, detect_image_format};
use manta_app::table_prefs::ColumnLayoutPrefs;
use manta_app::ui::chrome::{TypeStyleExt, ui_rem};
use manta_app::ui::theme_runtime::{mono_font, palette, with_alpha};
use manta_app::ui::tokens::{GridDensity, GridMetrics, Palette, TypeRole};
use manta_core::driver::{ColumnInfo, QueryResult, Value};

/// Rows sampled when sizing columns.
const WIDTH_SAMPLE: usize = 50;

/// Width of the right-edge interactive drag-resize handle on header cells.
const HEADER_RESIZE_HANDLE_PX: f32 = 5.0;
/// Visual width of the accent highlight bar inside the resize handle.
const HEADER_RESIZE_BAR_PX: f32 = 2.0;
/// Width of the reusable Columns popover (`300px`).
const COLUMNS_POPOVER_WIDTH: f32 = 300.0;
/// Maximum height of the scrollable column list inside `ColumnsPopover` (`320px`).
const COLUMNS_POPOVER_LIST_MAX_HEIGHT: f32 = 320.0;

/// Builds the context menu of the grid body when it opens.
pub type BodyMenu = Rc<dyn Fn(Menu, &mut Window, &mut Context<Menu>) -> Menu>;

/// Live or final column resize callback `(col_idx, width_px, finished_mouseup, window, cx)`.
pub type HeaderResizeFn = Rc<dyn Fn(usize, f32, bool, &mut Window, &mut App)>;
/// Double-click auto-fit callback for column `col_idx`.
pub type HeaderAutoFitFn = Rc<dyn Fn(usize, &mut Window, &mut App)>;
/// Right-click context menu builder for column `col_idx`.
pub type HeaderMenuFn =
    Rc<dyn Fn(usize, Menu, &mut Window, &mut Context<Menu>) -> Menu>;
/// Drag-reorder callback `(dragged_col, target_col, insert_after, target_in_pinned, window, cx)`.
pub type HeaderReorderFn = Rc<dyn Fn(usize, usize, bool, bool, &mut Window, &mut App)>;
/// Header click callback `(col_idx, event, window, cx)`.
pub type HeaderClickFn = Rc<dyn Fn(usize, &ClickEvent, &mut Window, &mut App)>;

/// Column header drag payload rendered as a compact pill ghost.
#[derive(Clone, Debug)]
pub struct DraggedColumn {
    pub col: usize,
    pub name: SharedString,
}

impl Render for DraggedColumn {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette(cx);
        let mono = mono_font(cx);
        div()
            .flex()
            .items_center()
            .gap_1p5()
            .h(ui_rem(28.))
            .px_2p5()
            .corner_md()
            .bg(rgb(p.selected))
            .border_1()
            .border_color(rgb(p.popover_border))
            .shadow_lg()
            .type_role(TypeRole::ColHeader)
            .font_family(mono)
            .text_color(rgb(p.text))
            .child(
                Icon::new(IconName::Columns3)
                    .size_3()
                    .text_color(rgb(p.muted)),
            )
            .child(self.name.clone())
    }
}

/// Cell-range drag payload of the grid view `view`; `whole_rows` when started on the gutter.
#[derive(Clone)]
pub struct DraggedCellRange {
    pub view: EntityId,
    pub whole_rows: bool,
}

impl Render for DraggedCellRange {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_0()
    }
}

/// Pixels to scroll this frame when dragging near an edge: negative above/left of
/// `start + edge`, positive below/right of `end - edge`, 0 inside; magnitude grows with
/// distance, capped at `max_step`.
pub fn drag_autoscroll_delta(pos: f32, start: f32, end: f32, edge: f32, max_step: f32) -> f32 {
    let delta = if pos < start + edge {
        pos - (start + edge)
    } else if pos > end - edge {
        pos - (end - edge)
    } else {
        0.0
    };
    delta.clamp(-max_step, max_step)
}

/// Grid body geometry for mapping a range-drag pointer to a cell (see [`cell_at_point`]).
pub struct BodyHitLayout<'a> {
    /// `(data column, width)` of the pinned zone, then of the scroll zone, in display order.
    pub pinned_cols: &'a [(usize, f32)],
    pub scroll_cols: &'a [(usize, f32)],
    pub row_height: f32,
    pub row_count: usize,
    /// Visible body size: pinned zone plus scroll viewport wide, rows area (no header) tall.
    pub width: f32,
    pub height: f32,
    /// Horizontal offset of the scroll zone and vertical offset of the rows (`<= 0`).
    pub scroll_x: f32,
    pub scroll_y: f32,
}

/// `(display row, data column)` under the pointer at `(x, y)`, measured from the pinned zone's
/// left edge and the first row's top, clamped into the visible body so a pointer past an edge
/// selects the outermost visible row or column. `None` without rows or columns.
pub fn cell_at_point(layout: &BodyHitLayout<'_>, x: f32, y: f32) -> Option<(usize, usize)> {
    let l = layout;
    if l.row_count == 0 || l.row_height <= 0. {
        return None;
    }
    let y = y.clamp(0., (l.height - 1.).max(0.));
    let row = (((y - l.scroll_y) / l.row_height).floor().max(0.) as usize).min(l.row_count - 1);
    let x = x.clamp(0., (l.width - 1.).max(0.));
    let pinned_w: f32 = l.pinned_cols.iter().map(|&(_, w)| w).sum();
    let (cols, mut col_x) = if x < pinned_w || l.scroll_cols.is_empty() {
        (l.pinned_cols, x)
    } else {
        (l.scroll_cols, x - pinned_w - l.scroll_x)
    };
    for &(col, w) in cols {
        if col_x < w {
            return Some((row, col));
        }
        col_x -= w;
    }
    cols.last().map(|&(col, _)| (row, col))
}

#[derive(Default)]
struct ColumnDropIndicator {
    source_view: Option<u64>,
    /// `(view_id, target_col, target_in_pinned, insert_after)`
    target: Option<(u64, usize, bool, bool)>,
}

impl Global for ColumnDropIndicator {}

/// Callbacks wired into interactive grid column headers (`header_cell_interactive`).
pub struct HeaderResizeCallbacks {
    /// `(col_idx, width_px, finished_mouseup, window, cx)`
    pub on_resize: HeaderResizeFn,
    /// Double-clicking the right-edge resize grip auto-fits column `col_idx`.
    pub on_auto_fit: HeaderAutoFitFn,
    /// Optional right-click context menu builder for column `col_idx`.
    pub on_header_menu: Option<HeaderMenuFn>,
    /// Optional drag-reorder callback `(dragged_col, target_col, insert_after, target_in_pinned, window, cx)`.
    pub on_reorder: Option<HeaderReorderFn>,
    /// Optional click callback on the header body (isolated from the resize grip and drag-reorder).
    pub on_click: Option<HeaderClickFn>,
}

/// Splits a header cell at its horizontal midpoint for drag-and-drop insertion:
/// `false` on the left half (insert before), `true` on the right half (insert after).
fn drop_inserts_after(cursor_x: f32, origin_x: f32, width: f32) -> bool {
    cursor_x > origin_x + width * 0.5
}

#[derive(Clone, Copy, Debug)]
struct ColumnResizeDrag {
    start_x: f32,
    start_width: f32,
    moved: bool,
}

/// Computes the clamped column width for a drag from `start_x` to `current_x`, and whether the
/// pointer moved past the 1px jitter threshold.
fn drag_resized_width(start_width: f32, start_x: f32, current_x: f32) -> (f32, bool) {
    let delta = current_x - start_x;
    let moved = delta.abs() >= 1.0;
    let width = (start_width + delta).clamp(GRID_RESIZE_MIN_COL_PX, GRID_RESIZE_MAX_COL_PX);
    (width, moved)
}

/// Auto-fit width for column `col` scaled by [`GridMetrics`] across all loaded rows in `result`
/// (clamped `56..=640`).
pub fn auto_fit_column_width_with_metrics(
    result: &QueryResult,
    col: usize,
    m: GridMetrics,
) -> f32 {
    let Some(column) = result.columns.get(col) else {
        return GRID_RESIZE_MIN_COL_PX;
    };
    let widest = result
        .rows
        .iter()
        .filter_map(|row| row.get(col))
        .map(|v| cell_preview(v).chars().count())
        .max()
        .unwrap_or(0);
    let content = widest as f32 * m.char_px;
    let mut header =
        column.name.chars().count() as f32 * m.char_px + GRID_SORT_ICON_PX + GRID_GAP_PX;
    if column.is_primary_key {
        header += GRID_KEY_ICON_PX + GRID_GAP_PX;
    }
    if !column.data_type.is_empty() {
        header += column.data_type.chars().count() as f32 * m.type_char_px + GRID_GAP_PX;
    }
    (content.max(header) + 2.0 * m.cell_px)
        .clamp(GRID_RESIZE_MIN_COL_PX, GRID_RESIZE_MAX_COL_PX)
}

/// Column widths scaled by [`GridMetrics`] and fitted to the header and a sample of the cells.
pub fn column_widths_with_metrics(result: &QueryResult, m: GridMetrics) -> Vec<Pixels> {
    result
        .columns
        .iter()
        .enumerate()
        .map(|(c, column)| {
            let widest = result
                .rows
                .iter()
                .take(WIDTH_SAMPLE)
                .filter_map(|row| row.get(c))
                .map(|v| cell_preview(v).chars().count())
                .max()
                .unwrap_or(0);
            px(column_width_with_metrics(
                &column.name,
                &column.data_type,
                widest,
                m,
            ))
        })
        .collect()
}

fn build_header_cell_content(
    p: &Palette,
    m: GridMetrics,
    width: Pixels,
    column: &ColumnInfo,
    pk: bool,
    sort: Option<(IconName, Option<usize>)>,
) -> Div {
    let has_type = !column.data_type.is_empty();
    let rank = sort.and_then(|(_, rank)| rank);
    let pad_delta = GRID_CELL_PADDING_PX - 2.0 * m.cell_px;
    let name_budget = (header_name_budget(f32::from(width), pk, sort.is_some(), has_type)
        + pad_delta
        - if rank.is_some() { m.type_char_px } else { 0. })
    .max(0.);
    div()
        .size_full()
        .flex()
        .items_center()
        .gap_1p5()
        .px(px(m.cell_px))
        .overflow_hidden()
        .when(pk, |d| {
            d.child(
                Icon::new(IconName::Key)
                    .size(px(GRID_KEY_ICON_PX))
                    .flex_none()
                    .text_color(rgb(p.warning)),
            )
        })
        .child(
            div()
                .flex_none()
                .max_w(px(name_budget))
                .truncate()
                .type_role(TypeRole::ColHeader)
                .text_color(rgb(p.text))
                .child(column.name.clone()),
        )
        .when(has_type, |d| {
            d.child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .type_role(TypeRole::Micro)
                    .font_weight(FontWeight::NORMAL)
                    .text_color(rgb(p.muted))
                    .child(column.data_type.to_lowercase()),
            )
        })
        .when_some(sort, |d, (arrow, rank)| {
            d.child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .text_color(rgb(p.accent))
                    .child(Icon::new(arrow).size_3())
                    // Priority of this key when the grid sorts by several columns.
                    .when_some(rank, |d, n| {
                        d.child(
                            div()
                                .type_role(TypeRole::Micro)
                                .font_weight(FontWeight::NORMAL)
                                .child(n.to_string()),
                        )
                    }),
            )
        })
}

fn header_cell_shell(p: &Palette, c: usize, width: Pixels) -> Stateful<Div> {
    div()
        .id(("grid-th", c))
        .relative()
        .flex()
        .flex_none()
        .w(width)
        .h_full()
        .overflow_hidden()
        .border_r_1()
        .border_color(rgb(p.grid_line))
}

/// Metrics-aware header cell of column `c` without interactive drag-resize handles, left-aligned:
/// key icon when `pk`, the name, the type in muted text, and the `sort` arrow at the end. When
/// space is short the type is truncated first, then the name (it gets a fixed budget, see
/// [`header_name_budget`]); the icons never shrink.
pub fn header_cell_with_metrics(
    p: &Palette,
    m: GridMetrics,
    c: usize,
    width: Pixels,
    column: &ColumnInfo,
    pk: bool,
    sort: Option<(IconName, Option<usize>)>,
) -> Stateful<Div> {
    header_cell_shell(p, c, width).child(build_header_cell_content(p, m, width, column, pk, sort))
}

/// Interactive metrics-aware header cell for column `c` with a 5px right-edge drag-resize
/// handle (highlighting 2px `p.accent` on hover/drag), double-click auto-fit, header body
/// drag-reorder (isolated from the resize grip), and optional right-click header context menu.
#[allow(clippy::too_many_arguments)]
pub fn header_cell_interactive(
    p: &Palette,
    m: GridMetrics,
    c: usize,
    width: Pixels,
    column: &ColumnInfo,
    sort: Option<(IconName, Option<usize>)>,
    in_pinned: bool,
    callbacks: &HeaderResizeCallbacks,
) -> Stateful<Div> {
    let accent = p.accent;
    let on_resize = callbacks.on_resize.clone();
    let on_auto_fit = callbacks.on_auto_fit.clone();
    let grip = div()
        .id(("grid-th-resize", c))
        .group("col-resize-grip")
        .absolute()
        .top_0()
        .right_0()
        .bottom_0()
        .w(px(HEADER_RESIZE_HANDLE_PX))
        .cursor(CursorStyle::ResizeLeftRight)
        .flex()
        .justify_end()
        .child(
            div()
                .w(px(HEADER_RESIZE_BAR_PX))
                .h_full()
                .group_hover("col-resize-grip", move |s| s.bg(rgb(accent))),
        )
        .child(
            canvas(
                move |bounds, window, cx| {
                    let key = SharedString::from(format!(
                        "grid-col-resize-{}-{c}",
                        window.current_view().as_u64()
                    ));
                    let drag_state = window.use_keyed_state(key, cx, |_, _| None::<ColumnResizeDrag>);
                    let hitbox = window.insert_hitbox(bounds, HitboxBehavior::Normal);
                    (hitbox, drag_state)
                },
                move |bounds, (hitbox, drag_state), window, cx| {
                    if drag_state.read(cx).is_some() {
                        window.set_window_cursor_style(CursorStyle::ResizeLeftRight);
                        window.paint_quad(fill(
                            Bounds::new(
                                point(bounds.right() - px(HEADER_RESIZE_BAR_PX), bounds.origin.y),
                                size(px(HEADER_RESIZE_BAR_PX), bounds.size.height),
                            ),
                            rgb(accent),
                        ));
                    }

                    let hitbox_down = hitbox;
                    let drag_down = drag_state.clone();
                    let auto_fit_down = on_auto_fit.clone();
                    let col_width_px = f32::from(width);
                    window.on_mouse_event(move |ev: &MouseDownEvent, phase, window, cx| {
                        if phase == DispatchPhase::Bubble
                            && ev.button == MouseButton::Left
                            && hitbox_down.is_hovered(window)
                        {
                            cx.stop_propagation();
                            if ev.click_count >= 2 {
                                drag_down.update(cx, |s, _| *s = None);
                                auto_fit_down(c, window, cx);
                            } else {
                                drag_down.update(cx, |s, _| {
                                    *s = Some(ColumnResizeDrag {
                                        start_x: f32::from(ev.position.x),
                                        start_width: col_width_px,
                                        moved: false,
                                    });
                                });
                                window.refresh();
                            }
                        }
                    });

                    let drag_move = drag_state.clone();
                    let resize_move = on_resize.clone();
                    window.on_mouse_event(move |ev: &MouseMoveEvent, phase, window, cx| {
                        if phase != DispatchPhase::Capture {
                            return;
                        }
                        let Some(mut drag) = *drag_move.read(cx) else {
                            return;
                        };
                        let (next_w, now_moved) = drag_resized_width(
                            drag.start_width,
                            drag.start_x,
                            f32::from(ev.position.x),
                        );
                        let moved = drag.moved || now_moved;
                        if moved && !drag.moved {
                            drag.moved = true;
                            drag_move.update(cx, |s, _| *s = Some(drag));
                        }
                        if ev.pressed_button != Some(MouseButton::Left) {
                            drag_move.update(cx, |s, _| *s = None);
                            if moved {
                                resize_move(c, next_w, true, window, cx);
                            }
                            window.refresh();
                        } else if moved {
                            resize_move(c, next_w, false, window, cx);
                        }
                        cx.stop_propagation();
                    });

                    let drag_up = drag_state;
                    let resize_up = on_resize;
                    window.on_mouse_event(move |ev: &MouseUpEvent, phase, window, cx| {
                        if phase != DispatchPhase::Capture || ev.button != MouseButton::Left {
                            return;
                        }
                        let Some(drag) = drag_up.update(cx, |s, _| s.take()) else {
                            return;
                        };
                        let (next_w, now_moved) = drag_resized_width(
                            drag.start_width,
                            drag.start_x,
                            f32::from(ev.position.x),
                        );
                        if drag.moved || now_moved {
                            resize_up(c, next_w, true, window, cx);
                        }
                        window.refresh();
                        cx.stop_propagation();
                    });
                },
            )
            .absolute()
            .top_0()
            .left_0()
            .size_full(),
        );

    let content = build_header_cell_content(p, m, width, column, column.is_primary_key, sort);
    let view_id_cell: Rc<Cell<Option<u64>>> = Rc::new(Cell::new(None));
    let header_bounds_cell: Rc<Cell<Option<Bounds<Pixels>>>> = Rc::new(Cell::new(None));

    let mut body = content.id(("grid-th-body", c));
    if let Some(on_click) = callbacks.on_click.clone() {
        body = body
            .cursor_pointer()
            .on_click(move |ev, window, cx| on_click(c, ev, window, cx));
    }
    if let Some(on_reorder) = callbacks.on_reorder.clone() {
        let drag_view_id = view_id_cell.clone();
        let drag_payload = DraggedColumn {
            col: c,
            name: column.name.clone().into(),
        };
        let move_view_id = view_id_cell.clone();
        let drop_view_id = view_id_cell.clone();
        let drop_bounds = header_bounds_cell.clone();

        body = body
            .on_drag(drag_payload, move |dragged, _, _, cx| {
                if let Some(view_id) = drag_view_id.get() {
                    let indicator = cx.default_global::<ColumnDropIndicator>();
                    indicator.source_view = Some(view_id);
                    indicator.target = None;
                }
                cx.new(|_| dragged.clone())
            })
            .on_drag_move::<DraggedColumn>(move |e, window, cx| {
                let Some(my_view) = move_view_id.get() else {
                    return;
                };
                if cx
                    .try_global::<ColumnDropIndicator>()
                    .is_none_or(|g| g.source_view != Some(my_view))
                {
                    return;
                }
                let dragged_col = e.drag(cx).col;
                if e.bounds.contains(&e.event.position) {
                    let next = (dragged_col != c).then(|| {
                        let insert_after = drop_inserts_after(
                            f32::from(e.event.position.x),
                            f32::from(e.bounds.origin.x),
                            f32::from(e.bounds.size.width),
                        );
                        (my_view, c, in_pinned, insert_after)
                    });
                    if cx
                        .try_global::<ColumnDropIndicator>()
                        .is_none_or(|g| g.target != next)
                    {
                        cx.default_global::<ColumnDropIndicator>().target = next;
                        window.refresh();
                    }
                } else if cx.try_global::<ColumnDropIndicator>().is_some_and(|g| {
                    matches!(g.target, Some((v, col, pinned, _)) if v == my_view && col == c && pinned == in_pinned)
                }) {
                    cx.default_global::<ColumnDropIndicator>().target = None;
                    window.refresh();
                }
            })
            .on_drop::<DraggedColumn>(move |dragged, window, cx| {
                let Some(my_view) = drop_view_id.get() else {
                    return;
                };
                let (is_same_view, matched_after) = match cx.try_global::<ColumnDropIndicator>() {
                    Some(g) => {
                        let matched = match g.target {
                            Some((v, col, pinned, after))
                                if v == my_view && col == c && pinned == in_pinned =>
                            {
                                Some(after)
                            }
                            _ => None,
                        };
                        (g.source_view == Some(my_view), matched)
                    }
                    None => (false, None),
                };
                if !is_same_view {
                    return;
                }
                {
                    let indicator = cx.default_global::<ColumnDropIndicator>();
                    indicator.source_view = None;
                    indicator.target = None;
                }
                if dragged.col != c {
                    let insert_after = matched_after.unwrap_or_else(|| {
                        drop_bounds.get().is_some_and(|b| {
                            drop_inserts_after(
                                f32::from(window.mouse_position().x),
                                f32::from(b.origin.x),
                                f32::from(b.size.width),
                            )
                        })
                    });
                    on_reorder(dragged.col, c, insert_after, in_pinned, window, cx);
                }
            });
    }
    let body = match callbacks.on_header_menu.clone() {
        Some(build_menu) => body
            .context_menu(move |menu, window, cx| build_menu(c, menu, window, cx))
            .into_any_element(),
        None => body.into_any_element(),
    };

    let drop_bar_overlay = callbacks.on_reorder.is_some().then(|| {
        let prepaint_view_id = view_id_cell;
        let prepaint_bounds = header_bounds_cell;
        canvas(
            move |bounds, window, _| {
                let view_id = window.current_view().as_u64();
                prepaint_view_id.set(Some(view_id));
                prepaint_bounds.set(Some(bounds));
                view_id
            },
            move |bounds, my_view, window, cx| {
                if !cx.has_active_drag() {
                    if cx
                        .try_global::<ColumnDropIndicator>()
                        .is_some_and(|g| g.source_view.is_some() || g.target.is_some())
                    {
                        let indicator = cx.default_global::<ColumnDropIndicator>();
                        indicator.source_view = None;
                        indicator.target = None;
                    }
                    return;
                }
                let target = cx
                    .try_global::<ColumnDropIndicator>()
                    .and_then(|g| g.target);
                if let Some((v, col, pinned, insert_after)) = target
                    && v == my_view
                    && col == c
                    && pinned == in_pinned
                {
                    let x = if insert_after {
                        bounds.right() - px(HEADER_RESIZE_BAR_PX)
                    } else {
                        bounds.origin.x
                    };
                    window.paint_quad(fill(
                        Bounds::new(
                            point(x, bounds.origin.y),
                            size(px(HEADER_RESIZE_BAR_PX), bounds.size.height),
                        ),
                        rgb(accent),
                    ));
                }
            },
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full()
    });

    header_cell_shell(p, c, width)
        .hover(|s| s.bg(rgb(p.hover)))
        .child(body)
        .child(grip)
        .when_some(drop_bar_overlay, |d, overlay| d.child(overlay))
}

/// Header row styled at `m.header_height`.
pub fn header_row_with_metrics(
    p: &Palette,
    m: GridMetrics,
    cells: impl IntoIterator<Item = impl IntoElement>,
) -> Div {
    div()
        .flex()
        .flex_none()
        .h(px(m.header_height))
        .bg(rgb(p.thead))
        .border_b_1()
        .border_color(rgb(p.border))
        .children(cells)
}

/// Visual state of a grid body row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowTone {
    Normal,
    Selected,
    Draft,
    Deleted,
}

/// Body row `index` styled according to [`RowTone`] and [`GridMetrics`].
pub fn body_row_with_metrics(
    p: &Palette,
    index: usize,
    tone: RowTone,
    m: GridMetrics,
) -> Div {
    let row = div()
        .group("grid-row")
        .relative()
        .flex()
        .h(px(m.row_height))
        .border_b_1()
        .border_color(rgb(p.grid_line));
    match tone {
        RowTone::Normal => row
            .when(row_is_zebra(index), |d| d.bg(rgb(p.zebra)))
            .hover(|s| s.bg(rgb(p.hover))),
        RowTone::Selected => row.bg(rgb(p.selected)),
        RowTone::Draft => row.bg(with_alpha(p.success, 0.13)),
        RowTone::Deleted => row
            .bg(with_alpha(p.danger, 0.13))
            .text_color(rgb(p.muted))
            .line_through(),
    }
}

/// Foreign-key jump arrow pinned to a cell's right edge: muted at rest, full opacity on
/// row hover, accent on hover.
pub fn fk_arrow(p: &Palette, id: usize, tooltip: String) -> Stateful<Div> {
    let accent = p.accent;
    div()
        .id(("fk-arrow", id))
        .absolute()
        .right_1()
        .top_0()
        .bottom_0()
        .my_auto()
        .w(px(16.))
        .h(px(16.))
        .corner_sm()
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .type_role(TypeRole::Micro)
        .text_color(rgb(p.muted))
        .opacity(0.45)
        .group_hover("grid-row", |s| s.opacity(1.0))
        .hover(move |s| s.text_color(rgb(accent)).bg(with_alpha(accent, 0.14)))
        // Keeps the press from the cell, so dragging from the button starts no range drag.
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .tooltip(move |window, cx| tooltip_sized(Tooltip::new(tooltip.clone())).build(window, cx))
        .child("→")
}

/// Visual options for [`body_cell_with_metrics`].
#[derive(Debug, Clone, Copy)]
pub struct BodyCellOptions {
    pub staged: bool,
    pub selected_cell: bool,
    pub highlight_bg: Option<(u32, f32)>,
    pub cell_px: f32,
    /// Inside a multi-cell selection range: accent tint under the selected-cell border.
    pub in_range: bool,
}

impl Default for BodyCellOptions {
    fn default() -> Self {
        Self {
            staged: false,
            selected_cell: false,
            highlight_bg: None,
            cell_px: GridDensity::Standard.cell_px(),
            in_range: false,
        }
    }
}

/// Metrics-aware body cell holding `value` (numbers right-aligned; optional conditional highlight
/// tint beneath staged-edit tint and inset border; 2px focused cell outline on top), applying
/// `opts.cell_px` horizontal padding. Add content with [`cell_value`], [`rich_cell_value`], or
/// an editor; `id` must be unique within the grid.
pub fn body_cell_with_metrics(
    p: &Palette,
    id: usize,
    width: Pixels,
    value: &Value,
    opts: BodyCellOptions,
) -> Stateful<Div> {
    let numeric = matches!(value, Value::Int(_) | Value::Float(_));
    div()
        .id(("grid-cell", id))
        .group("grid-cell")
        .relative()
        .flex()
        .flex_none()
        .items_center()
        .when(numeric, |d| d.justify_end())
        .w(width)
        .h_full()
        .px(px(opts.cell_px))
        .border_r_1()
        .border_color(rgb(p.grid_line))
        .when_some(opts.highlight_bg, |d, (color, alpha)| {
            d.bg(with_alpha(color, alpha))
        })
        .when(cell_style_kind(value, opts.staged) == CellKind::Staged, |d| {
            d.child(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full()
                    .bg(with_alpha(p.staged, p.staged_bg_alpha))
                    .border_1()
                    .border_color(with_alpha(p.staged, p.staged_border_alpha)),
            )
        })
        .when(opts.in_range, |d| {
            d.child(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full()
                    .bg(with_alpha(p.accent, 0.12)),
            )
        })
        .when(opts.selected_cell, |d| {
            d.child(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full()
                    .border_2()
                    .border_color(rgb(p.accent)),
            )
        })
}

/// One-line cell text. NULL is italic, and muted unless it is a staged edit (muted text
/// is not checked for contrast on the staged tint).
pub fn cell_value(p: &Palette, value: &Value, staged: bool) -> Div {
    div()
        .min_w_0()
        .truncate()
        .when(*value == Value::Null, |d| d.italic())
        .when(cell_style_kind(value, staged) == CellKind::Null, |d| {
            d.text_color(rgb(p.muted))
        })
        .child(cell_preview(value))
}

/// Formats a byte count cleanly for binary badges and inspector headers.
pub fn format_bytes_compact(len: usize) -> String {
    if len < 1024 {
        format!("{len} B")
    } else if len < 1024 * 1024 {
        format!("{:.1} KiB", len as f64 / 1024.0)
    } else {
        format!("{:.1} MiB", len as f64 / (1024.0 * 1024.0))
    }
}

/// Renders type-aware visual cell content (enum/set pill, bool indicator, binary image/byte
/// badge), falling back to [`cell_value`] for scalar/text/JSON/array cells and `NULL`.
pub fn rich_cell_value(p: &Palette, kind: RichKind, value: &Value, staged: bool) -> Div {
    if *value == Value::Null {
        return cell_value(p, value, staged);
    }
    match kind {
        RichKind::Bool => {
            let parsed = match value {
                Value::Bool(b) => Some(*b),
                Value::Int(i) => Some(*i != 0),
                Value::Text(s) => match s.trim().to_ascii_lowercase().as_str() {
                    "true" | "t" | "1" | "yes" => Some(true),
                    "false" | "f" | "0" | "no" => Some(false),
                    _ => None,
                },
                _ => None,
            };
            match parsed {
                Some(b) => {
                    let dot_color = if b { p.success } else { p.muted };
                    div()
                        .min_w_0()
                        .flex()
                        .items_center()
                        .gap_1p5()
                        .child(
                            div()
                                .flex_none()
                                .w(px(6.))
                                .h(px(6.))
                                .rounded_full()
                                .when(b, |d| d.bg(rgb(dot_color)))
                                .when(!b, |d| d.border_1().border_color(rgb(dot_color))),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_color(rgb(if b { p.text } else { p.muted }))
                                .child(if b { "true" } else { "false" }),
                        )
                }
                None => cell_value(p, value, staged),
            }
        }
        RichKind::Enum | RichKind::Set => {
            let text = cell_preview(value);
            div().min_w_0().flex().items_center().child(
                div()
                    .max_w_full()
                    .truncate()
                    .px_1p5()
                    .py(px(1.))
                    .corner_sm()
                    .bg(with_alpha(p.accent, 0.12))
                    .border_1()
                    .border_color(with_alpha(p.accent, 0.25))
                    .type_role(TypeRole::Micro)
                    .text_color(rgb(p.text))
                    .child(text),
            )
        }
        RichKind::Binary => {
            let (icon, label) = match value {
                Value::Bytes(bytes) => match detect_image_format(bytes) {
                    Some(fmt) => {
                        let tag = match fmt {
                            DetectedImage::Png => "PNG",
                            DetectedImage::Jpeg => "JPEG",
                            DetectedImage::Gif => "GIF",
                            DetectedImage::Webp => "WebP",
                        };
                        (
                            IconName::Image,
                            format!("{tag} · {}", format_bytes_compact(bytes.len())),
                        )
                    }
                    None => (IconName::Binary, format_bytes_compact(bytes.len())),
                },
                other => (IconName::Binary, cell_preview(other)),
            };
            div().min_w_0().flex().items_center().child(
                div()
                    .max_w_full()
                    .flex()
                    .items_center()
                    .gap_1()
                    .px_1p5()
                    .py(px(1.))
                    .corner_sm()
                    .bg(with_alpha(p.muted, 0.14))
                    .border_1()
                    .border_color(rgb(p.border))
                    .type_role(TypeRole::Micro)
                    .text_color(rgb(p.muted))
                    .child(Icon::new(icon).size(px(11.)).flex_none())
                    .child(div().min_w_0().truncate().child(label)),
            )
        }
        _ => cell_value(p, value, staged),
    }
}

/// Subtle cell-level action trigger (inline quick-picker or cell inspector expand) pinned to
/// the cell's right edge, appearing on cell hover or when the cell has focus.
pub fn cell_trigger_button(
    p: &Palette,
    id: usize,
    icon: IconName,
    tooltip: &'static str,
    selected_cell: bool,
    has_fk_arrow: bool,
) -> Stateful<Div> {
    let accent = p.accent;
    let right_offset = if has_fk_arrow { px(20.) } else { px(4.) };
    div()
        .id(("cell-trigger", id))
        .absolute()
        .right(right_offset)
        .top_0()
        .bottom_0()
        .my_auto()
        .w(px(16.))
        .h(px(16.))
        .corner_sm()
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .bg(with_alpha(p.panel, 0.9))
        .border_1()
        .border_color(rgb(p.border))
        .text_color(rgb(p.muted))
        .opacity(if selected_cell { 0.85 } else { 0.0 })
        .group_hover("grid-cell", |s| s.opacity(1.0))
        .hover(move |s| s.text_color(rgb(accent)).border_color(rgb(accent)))
        // Keeps the press from the cell, so dragging from the button starts no range drag.
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .tooltip(move |window, cx| tooltip_sized(Tooltip::new(tooltip)).build(window, cx))
        .child(Icon::new(icon).size(px(10.5)))
}

/// Columns worth building for the current sideways scroll of `h_scroll`. Bounded by the window
/// width rather than the grid's last measured width, so a resize never shows unbuilt columns.
pub fn columns_in_view(widths: &[Pixels], h_scroll: &ScrollHandle, window: &Window) -> ColumnSpan {
    let widths: Vec<f32> = widths.iter().map(|w| f32::from(*w)).collect();
    visible_columns(
        &widths,
        f32::from(-h_scroll.offset().x),
        f32::from(window.viewport_size().width),
    )
}

/// `row` holding `cells` (the columns of `span`) between spacers standing in for the columns
/// it skips, so it keeps the full grid width.
pub fn spanned_row(
    row: Div,
    span: &ColumnSpan,
    cells: impl IntoIterator<Item = impl IntoElement>,
) -> Div {
    row.child(div().flex_none().w(px(span.before)))
        .children(cells)
        .child(div().flex_none().w(px(span.after)))
}

/// Placeholder text for an unset column of a draft row (`DEFAULT`).
pub fn default_cell_value(p: &Palette) -> Div {
    div()
        .min_w_0()
        .truncate()
        .italic()
        .text_color(rgb(p.muted))
        .child("DEFAULT")
}

/// Rows `range` of `result`, without any interaction, styled at [`GridMetrics`]; only the
/// columns in view of `h_scroll` are built.
pub fn read_only_rows_with_metrics(
    p: &Palette,
    m: GridMetrics,
    result: &QueryResult,
    widths: &[Pixels],
    range: Range<usize>,
    h_scroll: &ScrollHandle,
    window: &Window,
) -> Vec<AnyElement> {
    let columns = result.columns.len();
    let span = columns_in_view(widths, h_scroll, window);
    range
        .filter_map(|r| {
            let row = result.rows.get(r)?;
            let cells = row
                .iter()
                .enumerate()
                .skip(span.range.start)
                .take(span.range.len())
                .map(|(c, value)| {
                    body_cell_with_metrics(
                        p,
                        r * columns + c,
                        widths[c],
                        value,
                        BodyCellOptions {
                            staged: false,
                            selected_cell: false,
                            highlight_bg: None,
                            cell_px: m.cell_px,
                            in_range: false,
                        },
                    )
                    .child(cell_value(p, value, false))
                    .into_any_element()
                });
            Some(
                spanned_row(body_row_with_metrics(p, r, RowTone::Normal, m), &span, cells)
                    .into_any_element(),
            )
        })
        .collect()
}

type GutterRowToneFn = Box<dyn Fn(usize) -> RowTone>;
type GutterRowClickFn = Box<dyn Fn(usize, Modifiers, &mut Window, &mut App)>;
type GutterRowDragFn = Box<dyn Fn(usize, &mut Window, &mut App)>;
type CellDragFn = Box<dyn Fn(usize, usize, &mut Window, &mut App)>;

/// Configuration for the fixed left row-number (`#`) gutter column.
pub struct RowNumberGutter {
    /// 1-based row number for the first non-draft row (e.g. `offset + 1`).
    pub start_number: u64,
    /// Total virtualized rows in the `UniformList` (`draft_count + loaded_rows`).
    pub row_count: usize,
    /// Leading staged draft rows rendered as `"+"` with [`RowTone::Draft`].
    pub draft_count: usize,
    /// Optional per-display-index row tone; defaults to [`RowTone::Normal`]. Called at paint
    /// for the visible rows only, so it may answer for just the rows the list built this frame.
    pub row_tone: Option<GutterRowToneFn>,
    /// Optional click handler `(display_index, modifiers, window, cx)`.
    pub on_click: Option<GutterRowClickFn>,
    /// Optional whole-row range drag handler `(display_index under the pointer, window, cx)`;
    /// needs [`GridFrameState::range_drag`].
    pub on_drag: Option<GutterRowDragFn>,
}

impl RowNumberGutter {
    /// Read-only 1-based row numbers (`1..=row_count`) with no drafts or click selection.
    pub fn simple(row_count: usize) -> Self {
        Self {
            start_number: 1,
            row_count,
            draft_count: 0,
            row_tone: None,
            on_click: None,
            on_drag: None,
        }
    }
}

/// Wheel-glide state of one grid, owned by the view next to its `list_scroll`.
#[derive(Clone, Default)]
pub struct WheelGlide(Rc<RefCell<GlideState>>);

impl WheelGlide {
    /// Drops the in-flight glide target so a programmatic scroll (keyboard reveal) is not
    /// carried further by the remaining glide.
    pub fn cancel(&self) {
        self.0.borrow_mut().target = None;
    }
}

#[derive(Default)]
struct GlideState {
    from: f32,
    /// `Some` only while a glide is in flight.
    target: Option<f32>,
    started: Option<Instant>,
    /// Offset the glide last set; any other offset means something else scrolled the list.
    last_set: f32,
    /// The view that renders the frame, notified so the glide gets its next frame.
    owner: Option<EntityId>,
    axis_lock: AxisLock,
    /// Fixed origin of the axis-lock clock.
    epoch: Option<Instant>,
    /// When the previous wheel event arrived, to re-base `epoch` between gestures.
    last_event: Option<Instant>,
    /// A range-drag autoscroll frame is scheduled (see `range_drag_tick`).
    range_drag_tick: bool,
}

fn sync_vertical_offset(target: &UniformListScrollHandle, y: Pixels) {
    let mut state = target.0.borrow_mut();
    state.deferred_scroll_to_item = None;
    let cur = state.base_handle.offset();
    if cur.y != y {
        state.base_handle.set_offset(point(cur.x, y));
    }
}

/// Captures every wheel event over the grid (body and gutter): notches glide 3 rows with
/// ease-out, other vertical deltas apply directly, horizontal ones pass to `grid-scroll-x`, and
/// the axis lock drops off-axis events within one gesture. Drawn first, so it prepaints (and
/// sets the glide offset) before the list, keeping `pinned_list_scroll` synchronized.
fn wheel_driver(
    wheel: &WheelGlide,
    list_scroll: &UniformListScrollHandle,
    pinned_list_scroll: Option<&UniformListScrollHandle>,
    row_height: f32,
) -> impl IntoElement {
    let state = wheel.0.clone();
    let state_paint = wheel.0.clone();
    let list_scroll = list_scroll.clone();
    let list_scroll_paint = list_scroll.clone();
    let pinned_prepaint = pinned_list_scroll.cloned();
    let pinned_paint = pinned_list_scroll.cloned();
    canvas(
        move |bounds, window, _cx| {
            let mut s = state.borrow_mut();
            s.owner = Some(window.current_view());
            let hitbox = window.insert_hitbox(bounds, HitboxBehavior::Normal);
            if let (Some(target), Some(started)) = (s.target, s.started) {
                let base = list_scroll.0.borrow().base_handle.clone();
                let cur = base.offset();
                if (f32::from(cur.y) - s.last_set).abs() > 0.5 {
                    // Keyboard scroll_to_item, a page reload or a scrollbar drag moved the list.
                    s.target = None;
                } else {
                    let elapsed = started.elapsed().as_secs_f32() * 1000.;
                    let (y, done) = glide_offset(s.from, target, elapsed);
                    base.set_offset(point(cur.x, px(y)));
                    if let Some(pinned) = &pinned_prepaint {
                        sync_vertical_offset(pinned, px(y));
                    }
                    s.last_set = y;
                    if done {
                        s.target = None;
                    } else {
                        window.request_animation_frame();
                    }
                }
            } else if let Some(pinned) = &pinned_prepaint {
                let list_state = list_scroll.0.borrow();
                if list_state.deferred_scroll_to_item.is_none() {
                    let y = list_state.base_handle.offset().y;
                    drop(list_state);
                    sync_vertical_offset(pinned, y);
                }
            }
            hitbox
        },
        move |_, hitbox, window, _cx| {
            window.on_mouse_event(move |ev: &ScrollEvent, phase, window, cx| {
                if phase != DispatchPhase::Capture || !hitbox.should_handle_scroll(window) {
                    return;
                }
                let d = ev.delta.pixel_delta(px(row_height));
                let Some(axis) = event_axis(f32::from(d.x), f32::from(d.y)) else {
                    return;
                };
                let mut s = state_paint.borrow_mut();
                // Re-base the clock at each new gesture so f32 ms stay precise after long uptime.
                let new_gesture = s
                    .last_event
                    .is_none_or(|t| t.elapsed().as_secs_f32() * 1000. >= AXIS_LOCK_MS);
                if new_gesture {
                    s.epoch = Some(Instant::now());
                    s.axis_lock = AxisLock::default();
                }
                s.last_event = Some(Instant::now());
                let epoch = *s.epoch.get_or_insert_with(Instant::now);
                let now_ms = epoch.elapsed().as_secs_f32() * 1000.;
                if !s.axis_lock.accept(axis, now_ms) {
                    cx.stop_propagation();
                    return;
                }
                if axis == Axis::Horizontal {
                    return;
                }
                let base = list_scroll_paint.0.borrow().base_handle.clone();
                let cur = base.offset();
                let cur_y = f32::from(cur.y);
                let max_y = f32::from(base.max_offset().y);
                if (cur_y - s.last_set).abs() > 0.5 {
                    // Moved by something else since the last glide frame: start from here.
                    s.target = None;
                }
                let mut moved = false;
                let direct = match ev.delta {
                    ScrollDelta::Lines(lines) => match classify_lines(lines.y, row_height) {
                        WheelInput::Notch(n) => {
                            let t = notch_target(s.target, cur_y, n, row_height, max_y);
                            if t != cur_y {
                                s.target = Some(t);
                                s.from = cur_y;
                                s.started = Some(Instant::now());
                                s.last_set = cur_y;
                                moved = true;
                            }
                            None
                        }
                        WheelInput::Direct(dy) => Some(dy),
                    },
                    ScrollDelta::Pixels(p) => Some(f32::from(p.y)),
                };
                if let Some(dy) = direct {
                    s.target = None;
                    let y = (cur_y + dy).clamp(-max_y.max(0.), 0.);
                    if y != cur_y {
                        base.set_offset(point(cur.x, px(y)));
                        if let Some(pinned) = &pinned_paint {
                            sync_vertical_offset(pinned, px(y));
                        }
                        s.last_set = y;
                        moved = true;
                    }
                }
                cx.stop_propagation();
                if moved && let Some(owner) = s.owner {
                    cx.notify(owner);
                }
            });
        },
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full()
}

/// Pinned-left column zone rendered between the row-number gutter and the scrollable zone.
pub struct PinnedGridZone<'a> {
    pub header: Div,
    pub rows: UniformList,
    pub list_scroll: &'a UniformListScrollHandle,
    pub width: Pixels,
}

/// Shared layout metrics, scroll handles, gutter configuration, and context menu for [`frame_resolved`].
pub struct GridFrameState<'a> {
    pub metrics: GridMetrics,
    pub scroll_total_width: Pixels,
    pub list_scroll: &'a UniformListScrollHandle,
    pub h_scroll: &'a ScrollHandle,
    pub wheel: &'a WheelGlide,
    pub gutter: RowNumberGutter,
    pub body_menu: Option<BodyMenu>,
    /// Range drags (cells and gutter) of the grid view; `None` for read-only grids.
    pub range_drag: Option<RangeDrag>,
}

/// Range-drag wiring of a grid view: the frame maps the pointer to a cell and autoscrolls.
pub struct RangeDrag {
    /// The grid view whose [`DraggedCellRange`] drags the frame follows.
    pub view: EntityId,
    /// `(data column, width)` of the pinned zone, then of the scroll zone, in display order.
    pub pinned_cols: Vec<(usize, f32)>,
    pub scroll_cols: Vec<(usize, f32)>,
    /// Extends a cell drag to `(display row, data column)` under the (clamped) pointer.
    pub on_cell: CellDragFn,
}

/// Returns `true` when the pinned-left column divider should cast a right-edge scroll shadow.
pub fn should_show_pinned_shadow(pinned_width: f32, scroll_x: f32) -> bool {
    pinned_width > 0.0 && scroll_x < 0.0
}

fn wrap_grid_body(
    id: &'static str,
    rows: UniformList,
    list_scroll: &UniformListScrollHandle,
    body_menu: Option<&BodyMenu>,
) -> AnyElement {
    let rows = rows
        .flex_1()
        .min_h_0()
        .w_full()
        .track_scroll(list_scroll)
        .map(|mut list| {
            list.style().restrict_scroll_to_axis = Some(true);
            list
        });
    match body_menu {
        Some(body_menu) => {
            let menu_fn = body_menu.clone();
            div()
                .id(id)
                .flex_1()
                .min_h_0()
                .w_full()
                .flex()
                .flex_col()
                .context_menu(move |menu, window, cx| menu_fn(menu, window, cx))
                .child(rows)
                .into_any_element()
        }
        None => rows.into_any_element(),
    }
}

/// Density-aware grid frame supporting an optional pinned-left column zone (`PinnedGridZone`)
/// kept vertically locked with `scroll_rows`, plus the fixed `#` row-number gutter and overlay
/// scrollbars. Renders a `1px` `p.border` divider and subtle `4px` right shadow when horizontally
/// scrolled past `0px`.
pub fn frame_resolved(
    cx: &App,
    scroll_header: Div,
    scroll_rows: UniformList,
    pinned: Option<PinnedGridZone<'_>>,
    state: GridFrameState<'_>,
) -> Div {
    let p = palette(cx);
    let font_family = mono_font(cx);
    let GridFrameState {
        metrics,
        scroll_total_width,
        list_scroll,
        h_scroll,
        wheel,
        gutter,
        body_menu,
        range_drag,
    } = state;
    let row_height = metrics.row_height;
    let header_height = metrics.header_height;
    let mono_size = metrics.mono_px;
    let row_num_size = metrics.row_num_px;
    let gutter_w = px(row_number_column_width_with_metrics(
        gutter.start_number,
        gutter.row_count,
        gutter.draft_count,
        metrics,
    ));

    let pinned = pinned.filter(|zone| zone.width > px(0.));
    let pinned_w = pinned.as_ref().map_or(px(0.), |zone| zone.width);
    let pinned_scroll = pinned.as_ref().map(|zone| zone.list_scroll);
    let pinned_shadow = (pinned_w > px(0.)).then(|| {
        let h_scroll_shadow = h_scroll.clone();
        let pinned_w_px = f32::from(pinned_w);
        // Painted after `grid-scroll-x` without a hitbox so it tracks horizontal scroll
        // in real time and never intercepts clicks on scrollable columns.
        canvas(
            |_, _, _| {},
            move |bounds, (), window, _| {
                if should_show_pinned_shadow(pinned_w_px, f32::from(h_scroll_shadow.offset().x)) {
                    let alphas = [0.14_f32, 0.08, 0.035, 0.01];
                    for (dx, alpha) in alphas.into_iter().enumerate() {
                        window.paint_quad(fill(
                            Bounds::new(
                                point(bounds.origin.x + px(dx as f32), bounds.origin.y),
                                size(px(1.), bounds.size.height),
                            ),
                            with_alpha(0x000000, alpha),
                        ));
                    }
                }
            },
        )
        .absolute()
        .top_0()
        .bottom_0()
        .left(gutter_w + pinned_w)
        .w(px(4.))
    });

    let scroll_body = wrap_grid_body("grid-body", scroll_rows, list_scroll, body_menu.as_ref());

    let pinned_zone = pinned.map(|zone| {
        let pinned_body = wrap_grid_body(
            "grid-pinned-body",
            zone.rows,
            zone.list_scroll,
            body_menu.as_ref(),
        );
        let source_scroll = list_scroll.clone();
        let target_scroll = zone.list_scroll.clone();
        // Sync right before `pinned_body` prepaints so `scroll_to_item`, scrollbar drags,
        // and resize clamping applied during `scroll_body` prepaint reflect with zero-frame lag.
        let sync_canvas = canvas(
            move |_bounds, _window, _cx| {
                let source_y = source_scroll.0.borrow().base_handle.offset().y;
                sync_vertical_offset(&target_scroll, source_y);
            },
            |_, (), _, _| {},
        )
        .flex_none()
        .w_0()
        .h_0();

        div()
            .absolute()
            .top_0()
            .left(gutter_w)
            .bottom_0()
            .w(zone.width)
            .overflow_hidden()
            .bg(rgb(p.panel))
            .flex()
            .flex_col()
            .child(zone.header)
            .child(sync_canvas)
            .child(pinned_body)
            .child(
                div()
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .right_0()
                    .w(px(1.))
                    .bg(rgb(p.border)),
            )
    });

    let gutter_bounds = Rc::new(Cell::new(Bounds::<Pixels>::default()));
    let gutter_bounds_prepaint = gutter_bounds.clone();
    let gutter_bounds_click = gutter_bounds;
    let list_scroll_paint = list_scroll.clone();
    let list_scroll_click = list_scroll.clone();

    let RowNumberGutter {
        start_number,
        row_count,
        draft_count,
        row_tone,
        on_click,
        on_drag,
    } = gutter;
    let has_click = on_click.is_some();

    let gutter_font = font(font_family.clone());
    let gutter_canvas = canvas(
        move |bounds, _window, _cx| {
            gutter_bounds_prepaint.set(bounds);
            bounds
        },
        move |bounds, _, window, cx| {
            // Paint after `grid-scroll-x` so `list_scroll` already reflects the current frame.
            let scroll_y = list_scroll_paint.0.borrow().base_handle.offset().y;
            window.paint_quad(fill(bounds, rgb(p.panel)));

            let right_edge = Bounds::new(
                point(bounds.right() - px(1.), bounds.origin.y),
                size(px(1.), bounds.size.height),
            );
            let content_w = (bounds.size.width - px(1.)).max(px(0.));

            // Must stay equal to the uniform_list's visible range (gutter tones exist only there).
            let first = (f32::from(-scroll_y) / row_height).floor().max(0.) as usize;
            let last = ((f32::from(-scroll_y) + f32::from(bounds.size.height)) / row_height)
                .ceil()
                .max(0.) as usize;
            let end = last.min(row_count);

            window.with_content_mask(Some(ContentMask { bounds }), |window| {
                for i in first..end {
                    let y = bounds.origin.y + scroll_y + px(i as f32 * row_height);
                    let row_rect =
                        Bounds::new(point(bounds.origin.x, y), size(content_w, px(row_height)));
                    let tone = match &row_tone {
                        Some(f) => f(i),
                        None => RowTone::Normal,
                    };
                    match tone {
                        RowTone::Normal if row_is_zebra(i) => {
                            window.paint_quad(fill(row_rect, rgb(p.zebra)));
                        }
                        RowTone::Normal => {}
                        RowTone::Selected => {
                            window.paint_quad(fill(row_rect, rgb(p.selected)));
                            window.paint_quad(fill(
                                Bounds::new(point(bounds.origin.x, y), size(px(2.), px(row_height))),
                                rgb(p.accent),
                            ));
                        }
                        RowTone::Draft => {
                            window.paint_quad(fill(row_rect, with_alpha(p.success, 0.13)));
                        }
                        RowTone::Deleted => {
                            window.paint_quad(fill(row_rect, with_alpha(p.danger, 0.13)));
                        }
                    }

                    // Bottom horizontal grid divider matching body rows.
                    window.paint_quad(fill(
                        Bounds::new(
                            point(bounds.origin.x, y + px(row_height - 1.)),
                            size(content_w, px(1.)),
                        ),
                        rgb(p.grid_line),
                    ));

                    let label = row_number_label(i, start_number, draft_count);
                    let text_color: Hsla = match tone {
                        RowTone::Selected => rgb(p.text).into(),
                        RowTone::Draft => rgb(p.success).into(),
                        RowTone::Normal | RowTone::Deleted => rgb(p.muted).into(),
                    };
                    let strikethrough = (tone == RowTone::Deleted).then_some(StrikethroughStyle {
                        thickness: px(1.),
                        color: Some(text_color),
                    });
                    let run = TextRun {
                        len: label.len(),
                        font: gutter_font.clone(),
                        color: text_color,
                        background_color: None,
                        underline: None,
                        strikethrough,
                    };
                    let shaped = window.text_system().shape_line(
                        label.into(),
                        px(row_num_size),
                        &[run],
                        None,
                    );
                    let x = (bounds.origin.x + content_w - px(8.) - shaped.width())
                        .max(bounds.origin.x + px(4.));
                    let _ = shaped.paint(
                        point(x, y),
                        px(row_height),
                        TextAlign::Left,
                        None,
                        window,
                        cx,
                    );
                }
            });

            window.paint_quad(fill(right_edge, rgb(p.border)));
        },
    )
    .size_full();

    let gutter_body = div()
        .id("grid-row-number-gutter")
        .flex_1()
        .min_h_0()
        .w_full()
        .overflow_hidden()
        .when(has_click, |d| d.cursor_pointer())
        .when_some(on_click, move |d, on_click| {
            d.on_mouse_down(MouseButton::Left, move |ev: &MouseDownEvent, window, cx| {
                let bounds = gutter_bounds_click.get();
                let scroll_y = list_scroll_click.0.borrow().base_handle.offset().y;
                let y_in_gutter = f32::from(ev.position.y - bounds.origin.y);
                if let Some(display_index) =
                    gutter_row_at_y(y_in_gutter, f32::from(scroll_y), row_height, row_count)
                {
                    on_click(display_index, ev.modifiers, window, cx);
                }
            })
        })
        .when_some(
            range_drag.as_ref().filter(|_| on_drag.is_some()),
            |d, drag| {
                d.on_drag(
                    DraggedCellRange {
                        view: drag.view,
                        whole_rows: true,
                    },
                    |dragged, _, _, cx| cx.new(|_| dragged.clone()),
                )
            },
        )
        .child(gutter_canvas);

    let range_drag = range_drag.map(|drag| {
        Rc::new(RangeDragCtx {
            drag,
            on_row: on_drag,
            list_scroll: list_scroll.clone(),
            pinned_list_scroll: pinned_scroll.cloned(),
            h_scroll: h_scroll.clone(),
            glide: wheel.0.clone(),
            header_height,
            gutter_w: f32::from(gutter_w),
            pinned_w: f32::from(pinned_w),
            row_height,
            row_count,
        })
    });

    let gutter_column = div()
        .absolute()
        .top_0()
        .left_0()
        .bottom_0()
        .w(gutter_w)
        .flex()
        .flex_col()
        .child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .justify_end()
                .h(px(header_height))
                .w_full()
                .px_2()
                .bg(rgb(p.thead))
                .border_b_1()
                .border_r_1()
                .border_color(rgb(p.border))
                .type_role(TypeRole::ColHeader)
                .text_color(rgb(p.muted))
                .child("#"),
        )
        .child(gutter_body);

    div()
        .size_full()
        .flex()
        .flex_col()
        .font_family(font_family)
        .text_size(px(mono_size))
        .text_color(rgb(p.text))
        .child(
            div()
                .relative()
                .flex_1()
                .min_h_0()
                .w_full()
                .when_some(range_drag, |d, ctx| {
                    d.on_drag_move::<DraggedCellRange>(range_drag_listener(ctx))
                })
                .child(wheel_driver(wheel, list_scroll, pinned_scroll, row_height))
                .child(
                    div().size_full().pl(gutter_w + pinned_w).child(
                        div()
                            .id("grid-scroll-x")
                            .size_full()
                            .overflow_x_scroll()
                            .restrict_scroll_to_axis()
                            .track_scroll(h_scroll)
                            .child(
                                div()
                                    .h_full()
                                    .min_w_full()
                                    .w(scroll_total_width)
                                    .flex()
                                    .flex_col()
                                    .child(scroll_header)
                                    .child(scroll_body),
                            ),
                    ),
                )
                // Rendered after `grid-scroll-x` so the pinned zone and gutter canvas read the
                // updated `list_scroll` vertical offset for the current frame with zero lag.
                .children(pinned_zone)
                .children(pinned_shadow)
                .child(gutter_column)
                .child(
                    div()
                        .absolute()
                        .top(px(header_height))
                        .right_0()
                        .bottom_0()
                        .w(Scrollbar::width())
                        .child(Scrollbar::vertical(list_scroll).viewport_from_layout()),
                ),
        )
        .child(
            div()
                .flex_none()
                .w_full()
                .h(Scrollbar::width())
                .flex()
                .child(
                    div()
                        .flex_none()
                        .w(gutter_w)
                        .h_full()
                        .bg(rgb(p.panel))
                        .border_r_1()
                        .border_color(rgb(p.border)),
                )
                .when(pinned_w > px(0.), |d| {
                    d.child(
                        div()
                            .flex_none()
                            .w(pinned_w)
                            .h_full()
                            .bg(rgb(p.panel))
                            .border_r_1()
                            .border_color(rgb(p.border)),
                    )
                })
                .child(
                    div().flex_1().min_w_0().h_full().child(
                        Scrollbar::horizontal(h_scroll)
                            .mode(ScrollbarMode::Always)
                            .viewport_from_layout(),
                    ),
                ),
        )
}

/// Per-frame state of a grid's range drags: the view's wiring plus the frame geometry.
struct RangeDragCtx {
    drag: RangeDrag,
    on_row: Option<GutterRowDragFn>,
    list_scroll: UniformListScrollHandle,
    pinned_list_scroll: Option<UniformListScrollHandle>,
    h_scroll: ScrollHandle,
    glide: Rc<RefCell<GlideState>>,
    header_height: f32,
    gutter_w: f32,
    pinned_w: f32,
    row_height: f32,
    row_count: usize,
}

impl RangeDragCtx {
    /// Autoscroll step `(dx, dy)` for a pointer at `pos` over the frame `b`: non-zero near or
    /// past the rows' edges (and, for cell drags, the scroll zone's edges).
    fn edge_deltas(&self, whole_rows: bool, b: Bounds<Pixels>, pos: Point<Pixels>) -> (f32, f32) {
        let dy = drag_autoscroll_delta(
            f32::from(pos.y),
            f32::from(b.top()) + self.header_height,
            f32::from(b.bottom()),
            self.row_height,
            self.row_height,
        );
        if whole_rows {
            return (0., dy);
        }
        let dx = drag_autoscroll_delta(
            f32::from(pos.x),
            f32::from(b.left()) + self.gutter_w + self.pinned_w,
            f32::from(b.right() - Scrollbar::width()),
            self.row_height,
            self.row_height,
        );
        (dx, dy)
    }

    /// Scrolls one step toward the pointer; `true` when anything moved.
    fn autoscroll(&self, whole_rows: bool, b: Bounds<Pixels>, pos: Point<Pixels>) -> bool {
        let (dx, dy) = self.edge_deltas(whole_rows, b, pos);
        let mut moved = false;
        if dy != 0. {
            let base = self.list_scroll.0.borrow().base_handle.clone();
            let cur = base.offset();
            let max_y = f32::from(base.max_offset().y).max(0.);
            let y = (f32::from(cur.y) - dy).clamp(-max_y, 0.);
            if y != f32::from(cur.y) {
                base.set_offset(point(cur.x, px(y)));
                if let Some(pinned) = &self.pinned_list_scroll {
                    sync_vertical_offset(pinned, px(y));
                }
                moved = true;
            }
        }
        if dx != 0. {
            let cur = self.h_scroll.offset();
            let max_x = f32::from(self.h_scroll.max_offset().x).max(0.);
            let x = (f32::from(cur.x) - dx).clamp(-max_x, 0.);
            if x != f32::from(cur.x) {
                self.h_scroll.set_offset(point(px(x), cur.y));
                moved = true;
            }
        }
        moved
    }

    /// Moves the drag's focus to the row (gutter drag) or cell under the pointer, clamped into
    /// the body.
    fn extend(
        &self,
        whole_rows: bool,
        b: Bounds<Pixels>,
        pos: Point<Pixels>,
        window: &mut Window,
        cx: &mut App,
    ) {
        let scroll_y = self.list_scroll.0.borrow().base_handle.offset().y;
        let layout = BodyHitLayout {
            pinned_cols: &self.drag.pinned_cols,
            scroll_cols: &self.drag.scroll_cols,
            row_height: self.row_height,
            row_count: self.row_count,
            width: f32::from(b.size.width) - self.gutter_w,
            height: f32::from(b.size.height) - self.header_height,
            scroll_x: f32::from(self.h_scroll.offset().x),
            scroll_y: f32::from(scroll_y),
        };
        let x = f32::from(pos.x - b.left()) - self.gutter_w;
        let y = f32::from(pos.y - b.top()) - self.header_height;
        let Some((row, col)) = cell_at_point(&layout, x, y) else {
            return;
        };
        if !whole_rows {
            (self.drag.on_cell)(row, col, window, cx);
        } else if let Some(on_row) = &self.on_row {
            on_row(row, window, cx);
        }
    }
}

/// Drag-move listener on the grid frame: the drag's focus follows the pointer (clamped into the
/// body), and a pointer near or past an edge starts a per-frame autoscroll (`range_drag_tick`).
fn range_drag_listener(
    ctx: Rc<RangeDragCtx>,
) -> impl Fn(&DragMoveEvent<DraggedCellRange>, &mut Window, &mut App) + 'static {
    move |e, window, cx| {
        let drag = e.drag(cx);
        if drag.view != ctx.drag.view {
            return;
        }
        let whole_rows = drag.whole_rows;
        let (b, pos) = (e.bounds, e.event.position);
        ctx.extend(whole_rows, b, pos, window, cx);
        let (dx, dy) = ctx.edge_deltas(whole_rows, b, pos);
        if (dx != 0. || dy != 0.)
            && !std::mem::replace(&mut ctx.glide.borrow_mut().range_drag_tick, true)
        {
            let ctx = ctx.clone();
            window.on_next_frame(move |window, cx| range_drag_tick(ctx, whole_rows, b, window, cx));
        }
    }
}

/// One autoscroll frame of a range drag: scrolls toward the pointer, extends the focus to the
/// newly revealed row/column, and schedules the next frame until the drag ends, the pointer
/// leaves the edge zone, or the grid cannot scroll further.
fn range_drag_tick(
    ctx: Rc<RangeDragCtx>,
    whole_rows: bool,
    b: Bounds<Pixels>,
    window: &mut Window,
    cx: &mut App,
) {
    let pos = window.mouse_position();
    if !cx.has_active_drag() || !ctx.autoscroll(whole_rows, b, pos) {
        ctx.glide.borrow_mut().range_drag_tick = false;
        return;
    }
    ctx.extend(whole_rows, b, pos, window, cx);
    cx.notify(ctx.drag.view);
    window.on_next_frame(move |window, cx| range_drag_tick(ctx, whole_rows, b, window, cx));
}

/// Footer/pane width threshold below which the `Quick Stats` pill uses compact formatting.
pub const QUICK_STATS_COMPACT_WIDTH_PX: f32 = 720.0;
/// Duration for transient `"Copied"` status feedback in grid footers.
pub const COPIED_FEEDBACK_DELAY: Duration = Duration::from_millis(1800);

/// Resolves the target column for multi-row operations (`selected_cell.col` if valid, otherwise
/// `fallback_col`, then column `0`).
pub fn selection_col_index(
    col_count: usize,
    selected_col: Option<usize>,
    fallback_col: Option<usize>,
) -> Option<usize> {
    selected_col
        .filter(|&c| c < col_count)
        .or_else(|| fallback_col.filter(|&c| c < col_count))
        .or_else(|| (col_count > 0).then_some(0))
}

/// Clickable Quick Stats pill rendered inside `StatusFooter` when 2+ rows are selected.
/// Uses compact formatting below [`QUICK_STATS_COMPACT_WIDTH_PX`] (`720px`), shows the full
/// multi-line breakdown in a tooltip, and copies `format_stats_clipboard` on click.
pub fn quick_stats_pill(
    id: impl Into<ElementId>,
    stats: &SelectionStats,
    footer_width_px: f32,
    p: &Palette,
    mono: SharedString,
    on_copied: impl Fn(&mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let compact = footer_width_px < QUICK_STATS_COMPACT_WIDTH_PX;
    let label = format_stats_pill(stats, compact);
    let tip = format_stats_tooltip(stats);
    let clipboard_text = format_stats_clipboard(stats);
    div()
        .id(id)
        .flex()
        .flex_initial()
        .min_w_0()
        .overflow_hidden()
        .items_center()
        .gap_1()
        .px_2()
        .py(px(1.0))
        .rounded_full()
        .bg(with_alpha(p.accent, 0.12))
        .border_1()
        .border_color(with_alpha(p.accent, 0.30))
        .type_role(TypeRole::Micro)
        .font_family(mono)
        .text_color(rgb(p.text))
        .cursor_pointer()
        .hover(|s| s.bg(with_alpha(p.accent, 0.20)))
        .tooltip(move |window, cx| tooltip_sized(Tooltip::new(tip.clone())).build(window, cx))
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            cx.write_to_clipboard(ClipboardItem::new_string(clipboard_text.clone()));
            on_copied(window, cx);
        })
        .child(div().min_w_0().truncate().child(label))
}

/// Returns `true` when a measured container width changed enough (> 0.5 px) to warrant one
/// follow-up frame for responsive layouts to converge.
pub fn width_probe_changed(prev: Pixels, next: Pixels) -> bool {
    next > px(0.) && (f32::from(next) - f32::from(prev)).abs() > 0.5
}

/// Measures a container's width during prepaint and triggers one follow-up frame when
/// it shifts beyond 0.5 px, so responsive layouts converge without infinite refreshes.
pub fn width_probe<V: 'static>(slot: Rc<Cell<Pixels>>, weak: WeakEntity<V>) -> impl IntoElement {
    canvas(
        move |b, window, _| {
            let next = b.size.width;
            let prev = slot.get();
            slot.set(next);
            if width_probe_changed(prev, next) {
                let weak = weak.clone();
                window.on_next_frame(move |_, cx| {
                    weak.update(cx, |_, cx| cx.notify()).ok();
                });
            }
        },
        |_, _, _, _| {},
    )
    .absolute()
    .size_full()
}

/// Single-zone [`GridMetrics`]-aware grid frame wrapper for read-only secondary grids.
#[allow(clippy::too_many_arguments)]
pub fn frame_with_metrics(
    cx: &App,
    metrics: GridMetrics,
    header: Div,
    rows: UniformList,
    widths: &[Pixels],
    list_scroll: &UniformListScrollHandle,
    h_scroll: &ScrollHandle,
    wheel: &WheelGlide,
    gutter: RowNumberGutter,
    body_menu: Option<BodyMenu>,
) -> Div {
    frame_resolved(
        cx,
        header,
        rows,
        None,
        GridFrameState {
            metrics,
            scroll_total_width: widths.iter().copied().sum(),
            list_scroll,
            h_scroll,
            wheel,
            gutter,
            body_menu,
            range_drag: None,
        },
    )
}

/// Events emitted by [`ColumnsPopover`] for its host view (`TableView`, `QueryView`, `ResultGrid`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ColumnsPopoverEvent {
    ToggleVisible(String),
    TogglePin(String),
    MoveColumnUp(String),
    MoveColumnDown(String),
    ShowAll,
    PinPrimaryKeys,
    HideAllNullOnPage,
    ResetLayout,
    JumpToColumn(usize),
}

/// Snapshot of a single column displayed inside [`ColumnsPopover`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColumnPopoverItem {
    pub index: usize,
    pub name: String,
    pub data_type: String,
    pub is_primary_key: bool,
    pub visible: bool,
    pub pinned: bool,
}

/// Builds a [`ColumnPopoverItem`] list ordered to match the grid (`prefs.pinned` first, then
/// `prefs.order` and remaining schema columns) with resolved visibility and pin state.
pub fn column_popover_items(
    columns: &[ColumnInfo],
    prefs: &ColumnLayoutPrefs,
    resolved: &ResolvedColumns,
) -> Vec<ColumnPopoverItem> {
    let mut placed = vec![false; columns.len()];
    let mut ordered_indices = Vec::with_capacity(columns.len());

    for name in &prefs.pinned {
        if let Some((index, _)) = columns
            .iter()
            .enumerate()
            .find(|(i, col)| !placed[*i] && col.name == *name)
        {
            placed[index] = true;
            ordered_indices.push(index);
        }
    }
    for name in &prefs.order {
        if let Some((index, _)) = columns
            .iter()
            .enumerate()
            .find(|(i, col)| !placed[*i] && col.name == *name)
        {
            placed[index] = true;
            ordered_indices.push(index);
        }
    }
    for (index, &is_placed) in placed.iter().enumerate() {
        if !is_placed {
            ordered_indices.push(index);
        }
    }

    ordered_indices
        .into_iter()
        .map(|index| {
            let col = &columns[index];
            let visible = resolved.pinned_indices.contains(&index)
                || resolved.scroll_indices.contains(&index);
            let pinned = prefs.pinned.iter().any(|p| p == &col.name);
            ColumnPopoverItem {
                index,
                name: col.name.clone(),
                data_type: col.data_type.clone(),
                is_primary_key: col.is_primary_key,
                visible,
                pinned,
            }
        })
        .collect()
}

/// Returns `(can_move_up, can_move_down)` for row `idx` within its pinned/unpinned zone,
/// disabling both when a search filter is active.
fn popover_row_move_bounds(
    items: &[ColumnPopoverItem],
    idx: usize,
    search_active: bool,
) -> (bool, bool) {
    if search_active {
        return (false, false);
    }
    let Some(item) = items.get(idx) else {
        return (false, false);
    };
    let can_up = items[..idx].iter().any(|other| other.pinned == item.pinned);
    let can_down = items[idx + 1..]
        .iter()
        .any(|other| other.pinned == item.pinned);
    (can_up, can_down)
}

/// Pure case-insensitive substring filter over `items`, returning matching indices into `items`.
pub fn filter_popover_columns(items: &[ColumnPopoverItem], query: &str) -> Vec<usize> {
    let needle = query.trim().to_lowercase();
    items
        .iter()
        .enumerate()
        .filter(|(_, item)| needle.is_empty() || item.name.to_lowercase().contains(&needle))
        .map(|(idx, _)| idx)
        .collect()
}

/// Reusable `300px` Columns search / show-hide / pin / jump popover view.
pub struct ColumnsPopover {
    search_input: Entity<InputState>,
    items: Vec<ColumnPopoverItem>,
    list_scroll: ScrollHandle,
    _subscription: Subscription,
}

impl EventEmitter<ColumnsPopoverEvent> for ColumnsPopover {}

impl Focusable for ColumnsPopover {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.search_input.focus_handle(cx)
    }
}

impl ColumnsPopover {
    /// Creates a new `ColumnsPopover` initialized with `items` and an empty search field.
    pub fn new(items: Vec<ColumnPopoverItem>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(tr("Find column…"))
                .clean_on_escape()
        });
        let subscription = cx.subscribe(
            &search_input,
            |this: &mut Self, _, event: &InputEvent, cx| match event {
                InputEvent::Change => {
                    this.list_scroll.set_offset(point(px(0.), px(0.)));
                    cx.notify();
                }
                InputEvent::PressEnter { .. } => {
                    if let Some(&first_idx) = this.filtered_indices(cx).first()
                        && let Some(item) = this.items.get(first_idx)
                    {
                        cx.emit(ColumnsPopoverEvent::JumpToColumn(item.index));
                    }
                }
                _ => {}
            },
        );
        Self {
            search_input,
            items,
            list_scroll: ScrollHandle::new(),
            _subscription: subscription,
        }
    }

    /// Replaces the displayed column snapshot (for example after toggling visibility or pins).
    pub fn set_columns(&mut self, items: Vec<ColumnPopoverItem>, cx: &mut Context<Self>) {
        self.items = items;
        cx.notify();
    }

    /// Clears the column search input.
    pub fn clear_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.search_input
            .update(cx, |input, cx| input.set_value("", window, cx));
    }

    /// Indices into `self.items` matching the current search input.
    pub fn filtered_indices(&self, cx: &App) -> Vec<usize> {
        let query = self.search_input.read(cx).value();
        filter_popover_columns(&self.items, &query)
    }
}

impl Render for ColumnsPopover {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette(cx);
        let mono = mono_font(cx);
        let total_count = self.items.len();
        let visible_count = self.items.iter().filter(|item| item.visible).count();
        let pinned_count = self.items.iter().filter(|item| item.pinned).count();
        let has_pk = self.items.iter().any(|item| item.is_primary_key);
        let query = self.search_input.read(cx).value();
        let search_active = !query.trim().is_empty();
        let filtered = filter_popover_columns(&self.items, &query);

        let quick_btn = |id: &'static str,
                         label: &'static str,
                         tip: &'static str,
                         disabled: bool,
                         event: ColumnsPopoverEvent| {
            MantaButton::new(id)
                .label(label)
                .ghost()
                .disabled(disabled)
                .tooltip(tip)
                .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                    cx.emit(event.clone());
                }))
        };

        let quick_bar = div()
            .flex()
            .items_center()
            .justify_between()
            .gap_1()
            .pb_1()
            .border_b_1()
            .border_color(rgb(p.border))
            .child(quick_btn(
                "cols-pop-show-all",
                tr("Show All"),
                tr("Show all columns"),
                visible_count == total_count,
                ColumnsPopoverEvent::ShowAll,
            ))
            .child(quick_btn(
                "cols-pop-pin-pk",
                tr("Pin PK"),
                tr("Pin primary key columns to left"),
                !has_pk,
                ColumnsPopoverEvent::PinPrimaryKeys,
            ))
            .child(quick_btn(
                "cols-pop-hide-null",
                tr("Hide NULL"),
                tr("Hide columns that are all NULL on this page"),
                visible_count <= 1,
                ColumnsPopoverEvent::HideAllNullOnPage,
            ))
            .child(quick_btn(
                "cols-pop-reset",
                tr("Reset"),
                tr("Reset column widths, order, pins, and visibility"),
                false,
                ColumnsPopoverEvent::ResetLayout,
            ));

        let list = div()
            .id("columns-popover-list")
            .max_h(px(COLUMNS_POPOVER_LIST_MAX_HEIGHT))
            .overflow_y_scroll()
            .track_scroll(&self.list_scroll)
            .flex()
            .flex_col()
            .gap_0p5()
            .when(filtered.is_empty(), |d| {
                d.child(
                    div()
                        .px_2()
                        .py_4()
                        .type_role(TypeRole::Secondary)
                        .text_center()
                        .text_color(rgb(p.muted))
                        .child(tr("No matching columns")),
                )
            })
            .children(filtered.into_iter().map(|idx| {
                let item = &self.items[idx];
                let col_idx = item.index;
                let col_name_vis = item.name.clone();
                let col_name_up = item.name.clone();
                let col_name_down = item.name.clone();
                let col_name_pin = item.name.clone();
                let disable_hide = item.visible && visible_count <= 1;
                let pinned = item.pinned;
                let visible = item.visible;
                let (can_up, can_down) =
                    popover_row_move_bounds(&self.items, idx, search_active);
                let up_tip = if search_active {
                    tr("Clear search to reorder")
                } else {
                    tr("Move column up")
                };
                let down_tip = if search_active {
                    tr("Clear search to reorder")
                } else {
                    tr("Move column down")
                };
                let pin_tip = if pinned {
                    tr("Unpin from left")
                } else {
                    tr("Pin to left")
                };

                div()
                    .id(("col-pop-row", col_idx))
                    .flex()
                    .items_center()
                    .gap_1()
                    .px_1p5()
                    .py_1()
                    .corner_sm()
                    .hover(|s| s.bg(rgb(p.hover)))
                    .child(
                        checkbox_sized(Checkbox::new(("col-vis-cb", col_idx)))
                            .accessibility_label(item.name.clone())
                            .checked(visible)
                            .disabled(disable_hide)
                            .on_change(cx.listener(move |_, _, _, cx| {
                                cx.emit(ColumnsPopoverEvent::ToggleVisible(col_name_vis.clone()));
                            })),
                    )
                    .child(
                        div()
                            .id(("col-jump", col_idx))
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .cursor_pointer()
                            .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                                cx.emit(ColumnsPopoverEvent::JumpToColumn(col_idx));
                            }))
                            .when(item.is_primary_key, |d| {
                                d.child(
                                    Icon::new(IconName::Key)
                                        .size(px(GRID_KEY_ICON_PX))
                                        .flex_none()
                                        .text_color(rgb(p.warning)),
                                )
                            })
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .type_role(TypeRole::Body)
                                    .font_family(mono.clone())
                                    .when(!visible, |d| d.text_color(rgb(p.muted)))
                                    .child(item.name.clone()),
                            )
                            .when(!item.data_type.is_empty(), |d| {
                                d.child(
                                    div()
                                        .flex_none()
                                        .max_w(ui_rem(56.))
                                        .truncate()
                                        .type_role(TypeRole::Micro)
                                        .font_weight(FontWeight::NORMAL)
                                        .text_color(rgb(p.muted))
                                        .child(item.data_type.to_lowercase()),
                                )
                            }),
                    )
                    .child(
                        MantaButton::new(("col-up-btn", col_idx))
                            .icon(Icon::new(IconName::ArrowUp))
                            .ghost()
                            .size(ButtonSize::Icon)
                            .disabled(!can_up)
                            .tooltip(up_tip)
                            .accessibility_label(up_tip)
                            .text_color(rgb(p.muted))
                            .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                                cx.stop_propagation();
                                cx.emit(ColumnsPopoverEvent::MoveColumnUp(col_name_up.clone()));
                            })),
                    )
                    .child(
                        MantaButton::new(("col-down-btn", col_idx))
                            .icon(Icon::new(IconName::ArrowDown))
                            .ghost()
                            .size(ButtonSize::Icon)
                            .disabled(!can_down)
                            .tooltip(down_tip)
                            .accessibility_label(down_tip)
                            .text_color(rgb(p.muted))
                            .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                                cx.stop_propagation();
                                cx.emit(ColumnsPopoverEvent::MoveColumnDown(
                                    col_name_down.clone(),
                                ));
                            })),
                    )
                    .child(
                        MantaButton::new(("col-pin-btn", col_idx))
                            .icon(Icon::new(IconName::Pin))
                            .ghost()
                            .size(ButtonSize::Icon)
                            .tooltip(pin_tip)
                            .accessibility_label(pin_tip)
                            .text_color(rgb(if pinned { p.accent } else { p.muted }))
                            .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                                cx.stop_propagation();
                                cx.emit(ColumnsPopoverEvent::TogglePin(col_name_pin.clone()));
                            })),
                    )
            }));

        div()
            .w(ui_rem(COLUMNS_POPOVER_WIDTH))
            .flex()
            .flex_col()
            .gap_1p5()
            .child(
                Input::new(&self.search_input)
                    .manta_input(InputSize::Regular)
                    .cleanable(true)
                    .prefix(Icon::new(IconName::Search).size_3p5()),
            )
            .child(quick_bar)
            .child(list)
            .child(
                div()
                    .pt_1()
                    .border_t_1()
                    .border_color(rgb(p.border))
                    .flex()
                    .items_center()
                    .justify_between()
                    .type_role(TypeRole::Secondary)
                    .text_color(rgb(p.muted))
                    .child(trf!("{visible} of {total} visible", visible = visible_count, total = total_count))
                    .when(pinned_count > 0, |d| {
                        d.child(trf!("{n} pinned", n = pinned_count))
                    }),
            )
    }
}

#[cfg(test)]
mod tests {
    use manta_app::grid::{
        GRID_MAX_COL_PX, GRID_RESIZE_MAX_COL_PX, GRID_RESIZE_MIN_COL_PX, resolve_columns,
    };
    use manta_app::table_prefs::ColumnLayoutPrefs;
    use manta_core::driver::{ColumnInfo, QueryResult, Value};

    use super::{
        BodyHitLayout, ColumnPopoverItem, auto_fit_column_width_with_metrics, cell_at_point,
        column_popover_items, drag_autoscroll_delta, drag_resized_width, drop_inserts_after,
        filter_popover_columns, popover_row_move_bounds, should_show_pinned_shadow,
    };

    /// Pinned cols 4 (50px), 0 (30px); scroll cols 1, 2, 3 (100px each); 20px rows; 100 rows;
    /// 200x200 visible body.
    fn hit_layout<'a>(
        pinned: &'a [(usize, f32)],
        scroll: &'a [(usize, f32)],
        scroll_x: f32,
        scroll_y: f32,
    ) -> BodyHitLayout<'a> {
        BodyHitLayout {
            pinned_cols: pinned,
            scroll_cols: scroll,
            row_height: 20.,
            row_count: 100,
            width: 200.,
            height: 200.,
            scroll_x,
            scroll_y,
        }
    }

    const PINNED: [(usize, f32); 2] = [(4, 50.), (0, 30.)];
    const SCROLL: [(usize, f32); 3] = [(1, 100.), (2, 100.), (3, 100.)];

    #[test]
    fn cell_at_point_inside_pinned_zone() {
        let l = hit_layout(&PINNED, &SCROLL, -150., -40.);
        assert_eq!(cell_at_point(&l, 10., 5.), Some((2, 4)));
        // Pinned columns ignore the horizontal scroll.
        assert_eq!(cell_at_point(&l, 60., 25.), Some((3, 0)));
    }

    #[test]
    fn cell_at_point_inside_scroll_zone_with_offset() {
        let l = hit_layout(&PINNED, &SCROLL, 0., 0.);
        assert_eq!(cell_at_point(&l, 81., 0.), Some((0, 1)));
        assert_eq!(cell_at_point(&l, 181., 39.), Some((1, 2)));
        // Scrolled 150px: x 81 lands 151px into the scroll content -> col 2.
        let l = hit_layout(&PINNED, &SCROLL, -150., 0.);
        assert_eq!(cell_at_point(&l, 81., 0.), Some((0, 2)));
        assert_eq!(cell_at_point(&l, 190., 0.), Some((0, 3)));
    }

    #[test]
    fn cell_at_point_clamps_vertically() {
        let l = hit_layout(&PINNED, &SCROLL, 0., -400.);
        // Above the rows: first visible row (20); below: last visible row (29).
        assert_eq!(cell_at_point(&l, 10., -50.), Some((20, 4)));
        assert_eq!(cell_at_point(&l, 10., 500.), Some((29, 4)));
        // Short content: below the last row clamps to the last row.
        let short = BodyHitLayout {
            row_count: 3,
            ..hit_layout(&PINNED, &SCROLL, 0., 0.)
        };
        assert_eq!(cell_at_point(&short, 10., 150.), Some((2, 4)));
    }

    #[test]
    fn cell_at_point_clamps_horizontally() {
        let l = hit_layout(&PINNED, &SCROLL, -150., 0.);
        // Left of the body: first pinned column.
        assert_eq!(cell_at_point(&l, -30., 0.), Some((0, 4)));
        // Right of the body: last visible scroll column.
        assert_eq!(cell_at_point(&l, 900., 0.), Some((0, 3)));
        // No pinned zone: left of the body is the first visible scroll column.
        let l = hit_layout(&[], &SCROLL, -150., 0.);
        assert_eq!(cell_at_point(&l, -30., 0.), Some((0, 2)));
        // Content narrower than the viewport: past the last column is the last column.
        let narrow = [(1, 40.)];
        let l = hit_layout(&PINNED, &narrow, 0., 0.);
        assert_eq!(cell_at_point(&l, 190., 0.), Some((0, 1)));
    }

    #[test]
    fn cell_at_point_empty_grid() {
        let l = hit_layout(&[], &[], 0., 0.);
        assert_eq!(cell_at_point(&l, 10., 10.), None);
        let no_rows = BodyHitLayout {
            row_count: 0,
            ..hit_layout(&PINNED, &SCROLL, 0., 0.)
        };
        assert_eq!(cell_at_point(&no_rows, 10., 10.), None);
    }

    #[test]
    fn drag_autoscroll_delta_edges() {
        assert_eq!(drag_autoscroll_delta(50.0, 0.0, 100.0, 16.0, 24.0), 0.0);
        assert!(drag_autoscroll_delta(-10.0, 0.0, 100.0, 16.0, 24.0) < 0.0);
        assert!(drag_autoscroll_delta(110.0, 0.0, 100.0, 16.0, 24.0) > 0.0);
        assert_eq!(
            drag_autoscroll_delta(10_000.0, 0.0, 100.0, 16.0, 24.0),
            24.0
        );
    }

    fn col(name: &str, data_type: &str, pk: bool) -> ColumnInfo {
        ColumnInfo {
            name: name.to_string(),
            data_type: data_type.to_string(),
            nullable: !pk,
            is_primary_key: pk,
            default_value: None,
            is_auto_generated: false,
            origin: None,
            is_generated: false,
            on_update_expr: None,
            enum_values: Vec::new(),
        }
    }

    #[test]
    fn auto_fit_column_width_clamps_to_resize_bounds() {
        use manta_app::ui::tokens::{DEFAULT_MONO_FONT_SIZE, GridDensity};

        let m = GridDensity::Standard.metrics(DEFAULT_MONO_FONT_SIZE, 1.0);
        let short_res = QueryResult {
            columns: vec![col("x", "", false)],
            rows: vec![vec![Value::Text("1".into())]],
            ..Default::default()
        };
        let short_w = auto_fit_column_width_with_metrics(&short_res, 0, m);
        assert!(
            short_w >= GRID_RESIZE_MIN_COL_PX,
            "expected >= {GRID_RESIZE_MIN_COL_PX}, got {short_w}"
        );
        assert_eq!(short_w, GRID_RESIZE_MIN_COL_PX);

        let empty_res = QueryResult {
            columns: vec![col("a", "", false)],
            rows: vec![],
            ..Default::default()
        };
        assert!(auto_fit_column_width_with_metrics(&empty_res, 0, m) >= GRID_RESIZE_MIN_COL_PX);

        // Scans past WIDTH_SAMPLE (50 rows) and scales above GRID_MAX_COL_PX (320px).
        let mut rows: Vec<Vec<Value>> = (0..55)
            .map(|_| vec![Value::Text("ok".into())])
            .collect();
        rows.push(vec![Value::Text("w".repeat(60))]);
        let medium_res = QueryResult {
            columns: vec![col("note", "text", false)],
            rows,
            ..Default::default()
        };
        let medium_w = auto_fit_column_width_with_metrics(&medium_res, 0, m);
        assert!(
            medium_w > GRID_MAX_COL_PX && medium_w < GRID_RESIZE_MAX_COL_PX,
            "expected 320 < w < 640, got {medium_w}"
        );

        let long_res = QueryResult {
            columns: vec![col("body", "text", false)],
            rows: vec![vec![Value::Text("x".repeat(120))]],
            ..Default::default()
        };
        let long_w = auto_fit_column_width_with_metrics(&long_res, 0, m);
        assert!(long_w > GRID_MAX_COL_PX);
        assert_eq!(long_w, GRID_RESIZE_MAX_COL_PX);

        // Out-of-bounds column falls back to minimum width.
        assert_eq!(
            auto_fit_column_width_with_metrics(&long_res, 99, m),
            GRID_RESIZE_MIN_COL_PX
        );
    }

    #[test]
    fn columns_popover_filter_matches_case_insensitively() {
        let items = vec![
            ColumnPopoverItem {
                index: 0,
                name: "id".into(),
                data_type: "integer".into(),
                is_primary_key: true,
                visible: true,
                pinned: false,
            },
            ColumnPopoverItem {
                index: 1,
                name: "customer_Email".into(),
                data_type: "text".into(),
                is_primary_key: false,
                visible: true,
                pinned: false,
            },
            ColumnPopoverItem {
                index: 2,
                name: "total".into(),
                data_type: "numeric".into(),
                is_primary_key: false,
                visible: true,
                pinned: false,
            },
        ];

        assert_eq!(filter_popover_columns(&items, "email"), vec![1]);
        assert_eq!(filter_popover_columns(&items, "EMAIL"), vec![1]);
        assert_eq!(filter_popover_columns(&items, "  CuStOmEr_e "), vec![1]);
        assert_eq!(filter_popover_columns(&items, ""), vec![0, 1, 2]);
        assert!(filter_popover_columns(&items, "nonexistent").is_empty());
    }

    #[test]
    fn column_popover_items_tracks_resolved_visibility_and_pins() {
        let columns = vec![
            col("id", "integer", true),
            col("email", "text", false),
            col("notes", "text", false),
        ];
        let prefs = ColumnLayoutPrefs {
            widths: Default::default(),
            pinned: vec!["id".into()],
            hidden: vec!["notes".into()],
            ..Default::default()
        };
        let resolved = resolve_columns(&columns, &[80.0, 140.0, 140.0], &prefs, 1200.0, 44.0);
        let items = column_popover_items(&columns, &prefs, &resolved);
        assert_eq!(items.len(), 3);
        assert!(items[0].is_primary_key);
        assert!(items[0].visible);
        assert!(items[0].pinned);
        assert!(items[1].visible);
        assert!(!items[1].pinned);
        assert!(!items[2].visible);
    }

    #[test]
    fn pinned_shadow_shows_only_with_pinned_columns_and_negative_scroll_x() {
        assert!(!should_show_pinned_shadow(0.0, -24.0));
        assert!(!should_show_pinned_shadow(120.0, 0.0));
        assert!(!should_show_pinned_shadow(120.0, -0.0));
        assert!(should_show_pinned_shadow(120.0, -1.0));
    }

    #[test]
    fn drag_resize_width_clamps_and_tracks_movement_threshold() {
        assert_eq!(drag_resized_width(120.0, 200.0, 200.5), (120.5, false));
        assert_eq!(drag_resized_width(120.0, 200.0, 240.0), (160.0, true));
        assert_eq!(
            drag_resized_width(120.0, 200.0, -500.0),
            (GRID_RESIZE_MIN_COL_PX, true)
        );
        assert_eq!(
            drag_resized_width(120.0, 200.0, 1200.0),
            (GRID_RESIZE_MAX_COL_PX, true)
        );
    }

    #[test]
    fn column_drop_side_splits_header_at_midpoint() {
        assert!(!drop_inserts_after(100.0, 100.0, 80.0));
        assert!(!drop_inserts_after(139.9, 100.0, 80.0));
        assert!(!drop_inserts_after(140.0, 100.0, 80.0));
        assert!(drop_inserts_after(140.1, 100.0, 80.0));
        assert!(drop_inserts_after(180.0, 100.0, 80.0));
    }

    #[test]
    fn column_popover_items_matches_visual_order_and_move_bounds() {
        let columns = vec![
            col("id", "integer", true),
            col("email", "text", false),
            col("status", "text", false),
            col("notes", "text", false),
        ];
        let prefs = ColumnLayoutPrefs {
            widths: Default::default(),
            pinned: vec!["status".into(), "id".into()],
            hidden: vec!["notes".into()],
            order: vec!["notes".into(), "email".into()],
        };
        let resolved =
            resolve_columns(&columns, &[80.0, 140.0, 100.0, 140.0], &prefs, 1200.0, 44.0);
        let items = column_popover_items(&columns, &prefs, &resolved);
        let names: Vec<&str> = items.iter().map(|i| i.name.as_str()).collect();
        let indices: Vec<usize> = items.iter().map(|i| i.index).collect();
        assert_eq!(names, vec!["status", "id", "notes", "email"]);
        assert_eq!(indices, vec![2, 0, 3, 1]);

        assert_eq!(popover_row_move_bounds(&items, 0, false), (false, true));
        assert_eq!(popover_row_move_bounds(&items, 1, false), (true, false));
        assert_eq!(popover_row_move_bounds(&items, 2, false), (false, true));
        assert_eq!(popover_row_move_bounds(&items, 3, false), (true, false));

        for idx in 0..items.len() {
            assert_eq!(popover_row_move_bounds(&items, idx, true), (false, false));
        }
    }

    #[test]
    fn column_widths_and_auto_fit_scale_with_grid_metrics() {
        use manta_app::ui::tokens::GridDensity;

        let res = QueryResult {
            columns: vec![col("description", "varchar", false)],
            rows: vec![vec![Value::Text("x".repeat(28))]],
            ..Default::default()
        };
        let m13 = GridDensity::Standard.metrics(13.0, 1.0);
        let m18 = GridDensity::Standard.metrics(18.0, 1.0);
        let w13 = f32::from(super::column_widths_with_metrics(&res, m13)[0]);
        let w18 = f32::from(super::column_widths_with_metrics(&res, m18)[0]);
        assert!(w18 > w13, "expected 18px mono width {w18} > 13px {w13}");

        let fit13 = super::auto_fit_column_width_with_metrics(&res, 0, m13);
        let fit18 = super::auto_fit_column_width_with_metrics(&res, 0, m18);
        assert!(fit18 > fit13, "expected 18px fit {fit18} > 13px {fit13}");
    }
}
