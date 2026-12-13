//! GPUI view that renders a [`PtySession`] and forwards keyboard, IME, clipboard and mouse input.
//!
//! Input follows the recipe proven by the GPUI spike: `on_key_down` handles only special keys and
//! chords (and stops propagation); printable text and IME composition arrive through
//! [`EntityInputHandler`], registered every frame from the canvas paint callback.
//!
//! Cell painting (background runs merged per row, text drawn at fixed cell columns, block
//! cursor) is adapted from `gpui-terminal` 0.1.0 (`src/render.rs`, Leonard Seibold,
//! https://github.com/zortax/gpui-terminal, MIT OR Apache-2.0), ported to gpui-pre 0.3 and
//! changed to shape one run of same-styled cells at a time with a forced cell width.

use std::ops::Range;

use alacritty_terminal::term::TermMode;
use gpui_kit::*;

use crate::colors::{TERMINAL_DARK, TerminalPalette};
use crate::pty::{PtyEvent, PtySession, TerminalCell, TerminalSnapshot};

/// Key context of the terminal's root element, for bindings a focused terminal keeps or skips.
pub const KEY_CONTEXT: &str = "Terminal";

/// A concrete family: the generic "monospace" does not resolve under GPUI on Linux.
const FONT_FAMILY: &str = "DejaVu Sans Mono";
const FONT_FALLBACKS: &[&str] = &[
    FONT_FAMILY,
    "Ubuntu Mono",
    "Liberation Mono",
    "Noto Sans Mono",
    "Menlo",
    "Consolas",
    // Windows: text-presentation symbols the mono fonts lack (e.g. U+23F8 ⏸) would otherwise
    // fall through to Segoe UI Emoji and draw as colour emoji.
    "Segoe UI Symbol",
];
const DEFAULT_FONT_SIZE: f32 = 13.0;
const PADDING_X: f32 = 10.;
const PADDING_Y: f32 = 6.;

/// Computes the terminal line height in pixels from `font_size` per the typography spec.
pub fn line_height_for(font_size: f32) -> f32 {
    if !font_size.is_finite() || font_size <= 0.0 {
        return (DEFAULT_FONT_SIZE * 1.38).round().max(DEFAULT_FONT_SIZE + 4.0);
    }
    (font_size * 1.38).round().max(font_size + 4.0)
}

fn color(c: [u8; 3]) -> Hsla {
    rgb(u32::from_be_bytes([0, c[0], c[1], c[2]])).into()
}

fn terminal_font(family: &SharedString, bold: bool, italic: bool) -> Font {
    Font {
        family: family.clone(),
        features: FontFeatures::default(),
        fallbacks: Some(FontFallbacks::from_fonts(
            FONT_FALLBACKS.iter().map(|f| f.to_string()).collect(),
        )),
        weight: if bold {
            FontWeight::BOLD
        } else {
            FontWeight::NORMAL
        },
        style: if italic {
            FontStyle::Italic
        } else {
            FontStyle::Normal
        },
    }
}

fn text_run(
    family: &SharedString,
    len: usize,
    fg: [u8; 3],
    bold: bool,
    italic: bool,
    underline: bool,
) -> TextRun {
    TextRun {
        len,
        font: terminal_font(family, bold, italic),
        color: color(fg),
        background_color: None,
        underline: underline.then(|| UnderlineStyle {
            thickness: px(1.),
            color: Some(color(fg)),
            wavy: false,
        }),
        strikethrough: None,
    }
}

