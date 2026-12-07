//! Lightweight GPUI-free Vim modal editing state machine for the SQL editor.

use std::ops::Range;

/// Active Vim editing mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum VimMode {
    #[default]
    Normal,
    Insert,
    Visual,
}

impl VimMode {
    pub fn badge(self) -> &'static str {
        match self {
            Self::Normal => "NORMAL",
            Self::Insert => "INSERT",
            Self::Visual => "VISUAL",
        }
    }
}

/// Per-editor Vim state (mode, pending two-key operator, visual anchor, yank register).
#[derive(Debug, Clone, Default)]
pub struct VimState {
    pub mode: VimMode,
    pub pending_op: Option<char>,
    pub visual_anchor: Option<usize>,
    pub yank_buffer: String,
    pub yank_linewise: bool,
}

/// Result of feeding one keystroke to [`apply_vim_key`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VimOutcome {
    pub new_text: Option<String>,
    pub new_cursor: usize,
    pub mode: VimMode,
    pub consumed: bool,
}

/// Converts a UTF-8 byte offset in `text` to a 0-based `(line, utf16_column)` pair.
pub fn byte_offset_to_line_utf16_col(text: &str, byte_offset: usize) -> (u32, u32) {
    let clamped = clamp_char_boundary(text, byte_offset);
    let prefix = &text[..clamped];
    let line = prefix.bytes().filter(|&b| b == b'\n').count() as u32;
    let line_start = prefix.rfind('\n').map_or(0, |i| i + 1);
    let col_utf16 = text[line_start..clamped].encode_utf16().count() as u32;
    (line, col_utf16)
}

/// Applies one unmodified (or Shift-modified) key to `state` over `(text, cursor_byte)`.
///
/// `key` is the GPUI key name (e.g. `"h"`, `"j"`, `"escape"`, `"0"`, `"$"`).
pub fn apply_vim_key(
    state: &mut VimState,
    text: &str,
    cursor_byte: usize,
    key: &str,
    shift: bool,
) -> VimOutcome {
    let cur = clamp_char_boundary(text, cursor_byte);

    match state.mode {
        VimMode::Insert => {
            if key == "escape" {
                state.mode = VimMode::Normal;
                state.pending_op = None;
                state.visual_anchor = None;
                let line_start = line_start_of(text, cur);
                let next_cur = if cur > line_start {
                    prev_char(text, cur)
                } else {
                    cur
                };
                return VimOutcome {
                    new_text: None,
                    new_cursor: next_cur,
                    mode: VimMode::Normal,
                    consumed: true,
                };
            }
            VimOutcome {
                new_text: None,
                new_cursor: cur,
                mode: VimMode::Insert,
                consumed: false,
            }
        }
        VimMode::Normal => apply_normal_key(state, text, cur, key, shift),
        VimMode::Visual => apply_visual_key(state, text, cur, key, shift),
    }
}

