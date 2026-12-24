//! GPUI-free MQL statement splitter and pretty-printer.

use crate::sql_spans::StatementSpan;

#[derive(Debug, Clone)]
pub(crate) struct MqlSpanWindow {
    pub span: StatementSpan,
    pub win_start: usize,
    pub win_end: usize,
}

fn line_number_at(src: &str, byte: usize) -> u64 {
    1 + src[..byte].bytes().filter(|&b| b == b'\n').count() as u64
}

fn trim_span(src: &str, raw_start: usize, raw_end: usize) -> Option<(usize, usize)> {
    let slice = &src[raw_start..raw_end];
    let trimmed_start_delta = slice.len() - slice.trim_start().len();
    let trimmed = slice.trim();
    if trimmed.is_empty() {
        return None;
    }
    let start = raw_start + trimmed_start_delta;
    let end = start + trimmed.len();
    Some((start, end))
}

fn strip_leading_mql_comments(mut s: &str) -> &str {
    loop {
        s = s.trim_start();
        if s.starts_with("//") {
            s = match s.find('\n') {
                Some(i) => &s[i + 1..],
                None => return "",
            };
        } else if s.starts_with("/*") {
            s = match s[2..].find("*/") {
                Some(i) => &s[2 + i + 2..],
                None => return "",
            };
        } else {
            return s;
        }
    }
}

/// Peeks past whitespace and JS-style comments (`//...`, `/*...*/`) starting at `pos`
/// and returns the next significant byte, if any.
fn peek_next_code_byte(src: &str, mut pos: usize) -> Option<u8> {
    let bytes = src.as_bytes();
    while pos < bytes.len() {
        if bytes[pos].is_ascii_whitespace() {
            pos += 1;
        } else if bytes[pos..].starts_with(b"//") {
            pos = bytes[pos..]
                .iter()
                .position(|&b| b == b'\n')
                .map_or(bytes.len(), |off| pos + off + 1);
        } else if bytes[pos..].starts_with(b"/*") {
            pos = src[pos + 2..]
                .find("*/")
                .map_or(bytes.len(), |off| pos + 2 + off + 2);
        } else {
            return Some(bytes[pos]);
        }
    }
    None
}

pub(crate) fn split_mql_with_windows(input: &str) -> Vec<MqlSpanWindow> {
    let bytes = input.as_bytes();
    let content_start = if input.starts_with('\u{feff}') {
        '\u{feff}'.len_utf8()
    } else {
        0
    };
    let mut i = content_start;
    let mut stmt_raw_start = i;
    let mut win_start = 0usize;
    let mut depth = 0usize;
    let mut has_code = false;
    let mut out = Vec::new();
    let mut next_index = 1u64;

    let mut push_chunk = |raw_start: usize, raw_end: usize, w_start: usize, w_end: usize| {
        if let Some((start, end)) = trim_span(input, raw_start, raw_end) {
            let trimmed = &input[start..end];
            if !strip_leading_mql_comments(trimmed).is_empty() {
                let span = StatementSpan {
                    index: next_index,
                    start,
                    end,
                    line: line_number_at(input, start),
                    sql: trimmed.to_string(),
                };
                next_index += 1;
                out.push(MqlSpanWindow {
                    span,
                    win_start: w_start,
                    win_end: w_end,
                });
            }
        }
    };

    while i < bytes.len() {
        // Line comment `// ...`
        if bytes[i..].starts_with(b"//") {
            i = bytes[i..]
                .iter()
                .position(|&b| b == b'\n')
                .map_or(bytes.len(), |off| i + off);
            continue;
        }

        // Block comment `/* ... */`
        if bytes[i..].starts_with(b"/*") {
            i = input[i + 2..]
                .find("*/")
                .map_or(bytes.len(), |off| i + 2 + off + 2);
            continue;
        }

        // Quoted string literal (`'...'`, `"..."`, `` `...` ``)
        if matches!(bytes[i], b'\'' | b'"' | b'`') {
            has_code = true;
            let q = bytes[i];
            i += 1;
            while i < bytes.len() {
                if bytes[i] == b'\\' && i + 1 < bytes.len() {
                    let ch = input[i + 1..].chars().next().unwrap();
                    i += 1 + ch.len_utf8();
                } else if bytes[i] == q {
                    i += 1;
                    break;
                } else {
                    let ch = input[i..].chars().next().unwrap();
                    i += ch.len_utf8();
                }
            }
            continue;
        }

        match bytes[i] {
            b'(' | b'{' | b'[' => {
                has_code = true;
                depth += 1;
                i += 1;
            }
            b')' | b'}' | b']' => {
                has_code = true;
                depth = depth.saturating_sub(1);
                i += 1;
            }
            b';' if depth == 0 => {
                let delim_end = i + 1;
                push_chunk(stmt_raw_start, i, win_start, delim_end);
                i = delim_end;
                stmt_raw_start = i;
                win_start = i;
                has_code = false;
            }
            b'\n' if depth == 0 && has_code => {
                let next_byte = peek_next_code_byte(input, i + 1);
                if matches!(next_byte, Some(b) if b != b'.' && b != b';') {
                    push_chunk(stmt_raw_start, i, win_start, i);
                    i += 1;
                    stmt_raw_start = i;
                    win_start = i;
                    has_code = false;
                } else {
                    i += 1;
                }
            }
            b if b.is_ascii_whitespace() => {
                i += 1;
            }
            _ => {
                has_code = true;
                let ch = input[i..].chars().next().unwrap();
                i += ch.len_utf8();
            }
        }
    }

    push_chunk(stmt_raw_start, bytes.len(), win_start, bytes.len());
    out
}

