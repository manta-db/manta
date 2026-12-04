//! Grid rendering shared by the Table tab's data grid and the Query editor's results: column
//! sizing, header and body cells, and the frame that scrolls virtualized rows vertically and
//! the whole grid sideways, with scrollbar overlays.
//!
//! Style (spec §5.2): `thead` header with name, muted type and a key icon on primary keys;
//! zebra rows; cells in the mono font with numbers right-aligned and NULL italic muted;
//! staged cells get the accent tint with an inset border; the selected row is `selected`.

use std::cell::{Cell, RefCell};
use std::ops::Range;
use std::rc::Rc;
use std::time::Instant;

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::component::menu::{ContextMenuExt as _, PopupMenu};
use gpui_kit::component::scroll::{Scrollbar, ScrollbarMode};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use manta_app::grid::{
    CellKind, ColumnSpan, GRID_KEY_ICON_PX, GRID_TYPE_CHAR_PX, cell_preview, cell_style_kind, column_width,
    gutter_row_at_y, header_name_budget, row_is_zebra, row_number_column_width, row_number_label,
    visible_columns,
};
use manta_app::grid_scroll::{
    AXIS_LOCK_MS, Axis, AxisLock, WheelInput, classify_lines, event_axis, glide_offset, notch_target,
};
use manta_app::rich_value::{DetectedImage, RichKind, detect_image_format};
use manta_app::ui::theme_runtime::{mono_font, palette, with_alpha};
use manta_app::ui::tokens::Palette;
use manta_core::driver::{ColumnInfo, QueryResult, Value};

pub const ROW_HEIGHT: f32 = 28.;
/// Grid text size (spec: mono 11.5px).
pub const MONO_SIZE: f32 = 11.5;
/// Size of the column type next to its name.
const TYPE_SIZE: f32 = 10.;
/// Rows sampled when sizing columns.
const WIDTH_SAMPLE: usize = 50;

/// Builds the context menu of the grid body when it opens.
pub type BodyMenu = Rc<dyn Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu>;

/// Column widths fitted to the header (name, type and icons) and a sample of the cells.
pub fn column_widths(result: &QueryResult) -> Vec<Pixels> {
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
            px(column_width(&column.name, &column.data_type, widest))
        })
        .collect()
}

/// Header cell of column `c`, left-aligned: key icon when `pk`, the name, the type in muted
/// text, and the `sort` arrow at the end. When space is short the type is truncated first,
/// then the name (it gets a fixed budget, see [`header_name_budget`]); the icons never shrink.
pub fn header_cell(
    p: &Palette,
    c: usize,
    width: Pixels,
    column: &ColumnInfo,
    pk: bool,
    sort: Option<(IconName, Option<usize>)>,
) -> Stateful<Div> {
    let has_type = !column.data_type.is_empty();
    let rank = sort.and_then(|(_, rank)| rank);
    let name_budget = header_name_budget(f32::from(width), pk, sort.is_some(), has_type)
        - if rank.is_some() { GRID_TYPE_CHAR_PX } else { 0. };
    div()
        .id(("grid-th", c))
        .flex()
        .flex_none()
        .items_center()
        .gap_1p5()
        .w(width)
        .h_full()
        .px_2p5()
        .overflow_hidden()
        .border_r_1()
        .border_color(rgb(p.grid_line))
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
                .font_weight(FontWeight::MEDIUM)
                .child(column.name.clone()),
        )
        .when(has_type, |d| {
            d.child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(px(TYPE_SIZE))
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
                        d.child(div().text_size(px(TYPE_SIZE)).child(n.to_string()))
                    }),
            )
        })
}