fn apply_normal_key(
    state: &mut VimState,
    text: &str,
    cur: usize,
    key: &str,
    shift: bool,
) -> VimOutcome {
    let ch = normalize_key_char(key, shift);

    if key == "escape" {
        if state.pending_op.take().is_some() {
            return consumed_move(cur, VimMode::Normal);
        }
        return VimOutcome {
            new_text: None,
            new_cursor: cur,
            mode: VimMode::Normal,
            consumed: false,
        };
    }

    if let Some(op) = state.pending_op.take() {
        return match (op, ch) {
            ('g', Some('g')) => consumed_move(0, VimMode::Normal),
            ('d', Some('d')) => delete_current_line(state, text, cur, false),
            ('c', Some('c')) => delete_current_line(state, text, cur, true),
            ('y', Some('y')) => {
                let (ls, le_with_nl) = current_line_full_span(text, cur);
                state.yank_buffer = text[ls..le_with_nl].trim_end_matches('\n').to_string();
                state.yank_linewise = true;
                consumed_move(cur, VimMode::Normal)
            }
            ('d', Some('w')) => {
                let end = next_word_start(text, cur);
                delete_range(state, text, cur..end, false, VimMode::Normal)
            }
            ('c', Some('w')) => {
                let end = next_word_start(text, cur);
                delete_range(state, text, cur..end, false, VimMode::Insert)
            }
            _ => consumed_move(cur, VimMode::Normal),
        };
    }

    let Some(c) = ch else {
        // Allow arrow keys, PageUp/Down, etc. to pass through cleanly.
        return VimOutcome {
            new_text: None,
            new_cursor: cur,
            mode: VimMode::Normal,
            consumed: false,
        };
    };

    match c {
        'h' => consumed_move(move_left_in_line(text, cur), VimMode::Normal),
        'l' => consumed_move(move_right_in_line(text, cur), VimMode::Normal),
        'j' => consumed_move(move_vertical(text, cur, 1), VimMode::Normal),
        'k' => consumed_move(move_vertical(text, cur, -1), VimMode::Normal),
        '0' => consumed_move(line_start_of(text, cur), VimMode::Normal),
        '^' => consumed_move(first_non_ws_in_line(text, cur), VimMode::Normal),
        '$' => consumed_move(line_end_normal(text, cur), VimMode::Normal),
        'w' => consumed_move(next_word_start(text, cur), VimMode::Normal),
        'b' => consumed_move(prev_word_start(text, cur), VimMode::Normal),
        'e' => consumed_move(next_word_end(text, cur), VimMode::Normal),
        'G' => consumed_move(last_line_start(text), VimMode::Normal),
        'g' | 'd' | 'c' | 'y' => {
            state.pending_op = Some(c);
            consumed_move(cur, VimMode::Normal)
        }
        'i' => {
            state.mode = VimMode::Insert;
            consumed_move(cur, VimMode::Insert)
        }
        'a' => {
            state.mode = VimMode::Insert;
            let next = if cur < text.len() && text.as_bytes()[cur] != b'\n' {
                next_char(text, cur)
            } else {
                cur
            };
            consumed_move(next, VimMode::Insert)
        }
        'I' => {
            state.mode = VimMode::Insert;
            consumed_move(first_non_ws_in_line(text, cur), VimMode::Insert)
        }
        'A' => {
            state.mode = VimMode::Insert;
            consumed_move(line_end_of(text, cur), VimMode::Insert)
        }
        'o' => {
            state.mode = VimMode::Insert;
            let le = line_end_of(text, cur);
            let mut out = String::with_capacity(text.len() + 1);
            out.push_str(&text[..le]);
            out.push('\n');
            out.push_str(&text[le..]);
            VimOutcome {
                new_text: Some(out),
                new_cursor: le + 1,
                mode: VimMode::Insert,
                consumed: true,
            }
        }
        'O' => {
            state.mode = VimMode::Insert;
            let ls = line_start_of(text, cur);
            let mut out = String::with_capacity(text.len() + 1);
            out.push_str(&text[..ls]);
            out.push('\n');
            out.push_str(&text[ls..]);
            VimOutcome {
                new_text: Some(out),
                new_cursor: ls,
                mode: VimMode::Insert,
                consumed: true,
            }
        }
        'v' => {
            state.mode = VimMode::Visual;
            state.visual_anchor = Some(cur);
            consumed_move(cur, VimMode::Visual)
        }
        'x' => {
            if cur < text.len() && text.as_bytes()[cur] != b'\n' {
                let end = next_char(text, cur);
                delete_range(state, text, cur..end, false, VimMode::Normal)
            } else {
                consumed_move(cur, VimMode::Normal)
            }
        }
        'D' => {
            let le = line_end_of(text, cur);
            delete_range(state, text, cur..le, false, VimMode::Normal)
        }
        'C' => {
            let le = line_end_of(text, cur);
            delete_range(state, text, cur..le, false, VimMode::Insert)
        }
        'p' => paste_yank(state, text, cur, false),
        'P' => paste_yank(state, text, cur, true),
        'J' => join_next_line(text, cur),
        _ => consumed_move(cur, VimMode::Normal),
    }
}

