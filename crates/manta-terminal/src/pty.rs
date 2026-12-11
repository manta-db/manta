//! A child process on a pseudo-terminal, parsed by `alacritty_terminal`.
//!
//! Threads per session (all blocking, none spin):
//! - reader: reads PTY output, feeds the parser under the `Term` lock (released before any other
//!   work), writes terminal replies (DA/DSR/OSC color queries) back to the PTY;
//! - events: coalesces reader notifications into at most one [`PtyEvent::Dirty`] per 4 ms and
//!   emits [`PtyEvent::Exited`] after the final `Dirty`;
//! - waiter: blocks in `wait()` on the child and reaps it.

use std::io::{Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use alacritty_terminal::event::{Event, EventListener};
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::{Column, Line, Point, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::{Config, Term, TermMode};
use alacritty_terminal::vte::ansi::Processor;
use manta_core::agent::AgentLaunchSpec;
use manta_core::{MantaError, Result};
use portable_pty::{ChildKiller, CommandBuilder, MasterPty, PtySize, native_pty_system};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

use crate::colors::{self, TERMINAL_DARK, TerminalPalette};

/// Window over which output notifications are merged into one `Dirty` event.
const COALESCE: Duration = Duration::from_millis(4);
/// How long `Exited` waits for the reader to drain after the child is reaped. Only reached when
/// another process (e.g. a backgrounded grandchild) still holds the PTY open.
const EXIT_GRACE: Duration = Duration::from_millis(200);
/// How long `Drop` waits after SIGHUP before escalating to SIGKILL.
const KILL_GRACE: Duration = Duration::from_millis(250);

/// Notification from a running session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PtyEvent {
    /// The screen changed; take a new [`PtySession::snapshot`].
    Dirty,
    /// The child exited: `Some(code)` for a normal exit, `None` if killed by a signal or the
    /// status could not be read. Always the last event.
    Exited(Option<i32>),
}

/// One grid cell with colors resolved (inverse/dim/hidden/selection already applied).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalCell {
    pub ch: char,
    pub fg: [u8; 3],
    pub bg: [u8; 3],
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    /// First half of a double-width character; the next cell is a spacer.
    pub wide: bool,
    /// Placeholder cell after (or before, at a line wrap) a wide character; draw nothing.
    pub spacer: bool,
    /// Combining characters drawn on top of `ch`.
    pub zerowidth: Vec<char>,
}

/// The visible screen (honouring the scrollback position).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalSnapshot {
    pub cols: u16,
    pub rows: u16,
    /// `rows` lines of exactly `cols` cells.
    pub lines: Vec<Vec<TerminalCell>>,
    /// `(row, col)` of the cursor within `lines`.
    pub cursor: (u16, u16),
    /// False when the program hid the cursor or it is scrolled out of view.
    pub cursor_visible: bool,
}

struct GridSize {
    cols: usize,
    rows: usize,
}

impl Dimensions for GridSize {
    fn total_lines(&self) -> usize {
        self.rows
    }
    fn screen_lines(&self) -> usize {
        self.rows
    }
    fn columns(&self) -> usize {
        self.cols
    }
}

/// Collects replies the terminal must send back to the program (cursor position reports,
/// device attributes, color queries); the reader thread writes them once the lock is released.
struct Replies(
    mpsc::Sender<String>,
    Arc<Mutex<TerminalPalette>>,
    Arc<Mutex<Option<String>>>,
);

impl EventListener for Replies {
    fn send_event(&self, event: Event) {
        let reply = match event {
            Event::Title(t) => {
                *lock(&self.2) = Some(t);
                return;
            }
            Event::ResetTitle => {
                *lock(&self.2) = None;
                return;
            }
            Event::PtyWrite(text) => text,
            Event::ColorRequest(index, format) => {
                format(colors::query_default(index, &lock(&self.1)))
            }
            _ => return,
        };
        let _ = self.0.send(reply);
    }
}