/// Embedded terminal bound to one [`PtySession`]. Dropping the view drops (kills) the session.
pub struct TerminalView {
    session: PtySession,
    palette: TerminalPalette,
    font_family: SharedString,
    font_size: f32,
    focus: FocusHandle,
    /// IME preedit (composition in progress): drawn at the cursor, not sent to the PTY.
    marked: Option<String>,
    /// Measured on first paint: advance of "M" x line height.
    cell: Option<Size<Pixels>>,
    /// Top-left of the cell grid, from the last paint.
    origin: Point<Pixels>,
    /// `(cols, rows)` last applied to the session.
    grid: (u16, u16),
    /// `(row, col)` of the cursor in the last rendered snapshot.
    cursor: (u16, u16),
    selecting: bool,
    /// Sub-line remainder of pixel-precise (touchpad) scrolling.
    scroll_remainder: Pixels,
    exit: Option<Option<i32>>,
    /// Last OSC title announced through [`TerminalTitleChanged`].
    last_title: Option<String>,
    /// Last bottom line announced through [`TerminalFooterChanged`].
    last_footer: String,
    _events: Task<()>,
}

/// Emitted only when the program's OSC title changes (not on every frame).
pub struct TerminalTitleChanged;

impl EventEmitter<TerminalTitleChanged> for TerminalView {}

/// Emitted when the last non-blank screen line changes, for programs that set no title.
pub struct TerminalFooterChanged;

impl EventEmitter<TerminalFooterChanged> for TerminalView {}

/// Emitted when the user sends keys or text to the program (not for mouse scrolling).
pub struct TerminalInput;

impl EventEmitter<TerminalInput> for TerminalView {}

impl TerminalView {
    /// The program's OSC title as of the last `Dirty` event.
    pub fn title(&self) -> Option<String> {
        self.last_title.clone()
    }

    /// The last non-blank screen line as of the last `Dirty` event.
    pub fn footer(&self) -> &str {
        &self.last_footer
    }

    pub fn new(session: PtySession, cx: &mut Context<Self>) -> Self {
        let mut events = session.events();
        let task = cx.spawn(async move |this, cx| {
            while let Some(event) = events.recv().await {
                let updated = this.update(cx, |view, cx| {
                    if let PtyEvent::Exited(code) = event {
                        view.exit = Some(code);
                    }
                    let title = view.session.title();
                    if title != view.last_title {
                        view.last_title = title;
                        cx.emit(TerminalTitleChanged);
                    }
                    let footer = view.session.last_line_text();
                    if footer != view.last_footer {
                        view.last_footer = footer;
                        cx.emit(TerminalFooterChanged);
                    }
                    cx.notify();
                });
                if updated.is_err() {
                    break;
                }
            }
        });
        let snapshot = session.snapshot();
        Self {
            grid: (snapshot.cols, snapshot.rows),
            session,
            palette: TERMINAL_DARK,
            font_family: FONT_FAMILY.into(),
            font_size: DEFAULT_FONT_SIZE,
            focus: cx.focus_handle(),
            marked: None,
            cell: None,
            origin: Point::default(),
            cursor: snapshot.cursor,
            selecting: false,
            scroll_remainder: px(0.),
            exit: None,
            last_title: None,
            last_footer: String::new(),
            _events: task,
        }
    }

    /// Colors for the default fg/bg, the ANSI palette and the cursor (follows the app theme).
    pub fn set_palette(&mut self, palette: TerminalPalette, cx: &mut Context<Self>) {
        self.palette = palette;
        self.session.set_palette(palette);
        cx.notify();
    }

    /// Font family of the grid (a family GPUI can resolve; `DejaVu Sans Mono` until set). The
    /// cell width is measured again from it on the next paint.
    pub fn set_font_family(&mut self, family: SharedString, cx: &mut Context<Self>) {
        if self.font_family != family {
            self.font_family = family;
            self.cell = None;
            cx.notify();
        }
    }

    /// Current terminal font size in pixels (`13.0` by default).
    pub fn font_size(&self) -> f32 {
        self.font_size
    }

    /// Current terminal line height in pixels derived from [`Self::font_size`].
    pub fn line_height(&self) -> f32 {
        line_height_for(self.font_size)
    }