fn apply_visual_key(
    state: &mut VimState,
    text: &str,
    cur: usize,
    key: &str,
    shift: bool,
) -> VimOutcome {
    if key == "escape" {
        state.mode = VimMode::Normal;
        state.visual_anchor = None;
        return consumed_move(cur, VimMode::Normal);
    }
    let anchor = clamp_char_boundary(text, state.visual_anchor.unwrap_or(cur));
    let Some(c) = normalize_key_char(key, shift) else {
        return VimOutcome {
            new_text: None,
            new_cursor: cur,
            mode: VimMode::Visual,
            consumed: false,
        };
    };
    match c {
        'h' => consumed_move(move_left_in_line(text, cur), VimMode::Visual),
        'l' => consumed_move(move_right_in_line(text, cur), VimMode::Visual),
        'j' => consumed_move(move_vertical(text, cur, 1), VimMode::Visual),
        'k' => consumed_move(move_vertical(text, cur, -1), VimMode::Visual),
        '0' => consumed_move(line_start_of(text, cur), VimMode::Visual),
        '^' => consumed_move(first_non_ws_in_line(text, cur), VimMode::Visual),
        '$' => consumed_move(line_end_normal(text, cur), VimMode::Visual),
        'w' => consumed_move(next_word_start(text, cur), VimMode::Visual),
        'b' => consumed_move(prev_word_start(text, cur), VimMode::Visual),
        'e' => consumed_move(next_word_end(text, cur), VimMode::Visual),
        'G' => consumed_move(last_line_start(text), VimMode::Visual),
        'd' | 'x' => {
            let range = visual_byte_range(text, anchor, cur);
            state.visual_anchor = None;
            delete_range(state, text, range, false, VimMode::Normal)
        }
        'c' => {
            let range = visual_byte_range(text, anchor, cur);
            state.visual_anchor = None;
            delete_range(state, text, range, false, VimMode::Insert)
        }
        'y' => {
            let range = visual_byte_range(text, anchor, cur);
            state.yank_buffer = text[range.clone()].to_string();
            state.yank_linewise = false;
            state.visual_anchor = None;
            state.mode = VimMode::Normal;
            consumed_move(range.start, VimMode::Normal)
        }
        'v' => {
            state.mode = VimMode::Normal;
            state.visual_anchor = None;
            consumed_move(cur, VimMode::Normal)
        }
        _ => consumed_move(cur, VimMode::Visual),
    }
}

fn visual_byte_range(text: &str, anchor: usize, cur: usize) -> Range<usize> {
    let (lo, hi) = if anchor <= cur {
        (anchor, cur)
    } else {
        (cur, anchor)
    };
    let end = if hi < text.len() {
        next_char(text, hi)
    } else {
        hi
    };
    lo..end
}

fn delete_current_line(
    state: &mut VimState,
    text: &str,
    cur: usize,
    enter_insert: bool,
) -> VimOutcome {
    let (ls, le_with_nl) = current_line_full_span(text, cur);
    state.yank_buffer = text[ls..le_with_nl].trim_end_matches('\n').to_string();
    state.yank_linewise = true;

    let (del_start, del_end) = if enter_insert {
        (ls, line_end_of(text, cur))
    } else if le_with_nl == text.len() && ls > 0 {
        // Last line: remove preceding newline so no trailing blank line stays.
        (ls - 1, le_with_nl)
    } else {
        (ls, le_with_nl)
    };

    let mut out = String::with_capacity(text.len());
    out.push_str(&text[..del_start]);
    out.push_str(&text[del_end..]);

    let next_mode = if enter_insert {
        VimMode::Insert
    } else {
        VimMode::Normal
    };
    state.mode = next_mode;
    let next_cur = if enter_insert {
        del_start
    } else {
        clamp_char_boundary(&out, del_start.min(out.len()))
    };
    VimOutcome {
        new_text: Some(out),
        new_cursor: next_cur,
        mode: next_mode,
        consumed: true,
    }
}