/// Splits a MongoDB MQL script into executable statements with exact byte spans and 1-based line
/// numbers, preserving chained cursor calls, strings, and comments.
pub fn split_mql_statements_with_spans(input: &str) -> Vec<StatementSpan> {
    split_mql_with_windows(input)
        .into_iter()
        .map(|w| w.span)
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum MqlTokKind {
    Ident,
    StringLit,
    Number,
    LineComment,
    BlockComment,
    LBrace,
    RBrace,
    LBracket,
    RBracket,
    LParen,
    RParen,
    Colon,
    Comma,
    Dot,
    Semicolon,
    Operator,
}

#[derive(Debug, Clone)]
struct MqlTok {
    kind: MqlTokKind,
    text: String,
    preceded_by_newline: bool,
}

fn is_mql_ident_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_' || b == b'$'
}

fn is_mql_ident_cont(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'$'
}

fn tokenize_mql(input: &str) -> Vec<MqlTok> {
    let bytes = input.as_bytes();
    let mut i = if input.starts_with('\u{feff}') {
        '\u{feff}'.len_utf8()
    } else {
        0
    };
    let mut tokens = Vec::new();
    let mut saw_newline = false;

    while i < bytes.len() {
        if bytes[i].is_ascii_whitespace() {
            if bytes[i] == b'\n' {
                saw_newline = true;
            }
            i += 1;
            continue;
        }
        let preceded_by_newline = saw_newline;
        saw_newline = false;

        if bytes[i..].starts_with(b"//") {
            let start = i;
            while i < bytes.len() && bytes[i] != b'\n' && bytes[i] != b'\r' {
                i += 1;
            }
            tokens.push(MqlTok {
                kind: MqlTokKind::LineComment,
                text: input[start..i].trim_end().to_string(),
                preceded_by_newline,
            });
            continue;
        }

        if bytes[i..].starts_with(b"/*") {
            let start = i;
            i = input[i + 2..]
                .find("*/")
                .map_or(bytes.len(), |off| i + 2 + off + 2);
            tokens.push(MqlTok {
                kind: MqlTokKind::BlockComment,
                text: input[start..i].to_string(),
                preceded_by_newline,
            });
            continue;
        }

        if matches!(bytes[i], b'\'' | b'"' | b'`') {
            let start = i;
            let q = bytes[i];
            i += 1;
            while i < bytes.len() {
                if bytes[i] == b'\\' && i + 1 < bytes.len() {
                    let ch = input[i + 1..].chars().next().unwrap();
                    i += 1 + ch.len_utf8();
                } else if bytes[i] == q {
                    i += 1;
                    break;
                } else {
                    let ch = input[i..].chars().next().unwrap();
                    i += ch.len_utf8();
                }
            }
            tokens.push(MqlTok {
                kind: MqlTokKind::StringLit,
                text: input[start..i].to_string(),
                preceded_by_newline,
            });
            continue;
        }

        if bytes[i].is_ascii_digit() {
            let start = i;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
            if bytes.get(i) == Some(&b'.') && bytes.get(i + 1).is_some_and(u8::is_ascii_digit) {
                i += 1;
                while i < bytes.len() && bytes[i].is_ascii_digit() {
                    i += 1;
                }
            }
            if bytes.get(i).is_some_and(|b| matches!(b, b'e' | b'E')) {
                let exp_start = i;
                i += 1;
                if bytes.get(i).is_some_and(|b| matches!(b, b'+' | b'-')) {
                    i += 1;
                }
                if bytes.get(i).is_some_and(u8::is_ascii_digit) {
                    while i < bytes.len() && bytes[i].is_ascii_digit() {
                        i += 1;
                    }
                } else {
                    i = exp_start;
                }
            }
            tokens.push(MqlTok {
                kind: MqlTokKind::Number,
                text: input[start..i].to_string(),
                preceded_by_newline,
            });
            continue;
        }

        if is_mql_ident_start(bytes[i]) {
            let start = i;
            while i < bytes.len() && is_mql_ident_cont(bytes[i]) {
                i += 1;
            }
            tokens.push(MqlTok {
                kind: MqlTokKind::Ident,
                text: input[start..i].to_string(),
                preceded_by_newline,
            });
            continue;
        }

        let single = match bytes[i] {
            b'{' => Some((MqlTokKind::LBrace, "{")),
            b'}' => Some((MqlTokKind::RBrace, "}")),
            b'[' => Some((MqlTokKind::LBracket, "[")),
            b']' => Some((MqlTokKind::RBracket, "]")),
            b'(' => Some((MqlTokKind::LParen, "(")),
            b')' => Some((MqlTokKind::RParen, ")")),
            b':' => Some((MqlTokKind::Colon, ":")),
            b',' => Some((MqlTokKind::Comma, ",")),
            b'.' => Some((MqlTokKind::Dot, ".")),
            b';' => Some((MqlTokKind::Semicolon, ";")),
            _ => None,
        };
        if let Some((kind, text)) = single {
            tokens.push(MqlTok {
                kind,
                text: text.to_string(),
                preceded_by_newline,
            });
            i += 1;
            continue;
        }

        let ch = input[i..].chars().next().unwrap();
        tokens.push(MqlTok {
            kind: MqlTokKind::Operator,
            text: ch.to_string(),
            preceded_by_newline,
        });
        i += ch.len_utf8();
    }
    tokens
}