    /// Updates the terminal font size, clearing cached cell metrics and notifying when the
    /// change is at least `0.01px` so the PTY grid reflows on the next layout.
    pub fn set_font_size(&mut self, size: f32, cx: &mut Context<Self>) {
        if !size.is_finite() || size <= 0.0 {
            return;
        }
        if (self.font_size - size).abs() >= 0.01 {
            self.font_size = size;
            self.cell = None;
            cx.notify();
        }
    }

    pub fn session(&self) -> &PtySession {
        &self.session
    }

    /// `Some(code)` once the child exited (see [`PtyEvent::Exited`]).
    pub fn exit_status(&self) -> Option<Option<i32>> {
        self.exit
    }

    /// Called from prepaint with the grid bounds: measures the cell once and resizes the PTY
    /// whenever the element size changes the column/row count.
    fn layout(
        &mut self,
        bounds: Bounds<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Size<Pixels> {
        let font_size = self.font_size;
        let line_height = self.line_height();
        let cell = *self.cell.get_or_insert_with(|| {
            let run = text_run(&self.font_family, 1, self.palette.fg, false, false, false);
            let width = window
                .text_system()
                .shape_line("M".into(), px(font_size), &[run], None)
                .width();
            size(
                if width > px(0.) {
                    width
                } else {
                    px(font_size * 0.6)
                },
                px(line_height),
            )
        });
        self.origin = bounds.origin;
        let cols = (bounds.size.width / cell.width)
            .floor()
            .clamp(1., u16::MAX as f32) as u16;
        let rows = (bounds.size.height / cell.height)
            .floor()
            .clamp(1., u16::MAX as f32) as u16;
        if (cols, rows) != self.grid && self.session.resize(cols, rows).is_ok() {
            self.grid = (cols, rows);
            cx.notify();
        }
        cell
    }

    /// Visible `(row, col, right_half)` under a window position.
    fn cell_at(&self, position: Point<Pixels>) -> Option<(u16, u16, bool)> {
        let cell = self.cell?;
        let x = (position.x - self.origin.x).max(px(0.));
        let y = (position.y - self.origin.y).max(px(0.));
        let col = ((x / cell.width) as u16).min(self.grid.0.saturating_sub(1));
        let row = ((y / cell.height) as u16).min(self.grid.1.saturating_sub(1));
        let right_half = x - cell.width * col as f32 > cell.width / 2.;
        Some((row, col, right_half))
    }

    fn paste_clipboard(&self, cx: &mut Context<Self>) -> bool {
        let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) else {
            return false;
        };
        let text = text.replace("\r\n", "\r").replace('\n', "\r");
        if self.session.mode().contains(TermMode::BRACKETED_PASTE) {
            // Strip ESC so pasted text cannot end the bracket early and inject keystrokes.
            let text = text.replace('\x1b', "");
            self.session
                .write_input(format!("\x1b[200~{text}\x1b[201~").as_bytes());
        } else {
            self.session.write_input(text.as_bytes());
        }
        true
    }