fn delete_range(
    state: &mut VimState,
    text: &str,
    range: Range<usize>,
    linewise: bool,
    next_mode: VimMode,
) -> VimOutcome {
    state.mode = next_mode;
    if range.start >= range.end {
        return consumed_move(range.start, next_mode);
    }
    state.yank_buffer = text[range.clone()].to_string();
    state.yank_linewise = linewise;
    let mut out = String::with_capacity(text.len());
    out.push_str(&text[..range.start]);
    out.push_str(&text[range.end..]);
    let next_cur = clamp_char_boundary(&out, range.start.min(out.len()));
    VimOutcome {
        new_text: Some(out),
        new_cursor: next_cur,
        mode: next_mode,
        consumed: true,
    }
}

fn paste_yank(state: &VimState, text: &str, cur: usize, before: bool) -> VimOutcome {
    if state.yank_buffer.is_empty() {
        return consumed_move(cur, VimMode::Normal);
    }
    if state.yank_linewise {
        let mut out = String::with_capacity(text.len() + state.yank_buffer.len() + 1);
        let new_cur = if before {
            let ls = line_start_of(text, cur);
            out.push_str(&text[..ls]);
            out.push_str(&state.yank_buffer);
            out.push('\n');
            out.push_str(&text[ls..]);
            ls
        } else {
            let le = line_end_of(text, cur);
            out.push_str(&text[..le]);
            out.push('\n');
            out.push_str(&state.yank_buffer);
            out.push_str(&text[le..]);
            le + 1
        };
        return VimOutcome {
            new_text: Some(out),
            new_cursor: new_cur,
            mode: VimMode::Normal,
            consumed: true,
        };
    }
    let pos = if before || cur >= text.len() || text.as_bytes()[cur] == b'\n' {
        cur
    } else {
        next_char(text, cur)
    };
    let mut out = String::with_capacity(text.len() + state.yank_buffer.len());
    out.push_str(&text[..pos]);
    out.push_str(&state.yank_buffer);
    out.push_str(&text[pos..]);
    VimOutcome {
        new_text: Some(out),
        new_cursor: pos + state.yank_buffer.len(),
        mode: VimMode::Normal,
        consumed: true,
    }
}

fn join_next_line(text: &str, cur: usize) -> VimOutcome {
    let le = line_end_of(text, cur);
    if le >= text.len() {
        return consumed_move(cur, VimMode::Normal);
    }
    let next_start = le + 1;
    let next_non_ws = text[next_start..]
        .find(|c: char| !matches!(c, ' ' | '\t'))
        .map_or(text.len(), |i| next_start + i);
    let mut out = String::with_capacity(text.len());
    out.push_str(&text[..le]);
    out.push(' ');
    out.push_str(&text[next_non_ws..]);
    VimOutcome {
        new_text: Some(out),
        new_cursor: le,
        mode: VimMode::Normal,
        consumed: true,
    }
}

fn consumed_move(cursor: usize, mode: VimMode) -> VimOutcome {
    VimOutcome {
        new_text: None,
        new_cursor: cursor,
        mode,
        consumed: true,
    }
}

fn normalize_key_char(key: &str, shift: bool) -> Option<char> {
    let mut chars = key.chars();
    let ch = chars.next()?;
    if chars.next().is_some() {
        return None;
    }
    if shift && ch.is_ascii_lowercase() {
        Some(ch.to_ascii_uppercase())
    } else {
        Some(ch)
    }
}

fn clamp_char_boundary(text: &str, offset: usize) -> usize {
    let mut idx = offset.min(text.len());
    while idx > 0 && !text.is_char_boundary(idx) {
        idx -= 1;
    }
    idx
}

fn prev_char(text: &str, idx: usize) -> usize {
    if idx == 0 {
        return 0;
    }
    text[..idx]
        .char_indices()
        .next_back()
        .map_or(0, |(i, _)| i)
}

fn next_char(text: &str, idx: usize) -> usize {
    if idx >= text.len() {
        return text.len();
    }
    text[idx..]
        .chars()
        .next()
        .map_or(text.len(), |c| idx + c.len_utf8())
}

fn line_start_of(text: &str, idx: usize) -> usize {
    text[..idx].rfind('\n').map_or(0, |i| i + 1)
}

fn line_end_of(text: &str, idx: usize) -> usize {
    text[idx..].find('\n').map_or(text.len(), |i| idx + i)
}