fn push_indent(out: &mut String, spaces: usize) {
    for _ in 0..spaces {
        out.push(' ');
    }
}

/// Pretty-prints one or more MongoDB MQL statements with 2-space indentation for document/array
/// arguments and chained cursor methods.
pub fn format_mql(input: &str) -> String {
    let tokens = tokenize_mql(input);
    if tokens.is_empty() {
        return String::new();
    }

    let mut out = String::with_capacity(input.len() + 32);
    let mut indent = 0usize;
    let mut paren_depth = 0usize;
    let mut chain_indented = false;
    let mut at_line_start = true;
    let mut pending_stmt_gap = false;
    let mut prev_kind: Option<MqlTokKind> = None;
    let mut prev_was_value = false;
    let mut last_op_was_unary = false;

    let mut i = 0usize;
    while i < tokens.len() {
        let tok = &tokens[i];
        let eff_indent = indent + if chain_indented { 2 } else { 0 };

        // Emit blank line between statements separated by `;` (unless inline comment follows).
        if pending_stmt_gap {
            if tok.kind == MqlTokKind::LineComment && !tok.preceded_by_newline {
                out.push(' ');
                out.push_str(&tok.text);
                i += 1;
                continue;
            }
            out.push_str("\n\n");
            at_line_start = true;
            pending_stmt_gap = false;
            chain_indented = false;
            prev_kind = None;
            prev_was_value = false;
            last_op_was_unary = false;
        }

        // Separate newline-delimited top-level statements (without `;`) unless chained with `.`.
        let starts_new_stmt = prev_kind == Some(MqlTokKind::RParen)
            || (prev_kind == Some(MqlTokKind::Ident)
                && tok.kind == MqlTokKind::Ident
                && matches!(tok.text.as_str(), "db" | "use"));
        if indent == 0
            && paren_depth == 0
            && tok.preceded_by_newline
            && starts_new_stmt
            && !matches!(
                tok.kind,
                MqlTokKind::Dot | MqlTokKind::Semicolon | MqlTokKind::LineComment
            )
        {
            out.push_str("\n\n");
            at_line_start = true;
            chain_indented = false;
            prev_kind = None;
            prev_was_value = false;
            last_op_was_unary = false;
        }

        match tok.kind {
            MqlTokKind::LineComment => {
                if tok.preceded_by_newline && !at_line_start {
                    out.push('\n');
                    at_line_start = true;
                }
                if at_line_start {
                    push_indent(&mut out, eff_indent);
                } else {
                    out.push(' ');
                }
                out.push_str(&tok.text);
                out.push('\n');
                at_line_start = true;
                i += 1;
                continue;
            }
            MqlTokKind::BlockComment => {
                if at_line_start {
                    push_indent(&mut out, eff_indent);
                } else if !matches!(prev_kind, Some(MqlTokKind::LParen | MqlTokKind::LBracket)) {
                    out.push(' ');
                }
                out.push_str(&tok.text);
                at_line_start = false;
                i += 1;
                continue;
            }
            MqlTokKind::Semicolon => {
                out.push(';');
                at_line_start = false;
                prev_kind = Some(MqlTokKind::Semicolon);
                prev_was_value = false;
                last_op_was_unary = false;
                indent = 0;
                paren_depth = 0;
                chain_indented = false;
                if i + 1 < tokens.len() {
                    pending_stmt_gap = true;
                }
                i += 1;
                continue;
            }
            MqlTokKind::Dot => {
                if prev_kind == Some(MqlTokKind::RParen)
                    && paren_depth == 0
                    && indent == 0
                    && tokens
                        .get(i + 1)
                        .is_some_and(|n| n.kind == MqlTokKind::Ident)
                {
                    if !at_line_start {
                        out.push('\n');
                    }
                    push_indent(&mut out, 2);
                    out.push('.');
                    chain_indented = true;
                } else {
                    if at_line_start {
                        push_indent(&mut out, eff_indent);
                    }
                    out.push('.');
                }
                at_line_start = false;
                prev_kind = Some(MqlTokKind::Dot);
                prev_was_value = false;
                last_op_was_unary = false;
                i += 1;
                continue;
            }
            MqlTokKind::LBrace => {
                if at_line_start {
                    push_indent(&mut out, eff_indent);
                } else if matches!(prev_kind, Some(MqlTokKind::Colon | MqlTokKind::Comma)) {
                    if !out.ends_with(' ') {
                        out.push(' ');
                    }
                }
                if tokens
                    .get(i + 1)
                    .is_some_and(|n| n.kind == MqlTokKind::RBrace)
                {
                    out.push_str("{}");
                    at_line_start = false;
                    prev_kind = Some(MqlTokKind::RBrace);
                    prev_was_value = true;
                    last_op_was_unary = false;
                    i += 2;
                    continue;
                }
                out.push('{');
                out.push('\n');
                indent += 2;
                at_line_start = true;
                prev_kind = Some(MqlTokKind::LBrace);
                prev_was_value = false;
                last_op_was_unary = false;
                i += 1;
                continue;
            }
            MqlTokKind::RBrace => {
                indent = indent.saturating_sub(2);
                let close_indent = indent + if chain_indented { 2 } else { 0 };
                if !at_line_start {
                    out.push('\n');
                }
                push_indent(&mut out, close_indent);
                out.push('}');
                at_line_start = false;
                prev_kind = Some(MqlTokKind::RBrace);
                prev_was_value = true;
                last_op_was_unary = false;
                i += 1;
                continue;
            }
            MqlTokKind::LBracket => {
                if at_line_start {
                    push_indent(&mut out, eff_indent);
                } else if matches!(prev_kind, Some(MqlTokKind::Colon | MqlTokKind::Comma)) {
                    if !out.ends_with(' ') {
                        out.push(' ');
                    }
                }
                if tokens
                    .get(i + 1)
                    .is_some_and(|n| n.kind == MqlTokKind::RBracket)
                {
                    out.push_str("[]");
                    at_line_start = false;
                    prev_kind = Some(MqlTokKind::RBracket);
                    prev_was_value = true;
                    last_op_was_unary = false;
                    i += 2;
                    continue;
                }
                out.push('[');
                out.push('\n');
                indent += 2;
                at_line_start = true;
                prev_kind = Some(MqlTokKind::LBracket);
                prev_was_value = false;
                last_op_was_unary = false;
                i += 1;
                continue;
            }
            MqlTokKind::RBracket => {
                indent = indent.saturating_sub(2);
                let close_indent = indent + if chain_indented { 2 } else { 0 };
                if !at_line_start {
                    out.push('\n');
                }
                push_indent(&mut out, close_indent);
                out.push(']');
                at_line_start = false;
                prev_kind = Some(MqlTokKind::RBracket);
                prev_was_value = true;
                last_op_was_unary = false;
                i += 1;
                continue;
            }
            MqlTokKind::LParen => {
                if at_line_start {
                    push_indent(&mut out, eff_indent);
                }
                out.push('(');
                paren_depth += 1;
                at_line_start = false;
                prev_kind = Some(MqlTokKind::LParen);
                prev_was_value = false;
                last_op_was_unary = false;
                i += 1;
                continue;
            }
            MqlTokKind::RParen => {
                paren_depth = paren_depth.saturating_sub(1);
                out.push(')');
                at_line_start = false;
                prev_kind = Some(MqlTokKind::RParen);
                prev_was_value = true;
                last_op_was_unary = false;
                i += 1;
                continue;
            }
            MqlTokKind::Colon => {
                out.push_str(": ");
                at_line_start = false;
                prev_kind = Some(MqlTokKind::Colon);
                prev_was_value = false;
                last_op_was_unary = false;
                i += 1;
                continue;
            }
            MqlTokKind::Comma => {
                out.push(',');
                let inline_comment_next = tokens
                    .get(i + 1)
                    .is_some_and(|n| n.kind == MqlTokKind::LineComment && !n.preceded_by_newline);
                if indent > 0 && !inline_comment_next {
                    out.push('\n');
                    at_line_start = true;
                } else {
                    out.push(' ');
                    at_line_start = false;
                }
                prev_kind = Some(MqlTokKind::Comma);
                prev_was_value = false;
                last_op_was_unary = false;
                i += 1;
                continue;
            }
            MqlTokKind::Ident | MqlTokKind::StringLit | MqlTokKind::Number | MqlTokKind::Operator => {
                let need_space = !(at_line_start
                    || out.ends_with(' ')
                    || matches!(
                        prev_kind,
                        None | Some(
                            MqlTokKind::LParen
                                | MqlTokKind::Dot
                                | MqlTokKind::Colon
                                | MqlTokKind::Comma
                        )
                    )
                    || (tok.kind == MqlTokKind::Number && last_op_was_unary));
                if at_line_start {
                    push_indent(&mut out, eff_indent);
                } else if need_space {
                    out.push(' ');
                }
                out.push_str(&tok.text);
                at_line_start = false;
                let is_unary = tok.kind == MqlTokKind::Operator
                    && matches!(tok.text.as_str(), "-" | "+")
                    && !prev_was_value;
                prev_was_value = matches!(
                    tok.kind,
                    MqlTokKind::Ident | MqlTokKind::StringLit | MqlTokKind::Number
                );
                last_op_was_unary = is_unary;
                prev_kind = Some(tok.kind.clone());
                i += 1;
                continue;
            }
        }
    }

    out.trim_end().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_multi_statement_mql_preserving_chains_and_strings() {
        let src =
            "db.users.find({ note: 'a;b' }).limit(5);\n\ndb.orders.countDocuments({ paid: true })";
        let spans = split_mql_statements_with_spans(src);
        assert_eq!(spans.len(), 2);
        assert!(spans[0].sql.ends_with(".limit(5)"));
        assert_eq!(spans[0].line, 1);
        assert_eq!(&src[spans[0].start..spans[0].end], spans[0].sql);
        assert_eq!(spans[1].sql, "db.orders.countDocuments({ paid: true })");
        assert_eq!(spans[1].line, 3);
        assert_eq!(&src[spans[1].start..spans[1].end], spans[1].sql);
    }

    #[test]
    fn splits_newline_separated_mql_without_breaking_multiline_chains() {
        let src = "db.users.find({ active: true })\n  .sort({ age: -1 })\n  .limit(5)\n\ndb.orders.find({ total: { $gt: 10 } })";
        let spans = split_mql_statements_with_spans(src);
        assert_eq!(spans.len(), 2, "{spans:?}");
        assert!(spans[0].sql.contains(".sort({ age: -1 })"));
        assert!(spans[0].sql.ends_with(".limit(5)"));
        assert_eq!(spans[1].sql, "db.orders.find({ total: { $gt: 10 } })");
    }

    #[test]
    fn ignores_comments_only_and_handles_comments_with_semicolons() {
        assert!(split_mql_statements_with_spans("// comment;\n/* block ; */\n  ").is_empty());

        let src = "// header comment;\ndb.users.find({ /* ; */ a: \"x;y\" });\n// trailing";
        let spans = split_mql_statements_with_spans(src);
        assert_eq!(spans.len(), 1, "{spans:?}");
        assert!(spans[0].sql.contains("db.users.find"));
    }

    #[test]
    fn formats_mql_arguments_and_chains() {
        let out = format_mql(r#"db.users.find({"active":true}).sort({"age":-1}).limit(10)"#);
        assert!(out.contains("db.users.find("), "{out}");
        assert!(out.contains("\n  .sort("), "{out}");
        assert!(out.contains("\n  .limit(10)"), "{out}");
        // Idempotent
        assert_eq!(format_mql(&out), out);
    }

    #[test]
    fn formats_mql_aggregate_pipeline_and_helpers_idempotently() {
        let raw = "db.orders.aggregate([{$match:{status:'paid',createdAt:{$gte:ISODate('2025-01-01T00:00:00Z')}}},{$group:{_id:'$customer',total:{$sum:'$amount'}}}]).maxTimeMS(5000)";
        let out = format_mql(raw);
        assert!(out.contains("ISODate('2025-01-01T00:00:00Z')"), "{out}");
        assert!(out.contains("\n  .maxTimeMS(5000)"), "{out}");
        assert_eq!(format_mql(&out), out);
    }

    #[test]
    fn formats_multiple_mql_statements_and_empty_input() {
        assert_eq!(format_mql("   \n  "), "");
        let raw = "db.users.find({}); db.orders.countDocuments({paid:true});";
        let out = format_mql(raw);
        assert!(
            out.contains("db.users.find({});\n\ndb.orders.countDocuments("),
            "{out}"
        );
        assert_eq!(format_mql(&out), out);
    }
}