    fn copy_selection(&self, cx: &mut Context<Self>) {
        if let Some(text) = self.session.selection_text() {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }

    /// Handles special keys and chords; returns false for plain text, which the platform then
    /// delivers through the input handler (so IME composition keeps working).
    fn key_down(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) -> bool {
        if self.marked.is_some() {
            return false; // the IME owns keys while composing
        }
        let key = event.keystroke.key.as_str();
        let m = &event.keystroke.modifiers;

        // Clipboard: Ctrl+Shift+C/V (Cmd+C/V on macOS). Ctrl+C stays SIGINT.
        let copy_chord = (m.control && m.shift) || m.platform;
        if copy_chord && key.eq_ignore_ascii_case("c") {
            self.copy_selection(cx);
            return true;
        }
        if copy_chord && key.eq_ignore_ascii_case("v") {
            self.paste_clipboard(cx);
            return true;
        }
        if m.control && key.eq_ignore_ascii_case("v") {
            // Text pastes; anything else (e.g. an image) goes to the program as Ctrl+V so
            // agents can read the clipboard themselves.
            if !self.paste_clipboard(cx) {
                self.session.write_input(&[0x16]);
            }
            return true;
        }

        let app_cursor = self.session.mode().contains(TermMode::APP_CURSOR);
        // xterm modifier parameter: 1 + shift + 2*alt + 4*ctrl.
        let modifier = 1 + m.shift as u8 + 2 * m.alt as u8 + 4 * m.control as u8;
        let cursor_key = |c: char| -> Vec<u8> {
            if modifier > 1 {
                format!("\x1b[1;{modifier}{c}").into_bytes()
            } else if app_cursor {
                format!("\x1bO{c}").into_bytes()
            } else {
                format!("\x1b[{c}").into_bytes()
            }
        };
        let tilde = |n: u8| format!("\x1b[{n}~").into_bytes();

        let bytes: Option<Vec<u8>> = match key {
            "enter" if m.shift || m.alt => Some(b"\x1b\r".to_vec()),
            "enter" => Some(b"\r".to_vec()),
            "backspace" if m.alt => Some(b"\x1b\x7f".to_vec()),
            "backspace" if m.control => Some(vec![0x08]),
            "backspace" => Some(vec![0x7f]),
            "tab" if m.shift => Some(b"\x1b[Z".to_vec()),
            "tab" => Some(b"\t".to_vec()),
            "escape" => Some(b"\x1b".to_vec()),
            "up" => Some(cursor_key('A')),
            "down" => Some(cursor_key('B')),
            "right" => Some(cursor_key('C')),
            "left" => Some(cursor_key('D')),
            "home" => Some(cursor_key('H')),
            "end" => Some(cursor_key('F')),
            "insert" => Some(tilde(2)),
            "delete" => Some(tilde(3)),
            "pageup" => Some(tilde(5)),
            "pagedown" => Some(tilde(6)),
            "f1" => Some(b"\x1bOP".to_vec()),
            "f2" => Some(b"\x1bOQ".to_vec()),
            "f3" => Some(b"\x1bOR".to_vec()),
            "f4" => Some(b"\x1bOS".to_vec()),
            "f5" => Some(tilde(15)),
            "f6" => Some(tilde(17)),
            "f7" => Some(tilde(18)),
            "f8" => Some(tilde(19)),
            "f9" => Some(tilde(20)),
            "f10" => Some(tilde(21)),
            "f11" => Some(tilde(23)),
            "f12" => Some(tilde(24)),
            "space" if m.control => Some(vec![0x00]),
            k if m.control && k.len() == 1 => match k.as_bytes()[0].to_ascii_lowercase() {
                c @ b'a'..=b'z' => Some(vec![c - b'a' + 1]),
                b'[' => Some(vec![0x1b]),
                b'\\' => Some(vec![0x1c]),
                b']' => Some(vec![0x1d]),
                _ => None,
            },
            k if m.alt && k.len() == 1 => Some(format!("\x1b{k}").into_bytes()),
            _ => None,
        };
        match bytes {
            Some(bytes) => {
                self.session.write_input(&bytes);
                true
            }
            None => false,
        }
    }

    fn scroll(&mut self, event: &ScrollEvent, cx: &mut Context<Self>) {
        let line_height = self.cell.map_or_else(|| px(self.line_height()), |c| c.height);
        self.scroll_remainder += event.delta.pixel_delta(line_height).y;
        let lines = (self.scroll_remainder / line_height) as i32;
        if lines == 0 {
            return;
        }
        self.scroll_remainder -= line_height * lines as f32;
        let mode = self.session.mode();
        if mode.intersects(TermMode::MOUSE_MODE)
            && let Some((row, col, _)) = self.cell_at(event.position)
        {
            // The program asked for mouse reports (e.g. a full-screen agent scrolling its own
            // transcript): send wheel events instead of arrows or local scrollback.
            let report = wheel_report(lines > 0, row, col, mode.contains(TermMode::SGR_MOUSE));
            self.session
                .write_input(&report.repeat(lines.unsigned_abs() as usize));
        } else if mode.contains(TermMode::ALT_SCREEN) && mode.contains(TermMode::ALTERNATE_SCROLL) {
            // Full-screen programs (pagers, editors) get arrow keys instead of scrollback.
            let arrow: &[u8] = match (lines > 0, mode.contains(TermMode::APP_CURSOR)) {
                (true, true) => b"\x1bOA",
                (true, false) => b"\x1b[A",
                (false, true) => b"\x1bOB",
                (false, false) => b"\x1b[B",
            };
            self.session
                .write_input(&arrow.repeat(lines.unsigned_abs() as usize));
        } else {
            self.session.scroll(lines);
        }
        cx.notify();
    }
}

impl Focusable for TerminalView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl EntityInputHandler for TerminalView {
    fn text_for_range(
        &mut self,
        _: Range<usize>,
        _: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        None
    }

    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: 0..0,
            reversed: false,
        })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.marked.as_ref().map(|m| 0..m.encode_utf16().count())
    }

    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.marked = None;
        cx.notify();
    }

    fn replace_text_in_range(
        &mut self,
        _: Option<Range<usize>>,
        text: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.marked = None;
        self.session.write_input(text.as_bytes());
        cx.emit(TerminalInput);
        cx.notify();
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        _: Option<Range<usize>>,
        text: &str,
        _: Option<Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.marked = (!text.is_empty()).then(|| text.to_string());
        cx.notify();
    }

    /// The cursor cell, so the IME candidate window opens next to it.
    fn bounds_for_range(
        &mut self,
        _: Range<usize>,
        _: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let cell = self.cell?;
        let (row, col) = self.cursor;
        Some(Bounds::new(
            point(
                self.origin.x + cell.width * col as f32,
                self.origin.y + cell.height * row as f32,
            ),
            cell,
        ))
    }

    fn character_index_for_point(
        &mut self,
        _: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        None
    }
}