enum Signal {
    Output,
    Eof,
    Exit(Option<i32>),
}

type SharedWriter = Arc<Mutex<Box<dyn Write + Send>>>;

fn lock<T: ?Sized>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn pty_err(e: impl std::fmt::Display) -> MantaError {
    MantaError::Io(std::io::Error::other(e.to_string()))
}

/// A running child process attached to a terminal emulator.
///
/// Dropping the session sends SIGHUP (escalating to SIGKILL after 250 ms on unix) and reaps the
/// child, so no zombie is left behind.
pub struct PtySession {
    palette: Arc<Mutex<TerminalPalette>>,
    term: Arc<Mutex<Term<Replies>>>,
    title: Arc<Mutex<Option<String>>>,
    writer: SharedWriter,
    master: Mutex<Box<dyn MasterPty + Send>>,
    killer: Mutex<Box<dyn ChildKiller + Send + Sync>>,
    alive: Arc<AtomicBool>,
    pid: Option<u32>,
    events: Mutex<Option<UnboundedReceiver<PtyEvent>>>,
    reaped: Mutex<mpsc::Receiver<()>>,
    waiter: Option<JoinHandle<()>>,
}

impl PtySession {
    /// Spawns `spec` on a new `cols` x `rows` PTY.
    ///
    /// The child inherits this process's environment minus every `MANTA_*` variable (stale
    /// session values must not leak into the agent), overlaid with `TERM=xterm-256color`,
    /// `COLORTERM=truecolor` and then `spec.env` (which wins).
    pub fn spawn(spec: &AgentLaunchSpec, cols: u16, rows: u16) -> Result<Self> {
        Self::spawn_with_env_removals(spec, &[], cols, rows)
    }