pub fn header_row(p: &Palette, cells: impl IntoIterator<Item = impl IntoElement>) -> Div {
    div()
        .flex()
        .flex_none()
        .h(px(ROW_HEIGHT))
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

/// Body row `index`: `selected` fill, else zebra on odd rows and `hover` under the pointer.
pub fn body_row(p: &Palette, index: usize, selected: bool) -> Div {
    body_row_with_tone(
        p,
        index,
        if selected {
            RowTone::Selected
        } else {
            RowTone::Normal
        },
    )
}

/// Body row `index` styled according to [`RowTone`].
pub fn body_row_with_tone(p: &Palette, index: usize, tone: RowTone) -> Div {
    let row = div()
        .group("grid-row")
        .relative()
        .flex()
        .h(px(ROW_HEIGHT))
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
        .rounded(px(3.))
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .text_size(px(11.))
        .text_color(rgb(p.muted))
        .opacity(0.45)
        .group_hover("grid-row", |s| s.opacity(1.0))
        .hover(move |s| s.text_color(rgb(accent)).bg(with_alpha(accent, 0.14)))
        .tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
        .child("→")
}

/// Body cell holding `value` (numbers right-aligned; optional conditional highlight tint
/// beneath staged-edit tint and inset border; 2px focused cell outline on top). Add the
/// content with [`cell_value`], [`rich_cell_value`], or an editor; `id` must be unique
/// within the grid.
pub fn body_cell(
    p: &Palette,
    id: usize,
    width: Pixels,
    value: &Value,
    staged: bool,
    selected_cell: bool,
    highlight_bg: Option<(u32, f32)>,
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
        .px_2p5()
        .border_r_1()
        .border_color(rgb(p.grid_line))
        .when_some(highlight_bg, |d, (color, alpha)| {
            d.bg(with_alpha(color, alpha))
        })
        .when(cell_style_kind(value, staged) == CellKind::Staged, |d| {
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
        .when(selected_cell, |d| {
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
                    .rounded(px(4.))
                    .bg(with_alpha(p.accent, 0.12))
                    .border_1()
                    .border_color(with_alpha(p.accent, 0.25))
                    .text_size(px(10.5))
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
                    .rounded(px(4.))
                    .bg(with_alpha(p.muted, 0.14))
                    .border_1()
                    .border_color(rgb(p.border))
                    .text_size(px(10.5))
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
        .rounded(px(3.))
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
        .tooltip(move |window, cx| Tooltip::new(tooltip).build(window, cx))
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

/// Rows `range` of `result`, without any interaction; only the columns in view of `h_scroll`
/// are built.
pub fn read_only_rows(
    p: &Palette,
    result: &QueryResult,
    widths: &[Pixels],
    range: Range<usize>,
    h_scroll: &ScrollHandle,
    window: &Window,
) -> Vec<AnyElement> {
    read_only_rows_with(p, result, widths, range, h_scroll, window, |_, _, cell| {
        cell.into_any_element()
    })
}

/// Rows `range` of `result`, passing each body cell through `decorate(row, col, cell)`.
pub fn read_only_rows_with(
    p: &Palette,
    result: &QueryResult,
    widths: &[Pixels],
    range: Range<usize>,
    h_scroll: &ScrollHandle,
    window: &Window,
    mut decorate: impl FnMut(usize, usize, Stateful<Div>) -> AnyElement,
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
                    let cell = body_cell(p, r * columns + c, widths[c], value, false, false, None)
                        .child(cell_value(p, value, false));
                    decorate(r, c, cell)
                });
            Some(spanned_row(body_row(p, r, false), &span, cells).into_any_element())
        })
        .collect()
}

type GutterRowToneFn = Box<dyn Fn(usize) -> RowTone>;
type GutterRowClickFn = Box<dyn Fn(usize, Modifiers, &mut Window, &mut App)>;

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
}

/// Captures every wheel event over the grid (body and gutter): notches glide 3 rows with
/// ease-out, other vertical deltas apply directly, horizontal ones pass to `grid-scroll-x`, and
/// the axis lock drops off-axis events within one gesture. Drawn first, so it prepaints (and
/// sets the glide offset) before the list.
fn wheel_driver(wheel: &WheelGlide, list_scroll: &UniformListScrollHandle) -> impl IntoElement {
    let state = wheel.0.clone();
    let state_paint = wheel.0.clone();
    let list_scroll = list_scroll.clone();
    let list_scroll_paint = list_scroll.clone();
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
                    s.last_set = y;
                    if done {
                        s.target = None;
                    } else {
                        window.request_animation_frame();
                    }
                }
            }
            hitbox
        },
        move |_, hitbox, window, _cx| {
            window.on_mouse_event(move |ev: &ScrollEvent, phase, window, cx| {
                if phase != DispatchPhase::Capture || !hitbox.should_handle_scroll(window) {
                    return;
                }
                let d = ev.delta.pixel_delta(px(ROW_HEIGHT));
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
                    ScrollDelta::Lines(lines) => match classify_lines(lines.y, ROW_HEIGHT) {
                        WheelInput::Notch(n) => {
                            let t = notch_target(s.target, cur_y, n, ROW_HEIGHT, max_y);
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

/// `header` above the virtualized `rows`, in the mono font, with a fixed left `#` row-number
/// gutter column that stays pinned during horizontal scrolling and tracks `list_scroll`
/// vertically in lockstep. The horizontal scrollbar sits in its own strip below the scrollable
/// columns and stays visible whenever the columns overflow. With `body_menu`, a right-click
/// under the header opens the menu it builds. A caller that passes `body_menu` must clear its
/// per-cell menu target on a capture-phase right-click, so the body menu does not show a stale cell.
pub fn frame(
    cx: &App,
    header: Div,
    rows: UniformList,
    widths: &[Pixels],
    list_scroll: &UniformListScrollHandle,
    h_scroll: &ScrollHandle,
    wheel: &WheelGlide,
    gutter: RowNumberGutter,
    body_menu: Option<BodyMenu>,
) -> Div {
    let p = *palette(cx);
    let font_family = mono_font(cx);
    let total_width: Pixels = widths.iter().copied().sum();
    let gutter_w = px(row_number_column_width(
        gutter.start_number,
        gutter.row_count,
        gutter.draft_count,
    ));
    let rows = rows.flex_1().track_scroll(list_scroll).map(|mut list| {
        list.style().restrict_scroll_to_axis = Some(true);
        list
    });
    let rows = match body_menu {
        Some(body_menu) => div()
            .id("grid-body")
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .context_menu(move |menu, window, cx| body_menu(menu, window, cx))
            .child(rows)
            .into_any_element(),
        None => rows.into_any_element(),
    };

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
            let first = (f32::from(-scroll_y) / ROW_HEIGHT).floor().max(0.) as usize;
            let last = ((f32::from(-scroll_y) + f32::from(bounds.size.height)) / ROW_HEIGHT)
                .ceil()
                .max(0.) as usize;
            let end = last.min(row_count);

            window.with_content_mask(Some(ContentMask { bounds }), |window| {
                for i in first..end {
                    let y = bounds.origin.y + scroll_y + px(i as f32 * ROW_HEIGHT);
                    let row_rect = Bounds::new(point(bounds.origin.x, y), size(content_w, px(ROW_HEIGHT)));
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
                                Bounds::new(point(bounds.origin.x, y), size(px(2.), px(ROW_HEIGHT))),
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
                            point(bounds.origin.x, y + px(ROW_HEIGHT - 1.)),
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
                        px(MONO_SIZE),
                        &[run],
                        None,
                    );
                    let x = (bounds.origin.x + content_w - px(8.) - shaped.width())
                        .max(bounds.origin.x + px(4.));
                    let _ = shaped.paint(
                        point(x, y),
                        px(ROW_HEIGHT),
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
                    gutter_row_at_y(y_in_gutter, f32::from(scroll_y), ROW_HEIGHT, row_count)
                {
                    on_click(display_index, ev.modifiers, window, cx);
                }
            })
        })
        .child(gutter_canvas);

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
                .h(px(ROW_HEIGHT))
                .w_full()
                .px_2()
                .bg(rgb(p.thead))
                .border_b_1()
                .border_r_1()
                .border_color(rgb(p.border))
                .text_color(rgb(p.muted))
                .child("#"),
        )
        .child(gutter_body);

    div()
        .size_full()
        .flex()
        .flex_col()
        .font_family(font_family)
        .text_size(px(MONO_SIZE))
        .text_color(rgb(p.text))
        .child(
            div()
                .relative()
                .flex_1()
                .min_h_0()
                .w_full()
                .child(wheel_driver(wheel, list_scroll))
                .child(
                    div().size_full().pl(gutter_w).child(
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
                                    .w(total_width)
                                    .flex()
                                    .flex_col()
                                    .child(header)
                                    .child(rows),
                            ),
                    ),
                )
                // Rendered after `grid-scroll-x` so the gutter canvas reads the updated
                // `list_scroll` vertical offset for the current frame with zero lag.
                .child(gutter_column)
                .child(
                    div()
                        .absolute()
                        .top(px(ROW_HEIGHT))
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
                .child(
                    div().flex_1().min_w_0().h_full().child(
                        Scrollbar::horizontal(h_scroll)
                            .mode(ScrollbarMode::Always)
                            .viewport_from_layout(),
                    ),
                ),
        )
}