impl Render for TerminalView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let snapshot = self.session.snapshot();
        self.cursor = snapshot.cursor;
        let marked = self.marked.clone();
        let focused = self.focus.is_focused(window);
        let input_focus = self.focus.clone();
        let style = GridStyle {
            palette: self.palette,
            family: self.font_family.clone(),
            font_size: self.font_size,
            focused,
        };
        let layout_entity = cx.entity();
        let input_entity = cx.entity();

        div()
            .id("manta-terminal")
            .key_context(KEY_CONTEXT)
            .track_focus(&self.focus)
            .size_full()
            .px(px(PADDING_X))
            .py(px(PADDING_Y))
            .bg(color(self.palette.bg))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                if this.key_down(event, cx) {
                    cx.emit(TerminalInput);
                    cx.stop_propagation();
                }
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, window, cx| {
                    this.focus.focus(window, cx);
                    if let Some((row, col, right_half)) = this.cell_at(event.position) {
                        this.session.start_selection(row, col, right_half);
                        this.selecting = true;
                    }
                    cx.notify();
                }),
            )
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                if this.selecting
                    && event.dragging()
                    && let Some((row, col, right_half)) = this.cell_at(event.position)
                {
                    this.session.update_selection(row, col, right_half);
                    cx.notify();
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _: &MouseUpEvent, _, cx| {
                    // Copy on select: a finished drag goes straight to the clipboard.
                    if std::mem::take(&mut this.selecting) {
                        this.copy_selection(cx);
                    }
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, _: &MouseDownEvent, window, cx| {
                    // Like Windows Terminal: right-click copies a selection, else pastes.
                    this.focus.focus(window, cx);
                    if this.session.selection_text().is_some() {
                        this.copy_selection(cx);
                        this.session.clear_selection();
                    } else if this.paste_clipboard(cx) {
                        cx.emit(TerminalInput);
                    }
                    cx.notify();
                }),
            )
            .on_scroll(cx.listener(|this, event: &ScrollEvent, _, cx| this.scroll(event, cx)))
            .child(
                canvas(
                    move |bounds, window, cx| {
                        layout_entity.update(cx, |view, cx| view.layout(bounds, window, cx))
                    },
                    move |bounds, cell, window, cx| {
                        window.handle_input(
                            &input_focus,
                            ElementInputHandler::new(bounds, input_entity),
                            cx,
                        );
                        paint_grid(
                            bounds.origin,
                            cell,
                            &style,
                            &snapshot,
                            marked.as_deref(),
                            window,
                            cx,
                        );
                    },
                )
                .size_full(),
            )
    }
}