fn current_line_full_span(text: &str, idx: usize) -> (usize, usize) {
    let ls = line_start_of(text, idx);
    let le = line_end_of(text, idx);
    let le_nl = if le < text.len() && text.as_bytes()[le] == b'\n' {
        le + 1
    } else {
        le
    };
    (ls, le_nl)
}

fn line_end_normal(text: &str, idx: usize) -> usize {
    let ls = line_start_of(text, idx);
    let le = line_end_of(text, idx);
    if le > ls { prev_char(text, le) } else { ls }
}

fn first_non_ws_in_line(text: &str, idx: usize) -> usize {
    let ls = line_start_of(text, idx);
    let le = line_end_of(text, idx);
    text[ls..le]
        .find(|c: char| !c.is_whitespace())
        .map_or(ls, |rel| ls + rel)
}

fn last_line_start(text: &str) -> usize {
    let trimmed_end = text.strip_suffix('\n').unwrap_or(text);
    trimmed_end.rfind('\n').map_or(0, |i| i + 1)
}

fn move_left_in_line(text: &str, idx: usize) -> usize {
    let ls = line_start_of(text, idx);
    if idx > ls { prev_char(text, idx) } else { ls }
}

fn move_right_in_line(text: &str, idx: usize) -> usize {
    let le = line_end_of(text, idx);
    let next = next_char(text, idx);
    if next < le { next } else { line_end_normal(text, idx) }
}