    /// Spawns `spec` on a new `cols` x `rows` PTY, scrubbing `env_removals` in addition to
    /// `MANTA_*` variables before applying `spec.env`.
    pub fn spawn_with_env_removals(
        spec: &AgentLaunchSpec,
        env_removals: &[String],
        cols: u16,
        rows: u16,
    ) -> Result<Self> {
        let (cols, rows) = (cols.max(1), rows.max(1));
        let pair = native_pty_system()
            .openpty(PtySize {
                rows,
                cols,
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(pty_err)?;

        let mut cmd = CommandBuilder::new(&spec.program);
        cmd.args(&spec.args);
        cmd.cwd(&spec.cwd);
        let spec_sets_path = spec
            .env
            .iter()
            .any(|(k, _)| k.eq_ignore_ascii_case("PATH"));
        for (key, _) in std::env::vars_os() {
            let k = key.to_string_lossy();
            if k.starts_with("MANTA_") || (spec_sets_path && k.eq_ignore_ascii_case("PATH")) {
                cmd.env_remove(&key);
            }
        }
        for key in env_removals {
            cmd.env_remove(key);
        }
        cmd.env("TERM", "xterm-256color");
        cmd.env("COLORTERM", "truecolor");
        for (key, value) in &spec.env {
            cmd.env(key, value);
        }
        let mut child = pair.slave.spawn_command(cmd).map_err(pty_err)?;
        // Only the child may hold the slave, so the reader sees EOF once it is gone.
        drop(pair.slave);

        let pid = child.process_id();
        let killer = child.clone_killer();
        let reader = pair.master.try_clone_reader().map_err(pty_err)?;
        let writer: SharedWriter =
            Arc::new(Mutex::new(pair.master.take_writer().map_err(pty_err)?));

        let (reply_tx, reply_rx) = mpsc::channel();
        let size = GridSize {
            cols: cols as usize,
            rows: rows as usize,
        };
        let palette = Arc::new(Mutex::new(TERMINAL_DARK));
        let title = Arc::new(Mutex::new(None));
        let term = Arc::new(Mutex::new(Term::new(
            Config::default(),
            &size,
            Replies(reply_tx, palette.clone(), title.clone()),
        )));

        let (signal_tx, signal_rx) = mpsc::channel();
        let (event_tx, event_rx) = unbounded_channel();
        let (reaped_tx, reaped_rx) = mpsc::channel();
        let alive = Arc::new(AtomicBool::new(true));

        std::thread::Builder::new()
            .name("manta-pty-events".into())
            .spawn(move || pump_events(signal_rx, event_tx))?;

        {
            let term = term.clone();
            let writer = writer.clone();
            let signal_tx = signal_tx.clone();
            std::thread::Builder::new()
                .name("manta-pty-reader".into())
                .spawn(move || read_output(reader, term, writer, reply_rx, signal_tx))?;
        }

        let waiter = {
            let alive = alive.clone();
            std::thread::Builder::new()
                .name("manta-pty-wait".into())
                .spawn(move || {
                    let code = match child.wait() {
                        Ok(status) if status.signal().is_none() => Some(status.exit_code() as i32),
                        _ => None,
                    };
                    alive.store(false, Ordering::SeqCst);
                    let _ = reaped_tx.send(());
                    let _ = signal_tx.send(Signal::Exit(code));
                })?
        };

        Ok(Self {
            palette,
            term,
            title,
            writer,
            master: Mutex::new(pair.master),
            killer: Mutex::new(killer),
            alive,
            pid,
            events: Mutex::new(Some(event_rx)),
            reaped: Mutex::new(reaped_rx),
            waiter: Some(waiter),
        })
    }

    /// Sends raw bytes (keystrokes, paste) to the child and scrolls back to the live screen.
    /// Write errors (child already gone) are ignored.
    pub fn write_input(&self, bytes: &[u8]) {
        lock(&self.term).scroll_display(Scroll::Bottom);
        let mut writer = lock(&self.writer);
        let _ = writer.write_all(bytes);
        let _ = writer.flush();
    }

    /// Resizes both the PTY (the child gets SIGWINCH) and the emulator grid.
    pub fn resize(&self, cols: u16, rows: u16) -> Result<()> {
        let (cols, rows) = (cols.max(1), rows.max(1));
        lock(&self.master)
            .resize(PtySize {
                rows,
                cols,
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(pty_err)?;
        lock(&self.term).resize(GridSize {
            cols: cols as usize,
            rows: rows as usize,
        });
        Ok(())
    }

    /// Colors used for the default fg/bg and the ANSI palette from now on (snapshots and
    /// color queries). Dark until set.
    pub fn set_palette(&self, palette: TerminalPalette) {
        *lock(&self.palette) = palette;
    }

    /// Copies the visible screen. Holds the `Term` lock only for the copy; cheap enough per frame.
    pub fn snapshot(&self) -> TerminalSnapshot {
        let term = lock(&self.term);
        let grid = term.grid();
        let (rows, cols) = (grid.screen_lines(), grid.columns());
        let offset = grid.display_offset() as i32;
        let term_colors = term.colors();
        let palette = *lock(&self.palette);
        let selection = term.selection.as_ref().and_then(|s| s.to_range(&term));

        let lines = (0..rows)
            .map(|row| {
                let line = Line(row as i32 - offset);
                (0..cols)
                    .map(|col| {
                        let cell = &grid[line][Column(col)];
                        let flags = cell.flags;
                        let mut fg = colors::resolve(cell.fg, term_colors, &palette);
                        let mut bg = colors::resolve(cell.bg, term_colors, &palette);
                        if flags.contains(Flags::DIM) {
                            fg = colors::dim(fg, palette.bg);
                        }
                        if flags.contains(Flags::INVERSE) {
                            std::mem::swap(&mut fg, &mut bg);
                        }
                        if flags.contains(Flags::HIDDEN) {
                            fg = bg;
                        }
                        if selection
                            .as_ref()
                            .is_some_and(|s| s.contains(Point::new(line, Column(col))))
                        {
                            std::mem::swap(&mut fg, &mut bg);
                        }
                        TerminalCell {
                            ch: cell.c,
                            fg,
                            bg,
                            bold: flags.contains(Flags::BOLD),
                            italic: flags.contains(Flags::ITALIC),
                            underline: flags.intersects(Flags::ALL_UNDERLINES),
                            wide: flags.contains(Flags::WIDE_CHAR),
                            spacer: flags.intersects(
                                Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER,
                            ),
                            zerowidth: cell.zerowidth().map(<[char]>::to_vec).unwrap_or_default(),
                        }
                    })
                    .collect()
            })
            .collect();

        let cursor = grid.cursor.point;
        let cursor_row = cursor.line.0 + offset;
        let cursor_visible =
            term.mode().contains(TermMode::SHOW_CURSOR) && (0..rows as i32).contains(&cursor_row);
        TerminalSnapshot {
            cols: cols as u16,
            rows: rows as u16,
            lines,
            cursor: (
                cursor_row.clamp(0, rows as i32 - 1) as u16,
                cursor.column.0.min(cols - 1) as u16,
            ),
            cursor_visible,
        }
    }

    /// Terminal modes set by the program (application cursor keys, bracketed paste, ...).
    pub fn mode(&self) -> TermMode {
        *lock(&self.term).mode()
    }

    /// Scrolls the view into scrollback; positive `lines` moves up (older output).
    pub fn scroll(&self, lines: i32) {
        lock(&self.term).scroll_display(Scroll::Delta(lines));
    }

    /// Starts a text selection at a visible `(row, col)`; `right_half` is the clicked cell half.
    pub fn start_selection(&self, row: u16, col: u16, right_half: bool) {
        let mut term = lock(&self.term);
        let point = viewport_point(&term, row, col);
        term.selection = Some(Selection::new(
            SelectionType::Simple,
            point,
            side(right_half),
        ));
    }

    /// Extends the current selection to a visible `(row, col)`.
    pub fn update_selection(&self, row: u16, col: u16, right_half: bool) {
        let mut term = lock(&self.term);
        let point = viewport_point(&term, row, col);
        if let Some(selection) = term.selection.as_mut() {
            selection.update(point, side(right_half));
        }
    }

    pub fn clear_selection(&self) {
        lock(&self.term).selection = None;
    }

    /// The selected text, if a non-empty selection exists.
    pub fn selection_text(&self) -> Option<String> {
        lock(&self.term)
            .selection_to_string()
            .filter(|s| !s.is_empty())
    }

    /// False once the child has exited and been reaped.
    pub fn is_alive(&self) -> bool {
        self.alive.load(Ordering::SeqCst)
    }

    pub fn child_pid(&self) -> Option<u32> {
        self.pid
    }

    /// The program's OSC window title, if it set one.
    pub fn title(&self) -> Option<String> {
        lock(&self.title).clone()
    }

    /// The last non-blank line of the live screen (ignoring scrollback position), trailing
    /// spaces trimmed. Lets callers watch a program's footer when it sets no title.
    pub fn last_line_text(&self) -> String {
        let term = lock(&self.term);
        let grid = term.grid();
        (0..grid.screen_lines() as i32)
            .rev()
            .map(|row| {
                let line = &grid[Line(row)];
                (0..grid.columns())
                    .map(|col| line[Column(col)].c)
                    .collect::<String>()
                    .trim_end()
                    .to_string()
            })
            .find(|text| !text.is_empty())
            .unwrap_or_default()
    }

    /// The event stream. It can be taken once; later calls return an already-closed receiver
    /// (`recv()` yields `None` immediately).
    pub fn events(&self) -> UnboundedReceiver<PtyEvent> {
        lock(&self.events)
            .take()
            .unwrap_or_else(|| unbounded_channel().1)
    }
}

impl Drop for PtySession {
    fn drop(&mut self) {
        if self.is_alive() {
            let _ = lock(&self.killer).kill();
        }
        let reaped = lock(&self.reaped).recv_timeout(KILL_GRACE);
        if matches!(reaped, Err(RecvTimeoutError::Timeout)) {
            // The child ignored SIGHUP. The waiter signals right after reaping, so the pid is still
            // ours here (barring a reap in the last microseconds plus a full pid wrap-around).
            #[cfg(unix)]
            if let Some(pid) = self.pid {
                unsafe { libc::kill(pid as libc::pid_t, libc::SIGKILL) };
            }
        }
        if let Some(waiter) = self.waiter.take() {
            let _ = waiter.join();
        }
    }
}

fn side(right_half: bool) -> Side {
    if right_half { Side::Right } else { Side::Left }
}

fn viewport_point<T>(term: &Term<T>, row: u16, col: u16) -> Point {
    let grid = term.grid();
    let row = (row as usize).min(grid.screen_lines() - 1) as i32;
    let col = (col as usize).min(grid.columns() - 1);
    Point::new(Line(row - grid.display_offset() as i32), Column(col))
}

fn read_output(
    mut reader: Box<dyn Read + Send>,
    term: Arc<Mutex<Term<Replies>>>,
    writer: SharedWriter,
    replies: mpsc::Receiver<String>,
    signals: mpsc::Sender<Signal>,
) {
    let mut parser: Processor = Processor::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                parser.advance(&mut *lock(&term), &buf[..n]);
                for reply in replies.try_iter() {
                    let mut writer = lock(&writer);
                    let _ = writer.write_all(reply.as_bytes());
                    let _ = writer.flush();
                }
                let _ = signals.send(Signal::Output);
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            // EIO once every slave fd is closed (Linux), or the master went away.
            Err(_) => break,
        }
    }
    let _ = signals.send(Signal::Eof);
}

/// Turns reader/waiter signals into the public event stream: at most one `Dirty` per
/// [`COALESCE`] window, a final `Dirty` for any pending output, then `Exited`.
fn pump_events(signals: mpsc::Receiver<Signal>, events: UnboundedSender<PtyEvent>) {
    let mut dirty_since: Option<Instant> = None;
    let mut eof = false;
    let mut exit: Option<(Option<i32>, Instant)> = None;
    loop {
        let deadline = [
            dirty_since.map(|t| t + COALESCE),
            exit.filter(|_| !eof).map(|(_, t)| t + EXIT_GRACE),
        ]
        .into_iter()
        .flatten()
        .min();
        let signal = match deadline {
            None => match signals.recv() {
                Ok(signal) => Some(signal),
                Err(_) => break,
            },
            Some(deadline) => {
                match signals.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                    Ok(signal) => Some(signal),
                    Err(RecvTimeoutError::Timeout) => None,
                    Err(RecvTimeoutError::Disconnected) => break,
                }
            }
        };
        match signal {
            Some(Signal::Output) => {
                dirty_since.get_or_insert_with(Instant::now);
            }
            Some(Signal::Eof) => eof = true,
            Some(Signal::Exit(code)) => exit = Some((code, Instant::now())),
            None => {}
        }

        let now = Instant::now();
        let exit_ready = exit.is_some_and(|(_, at)| eof || now >= at + EXIT_GRACE);
        if dirty_since.is_some_and(|t| eof || exit_ready || now >= t + COALESCE) {
            dirty_since = None;
            let _ = events.send(PtyEvent::Dirty);
        }
        if let (true, Some((code, _))) = (exit_ready, exit) {
            let _ = events.send(PtyEvent::Exited(code));
            return;
        }
    }
    // Both producers are gone (only if a thread panicked): flush what we know.
    if dirty_since.is_some() {
        let _ = events.send(PtyEvent::Dirty);
    }
    if let Some((code, _)) = exit {
        let _ = events.send(PtyEvent::Exited(code));
    }
}