/// A run of same-styled, narrow cells (or one wide cell) shaped as a single line.
struct Segment {
    col: usize,
    text: String,
    fg: [u8; 3],
    bold: bool,
    italic: bool,
    underline: bool,
    wide: bool,
}

impl Segment {
    fn new(col: usize, cell: &TerminalCell, fg: [u8; 3]) -> Self {
        Self {
            col,
            text: String::new(),
            fg,
            bold: cell.bold,
            italic: cell.italic,
            underline: cell.underline,
            wide: cell.wide,
        }
    }

    fn accepts(&self, cell: &TerminalCell, fg: [u8; 3]) -> bool {
        !self.wide
            && !cell.wide
            && self.fg == fg
            && self.bold == cell.bold
            && self.italic == cell.italic
            && self.underline == cell.underline
    }

    fn push(&mut self, cell: &TerminalCell) {
        self.text.push(cell.ch);
        self.text.extend(&cell.zerowidth);
    }
}

/// Encodes one mouse-wheel step at the 0-based `(row, col)` cell as an xterm mouse report.
fn wheel_report(up: bool, row: u16, col: u16, sgr: bool) -> Vec<u8> {
    let button: u16 = if up { 64 } else { 65 };
    if sgr {
        format!("\x1b[<{button};{};{}M", col + 1, row + 1).into_bytes()
    } else {
        // Legacy encoding: each value is offset by 32 and must fit in one byte.
        let byte = |v: u16| (32 + v).min(255) as u8;
        vec![0x1b, b'[', b'M', byte(button), byte(col + 1), byte(row + 1)]
    }
}

/// Splits a row into text segments; blank cells without underline end a segment.
fn row_segments(line: &[TerminalCell], fg_at: impl Fn(usize) -> [u8; 3]) -> Vec<Segment> {
    let mut segments: Vec<Segment> = Vec::new();
    let mut current: Option<Segment> = None;
    for (col, cell) in line.iter().enumerate() {
        let blank = cell.ch == ' ' && cell.zerowidth.is_empty() && !cell.underline;
        if cell.spacer || blank {
            segments.extend(current.take());
            continue;
        }
        let fg = fg_at(col);
        match current.as_mut() {
            Some(segment) if segment.accepts(cell, fg) => segment.push(cell),
            _ => {
                segments.extend(current.take());
                let mut segment = Segment::new(col, cell, fg);
                segment.push(cell);
                current = Some(segment);
            }
        }
    }
    segments.extend(current);
    segments
}

/// Colors, font and focus state the grid is painted with.
struct GridStyle {
    palette: TerminalPalette,
    family: SharedString,
    font_size: f32,
    focused: bool,
}