fn move_vertical(text: &str, idx: usize, delta: isize) -> usize {
    let ls = line_start_of(text, idx);
    let col_chars = text[ls..idx].chars().count();
    let target_ls = if delta < 0 {
        if ls == 0 {
            return idx;
        }
        line_start_of(text, ls - 1)
    } else {
        let le = line_end_of(text, idx);
        if le >= text.len() {
            return idx;
        }
        le + 1
    };
    let target_le = line_end_of(text, target_ls);
    let mut pos = target_ls;
    for _ in 0..col_chars {
        let next = next_char(text, pos);
        if next >= target_le {
            break;
        }
        pos = next;
    }
    pos
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn next_word_start(text: &str, idx: usize) -> usize {
    let mut pos = idx;
    let mut chars = text[pos..].char_indices().peekable();
    let Some((_, first)) = chars.peek().copied() else {
        return text.len();
    };
    if is_word_char(first) {
        while let Some((rel, c)) = chars.peek().copied() {
            if !is_word_char(c) {
                pos = idx + rel;
                break;
            }
            pos = idx + rel + c.len_utf8();
            chars.next();
        }
    } else if !first.is_whitespace() {
        while let Some((rel, c)) = chars.peek().copied() {
            if is_word_char(c) || c.is_whitespace() {
                pos = idx + rel;
                break;
            }
            pos = idx + rel + c.len_utf8();
            chars.next();
        }
    }
    for (rel, c) in text[pos..].char_indices() {
        if !c.is_whitespace() {
            return pos + rel;
        }
    }
    text.len()
}

fn prev_word_start(text: &str, idx: usize) -> usize {
    let mut pos = prev_char(text, idx);
    while pos > 0 {
        let ch = text[pos..].chars().next().unwrap_or(' ');
        if !ch.is_whitespace() {
            break;
        }
        pos = prev_char(text, pos);
    }
    let kind_word = text[pos..].chars().next().is_some_and(is_word_char);
    while pos > 0 {
        let prev = prev_char(text, pos);
        let ch = text[prev..].chars().next().unwrap_or(' ');
        if ch.is_whitespace() || is_word_char(ch) != kind_word {
            break;
        }
        pos = prev;
    }
    pos
}

fn next_word_end(text: &str, idx: usize) -> usize {
    let mut pos = next_char(text, idx);
    while pos < text.len() {
        let ch = text[pos..].chars().next().unwrap_or(' ');
        if !ch.is_whitespace() {
            break;
        }
        pos = next_char(text, pos);
    }
    if pos >= text.len() {
        return text.len();
    }
    let kind_word = text[pos..].chars().next().is_some_and(is_word_char);
    loop {
        let next = next_char(text, pos);
        if next >= text.len() {
            return pos;
        }
        let ch = text[next..].chars().next().unwrap_or(' ');
        if ch.is_whitespace() || is_word_char(ch) != kind_word {
            return pos;
        }
        pos = next;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normal_motions_and_insert_escape_roundtrip() {
        let sql = "SELECT id\nFROM users\nWHERE id = 1;";
        let mut st = VimState::default();

        // `w` moves to `id`, `j` moves down to `FROM users`, `$` to `s`, `0` to `F`.
        let r = apply_vim_key(&mut st, sql, 0, "w", false);
        assert_eq!(&sql[r.new_cursor..r.new_cursor + 2], "id");
        let r = apply_vim_key(&mut st, sql, r.new_cursor, "j", false);
        assert_eq!(byte_offset_to_line_utf16_col(sql, r.new_cursor).0, 1);
        let r = apply_vim_key(&mut st, sql, r.new_cursor, "$", false);
        assert_eq!(&sql[r.new_cursor..r.new_cursor + 1], "s");
        let r = apply_vim_key(&mut st, sql, r.new_cursor, "0", false);
        assert_eq!(&sql[r.new_cursor..r.new_cursor + 4], "FROM");

        // `G` -> last line, `gg` -> top.
        let r = apply_vim_key(&mut st, sql, 0, "g", true);
        assert_eq!(&sql[r.new_cursor..r.new_cursor + 5], "WHERE");
        let _ = apply_vim_key(&mut st, sql, r.new_cursor, "g", false);
        let r = apply_vim_key(&mut st, sql, r.new_cursor, "g", false);
        assert_eq!(r.new_cursor, 0);

        // `i` -> Insert, normal keys pass through, `escape` -> Normal.
        let r = apply_vim_key(&mut st, sql, 3, "i", false);
        assert_eq!(r.mode, VimMode::Insert);
        let pass = apply_vim_key(&mut st, sql, 3, "a", false);
        assert!(!pass.consumed);
        let esc = apply_vim_key(&mut st, sql, 3, "escape", false);
        assert!(esc.consumed);
        assert_eq!(esc.mode, VimMode::Normal);
        assert_eq!(esc.new_cursor, 2);
    }

    #[test]
    fn dd_yy_p_and_visual_delete_work() {
        let mut st = VimState::default();
        let text = "line1\nline2\nline3";

        // `dd` on line2 deletes & yanks line2.
        let _ = apply_vim_key(&mut st, text, 6, "d", false);
        let res = apply_vim_key(&mut st, text, 6, "d", false);
        let text2 = res.new_text.unwrap();
        assert_eq!(text2, "line1\nline3");
        assert_eq!(st.yank_buffer, "line2");

        // `p` pastes line2 below line3.
        let pasted = apply_vim_key(&mut st, &text2, 6, "p", false);
        assert_eq!(pasted.new_text.unwrap(), "line1\nline3\nline2");

        // Visual delete `v` + `l` + `l` + `d` deletes `"lin"`.
        let r = apply_vim_key(&mut st, "line1", 0, "v", false);
        assert_eq!(r.mode, VimMode::Visual);
        let r = apply_vim_key(&mut st, "line1", 0, "l", false);
        let r = apply_vim_key(&mut st, "line1", r.new_cursor, "l", false);
        let del = apply_vim_key(&mut st, "line1", r.new_cursor, "d", false);
        assert_eq!(del.new_text.unwrap(), "e1");
        assert_eq!(del.mode, VimMode::Normal);
    }

    #[test]
    fn escape_in_idle_normal_mode_does_not_consume() {
        let mut st = VimState::default();
        let idle = apply_vim_key(&mut st, "SELECT 1", 0, "escape", false);
        assert!(!idle.consumed);

        let _ = apply_vim_key(&mut st, "SELECT 1", 0, "d", false);
        assert_eq!(st.pending_op, Some('d'));
        let cancel_op = apply_vim_key(&mut st, "SELECT 1", 0, "escape", false);
        assert!(cancel_op.consumed);
        assert_eq!(st.pending_op, None);
    }
}