fn paint_grid(
    origin: Point<Pixels>,
    cell: Size<Pixels>,
    style: &GridStyle,
    snapshot: &TerminalSnapshot,
    marked: Option<&str>,
    window: &mut Window,
    cx: &mut App,
) {
    let GridStyle {
        palette,
        family,
        font_size,
        focused,
    } = style;
    let focused = *focused;
    let font_size = px(*font_size);
    let at = |row: usize, col: usize| {
        point(
            origin.x + cell.width * col as f32,
            origin.y + cell.height * row as f32,
        )
    };

    // Backgrounds: merge equal neighbours, skip the default (the element background).
    for (row, line) in snapshot.lines.iter().enumerate() {
        let mut col = 0;
        while col < line.len() {
            let start = col;
            let bg = line[col].bg;
            while col < line.len() && line[col].bg == bg {
                col += 1;
            }
            if bg != palette.bg {
                let width = cell.width * (col - start) as f32;
                window.paint_quad(fill(
                    Bounds::new(at(row, start), size(width, cell.height)),
                    color(bg),
                ));
            }
        }
    }

    // Cursor: filled block when focused, outline otherwise; hidden while composing.
    let (cursor_row, cursor_col) = (snapshot.cursor.0 as usize, snapshot.cursor.1 as usize);
    let show_cursor = snapshot.cursor_visible && marked.is_none();
    let block_cursor = show_cursor && focused;
    if show_cursor {
        let wide = snapshot.lines[cursor_row][cursor_col].wide;
        let bounds = Bounds::new(
            at(cursor_row, cursor_col),
            size(cell.width * if wide { 2. } else { 1. }, cell.height),
        );
        if focused {
            window.paint_quad(fill(bounds, color(palette.cursor)));
        } else {
            window.paint_quad(outline(
                bounds,
                color(palette.cursor),
                BorderStyle::default(),
            ));
        }
    }

    // Text, one shaped line per segment, glyphs pinned to cell columns.
    for (row, line) in snapshot.lines.iter().enumerate() {
        let fg_at = |col: usize| {
            if block_cursor && row == cursor_row && col == cursor_col {
                palette.bg
            } else {
                line[col].fg
            }
        };
        for segment in row_segments(line, fg_at) {
            let len = segment.text.len();
            let run = text_run(
                family,
                len,
                segment.fg,
                segment.bold,
                segment.italic,
                segment.underline,
            );
            // Wide glyphs keep their natural advance; narrow runs are forced onto the grid.
            let force_width = (!segment.wide).then_some(cell.width);
            let shaped = window.text_system().shape_line(
                segment.text.into(),
                font_size,
                &[run],
                force_width,
            );
            let _ = shaped.paint(
                at(row, segment.col),
                cell.height,
                TextAlign::Left,
                None,
                window,
                cx,
            );
        }
    }

    // IME preedit: underlined at the cursor, over a background patch hiding the cells below.
    if let Some(text) = marked {
        let run = text_run(family, text.len(), palette.fg, false, false, true);
        let shaped =
            window
                .text_system()
                .shape_line(text.to_string().into(), font_size, &[run], None);
        let origin = at(cursor_row, cursor_col);
        window.paint_quad(fill(
            Bounds::new(origin, size(shaped.width(), cell.height)),
            color(palette.bg),
        ));
        let _ = shaped.paint(origin, cell.height, TextAlign::Left, None, window, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::{line_height_for, wheel_report};

    #[test]
    fn wheel_report_uses_sgr_or_legacy_encoding_with_one_based_cells() {
        assert_eq!(wheel_report(true, 0, 0, true), b"\x1b[<64;1;1M");
        assert_eq!(wheel_report(false, 4, 9, true), b"\x1b[<65;10;5M");
        assert_eq!(wheel_report(true, 4, 9, false), [0x1b, b'[', b'M', 96, 42, 37]);
        // Legacy encoding cannot address past column/row 223.
        assert_eq!(wheel_report(false, 500, 500, false), [0x1b, b'[', b'M', 97, 255, 255]);
    }

    #[test]
    fn terminal_line_height_formula_matches_spec() {
        assert_eq!(line_height_for(13.0), 18.0);
        assert_eq!(line_height_for(16.0), 22.0);
        assert_eq!(line_height_for(18.0), 25.0);
        assert_eq!(line_height_for(12.0), 17.0);
        assert_eq!(line_height_for(0.0), 18.0);
        assert_eq!(line_height_for(f32::NAN), 18.0);
    }
}
