//! Pure-Rust, lossless SQL formatter (GPUI-free).
//!
//! Preserves comments (`--`, MySQL `#`, `/* ... */`, MySQL `/*! ... */`), named `:param`
//! placeholders, PostgreSQL `::` casts and `$tag$...$tag$` dollar-quoted bodies, strings,
//! quoted identifiers, and post-dot identifiers (`u.order`) verbatim, and is idempotent.

use manta_core::connection::EngineKind;
use manta_core::engine_spec::{BindParamStyle, ClassifierKind, IdentQuoteStyle, SqlParserDialectKind};

#[derive(Debug, Clone, PartialEq, Eq)]
enum TokKind {
    Word,
    QuotedIdent,
    StringLit,
    DollarString,
    Param,
    Cast,
    LineComment,
    BlockComment,
    Number,
    Dot,
    Comma,
    Semicolon,
    LParen,
    RParen,
    Operator,
}

#[derive(Debug, Clone)]
struct Tok {
    kind: TokKind,
    text: String,
    preceded_by_newline: bool,
}

impl Tok {
    fn is_word(&self, kw: &str) -> bool {
        self.kind == TokKind::Word && self.text.eq_ignore_ascii_case(kw)
    }
}

fn is_word_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_'
}

fn is_word_cont(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn is_sql_keyword(w: &str) -> bool {
    matches!(
        w.to_ascii_uppercase().as_str(),
        "ADD"
            | "ALL"
            | "ALTER"
            | "ANALYZE"
            | "AND"
            | "ANY"
            | "AS"
            | "ASC"
            | "AVG"
            | "BEGIN"
            | "BETWEEN"
            | "BY"
            | "CASCADE"
            | "CASE"
            | "CAST"
            | "CHECK"
            | "COALESCE"
            | "COLUMN"
            | "COMMIT"
            | "CONFLICT"
            | "CONSTRAINT"
            | "COUNT"
            | "CREATE"
            | "CROSS"
            | "DATABASE"
            | "DEFAULT"
            | "DELETE"
            | "DESC"
            | "DESCRIBE"
            | "DISTINCT"
            | "DO"
            | "DROP"
            | "ELSE"
            | "END"
            | "ESCAPE"
            | "EXCEPT"
            | "EXISTS"
            | "EXPLAIN"
            | "FALSE"
            | "FETCH"
            | "FILTER"
            | "FIRST"
            | "FOR"
            | "FOREIGN"
            | "FROM"
            | "FULL"
            | "FUNCTION"
            | "GROUP"
            | "HAVING"
            | "IF"
            | "ILIKE"
            | "IN"
            | "INDEX"
            | "INNER"
            | "INSERT"
            | "INTERSECT"
            | "INTO"
            | "IS"
            | "JOIN"
            | "KEY"
            | "LANGUAGE"
            | "LAST"
            | "LATERAL"
            | "LEFT"
            | "LIKE"
            | "LIMIT"
            | "MATCHED"
            | "MATERIALIZED"
            | "MAX"
            | "MERGE"
            | "MIN"
            | "NATURAL"
            | "NEXT"
            | "NOT"
            | "NOTHING"
            | "NULL"
            | "NULLIF"
            | "NULLS"
            | "OFFSET"
            | "ON"
            | "ONLY"
            | "OR"
            | "ORDER"
            | "OUTER"
            | "OVER"
            | "PARTITION"
            | "PRAGMA"
            | "PRIMARY"
            | "PROCEDURE"
            | "RECURSIVE"
            | "REFERENCES"
            | "RELEASE"
            | "RENAME"
            | "REPLACE"
            | "RESTRICT"
            | "RETURNING"
            | "RETURNS"
            | "RIGHT"
            | "ROLLBACK"
            | "ROWS"
            | "SAVEPOINT"
            | "SCHEMA"
            | "SELECT"
            | "SET"
            | "SHOW"
            | "SIMILAR"
            | "SOME"
            | "START"
            | "SUM"
            | "TABLE"
            | "TEMP"
            | "TEMPORARY"
            | "THEN"
            | "TO"
            | "TRANSACTION"
            | "TRIGGER"
            | "TRUE"
            | "TRUNCATE"
            | "UNION"
            | "UNIQUE"
            | "UNNEST"
            | "UPDATE"
            | "USE"
            | "USING"
            | "VACUUM"
            | "VALUES"
            | "VIEW"
            | "WHEN"
            | "WHERE"
            | "WINDOW"
            | "WITH"
    )
}

/// Keywords that take a space before `(` (as opposed to function names like `COUNT(...)`).
fn space_before_lparen_keyword(w: &str) -> bool {
    matches!(
        w.to_ascii_uppercase().as_str(),
        "AND"
            | "AS"
            | "BETWEEN"
            | "CASE"
            | "ELSE"
            | "EXISTS"
            | "FILTER"
            | "FROM"
            | "HAVING"
            | "IN"
            | "INTO"
            | "JOIN"
            | "LIKE"
            | "ILIKE"
            | "NOT"
            | "ON"
            | "OR"
            | "OVER"
            | "RETURNING"
            | "SELECT"
            | "SET"
            | "THEN"
            | "USING"
            | "VALUES"
            | "WHEN"
            | "WHERE"
            | "WITH"
    )
}

fn tokenize(engine: EngineKind, input: &str) -> Vec<Tok> {
    let sql_spec = engine.spec().sql;
    let hash_comments = sql_spec.is_some_and(|s| s.supports_hash_comments);
    let dollar_quoting = sql_spec.is_some_and(|s| s.supports_dollar_quoting);
    let dollar_params = sql_spec.is_some_and(|s| s.param_style == BindParamStyle::DollarNumbered);
    let backtick_ident = sql_spec.is_some_and(|s| s.quote_style == IdentQuoteStyle::Backtick);
    let is_mysql_dialect =
        sql_spec.is_some_and(|s| s.parser_dialect == SqlParserDialectKind::MySql);
    let is_pg_dialect =
        sql_spec.is_some_and(|s| s.parser_dialect == SqlParserDialectKind::Postgres);
    let bytes = input.as_bytes();
    let mut i = 0usize;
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

        // Line comment (`--` or MySQL `#`)
        if bytes[i..].starts_with(b"--") || (hash_comments && bytes[i] == b'#') {
            let start = i;
            while i < bytes.len() && bytes[i] != b'\n' && bytes[i] != b'\r' {
                i += 1;
            }
            tokens.push(Tok {
                kind: TokKind::LineComment,
                text: input[start..i].trim_end().to_string(),
                preceded_by_newline,
            });
            continue;
        }

        // Block comment (`/* ... */` nested on PG, and MySQL `/*! ... */`)
        if bytes[i..].starts_with(b"/*") {
            let start = i;
            let mut depth = 1usize;
            i += 2;
            while i < bytes.len() && depth > 0 {
                if is_pg_dialect && bytes[i..].starts_with(b"/*") {
                    depth += 1;
                    i += 2;
                } else if bytes[i..].starts_with(b"*/") {
                    depth -= 1;
                    i += 2;
                } else {
                    let ch = input[i..].chars().next().unwrap();
                    i += ch.len_utf8();
                }
            }
            tokens.push(Tok {
                kind: TokKind::BlockComment,
                text: input[start..i].to_string(),
                preceded_by_newline,
            });
            continue;
        }

        // PostgreSQL dollar-quoted string (`$tag$...$tag$`) or positional param (`$1`, `$2`)
        if bytes[i] == b'$' {
            if dollar_params && bytes.get(i + 1).is_some_and(u8::is_ascii_digit) {
                let start = i;
                i += 2;
                while i < bytes.len() && bytes[i].is_ascii_digit() {
                    i += 1;
                }
                tokens.push(Tok {
                    kind: TokKind::Param,
                    text: input[start..i].to_string(),
                    preceded_by_newline,
                });
                continue;
            }
            if dollar_quoting {
                let mut j = i + 1;
                if j < bytes.len() && is_word_start(bytes[j]) {
                    j += 1;
                    while j < bytes.len() && is_word_cont(bytes[j]) {
                        j += 1;
                    }
                }
                if bytes.get(j) == Some(&b'$') {
                    let start = i;
                    let tag = &bytes[i..=j];
                    let mut k = j + 1;
                    while k < bytes.len() && !bytes[k..].starts_with(tag) {
                        k += 1;
                    }
                    i = if k < bytes.len() {
                        k + tag.len()
                    } else {
                        bytes.len()
                    };
                    tokens.push(Tok {
                        kind: TokKind::DollarString,
                        text: input[start..i].to_string(),
                        preceded_by_newline,
                    });
                    continue;
                }
            }
        }

        // MySQL / MariaDB user & system variables (`@var`, `@@var`)
        if is_mysql_dialect && bytes[i] == b'@' {
            let start = i;
            let next_after_at = if bytes.get(i + 1) == Some(&b'@') {
                i + 2
            } else {
                i + 1
            };
            if bytes.get(next_after_at).is_some_and(|&b| is_word_start(b)) {
                i = next_after_at + 1;
                while i < bytes.len() && is_word_cont(bytes[i]) {
                    i += 1;
                }
                tokens.push(Tok {
                    kind: TokKind::Param,
                    text: input[start..i].to_string(),
                    preceded_by_newline,
                });
                continue;
            }
        }

        // Prefixed string literal (`E'...'`, `B'...'`, `X'...'`, `N'...'`)
        if matches!(
            bytes[i],
            b'E' | b'e' | b'B' | b'b' | b'X' | b'x' | b'N' | b'n'
        ) && bytes.get(i + 1) == Some(&b'\'')
        {
            let start = i;
            let pg_e = is_pg_dialect && matches!(bytes[i], b'E' | b'e');
            let esc = is_mysql_dialect || pg_e;
            i += 2;
            while i < bytes.len() {
                if esc && bytes[i] == b'\\' && i + 1 < bytes.len() {
                    let ch = input[i + 1..].chars().next().unwrap();
                    i += 1 + ch.len_utf8();
                } else if bytes[i] == b'\'' {
                    if bytes.get(i + 1) == Some(&b'\'') {
                        i += 2;
                    } else {
                        i += 1;
                        break;
                    }
                } else {
                    let ch = input[i..].chars().next().unwrap();
                    i += ch.len_utf8();
                }
            }
            tokens.push(Tok {
                kind: TokKind::StringLit,
                text: input[start..i].to_string(),
                preceded_by_newline,
            });
            continue;
        }

        // Single-quoted string literal
        if bytes[i] == b'\'' {
            let start = i;
            i += 1;
            while i < bytes.len() {
                if is_mysql_dialect && bytes[i] == b'\\' && i + 1 < bytes.len() {
                    let ch = input[i + 1..].chars().next().unwrap();
                    i += 1 + ch.len_utf8();
                } else if bytes[i] == b'\'' {
                    if bytes.get(i + 1) == Some(&b'\'') {
                        i += 2;
                    } else {
                        i += 1;
                        break;
                    }
                } else {
                    let ch = input[i..].chars().next().unwrap();
                    i += ch.len_utf8();
                }
            }
            tokens.push(Tok {
                kind: TokKind::StringLit,
                text: input[start..i].to_string(),
                preceded_by_newline,
            });
            continue;
        }

        // Quoted identifier (`"..."` or backtick `` `...` ``)
        if bytes[i] == b'"' || (backtick_ident && bytes[i] == b'`') {
            let q = bytes[i];
            let start = i;
            i += 1;
            while i < bytes.len() {
                if bytes[i] == q {
                    if bytes.get(i + 1) == Some(&q) {
                        i += 2;
                    } else {
                        i += 1;
                        break;
                    }
                } else {
                    let ch = input[i..].chars().next().unwrap();
                    i += ch.len_utf8();
                }
            }
            tokens.push(Tok {
                kind: TokKind::QuotedIdent,
                text: input[start..i].to_string(),
                preceded_by_newline,
            });
            continue;
        }

        // PostgreSQL cast `::`
        if bytes[i..].starts_with(b"::") {
            tokens.push(Tok {
                kind: TokKind::Cast,
                text: "::".to_string(),
                preceded_by_newline,
            });
            i += 2;
            continue;
        }

        // Named parameter `:name`
        if bytes[i] == b':' && bytes.get(i + 1).is_some_and(|&b| is_word_start(b)) {
            let start = i;
            i += 2;
            while i < bytes.len() && is_word_cont(bytes[i]) {
                i += 1;
            }
            tokens.push(Tok {
                kind: TokKind::Param,
                text: input[start..i].to_string(),
                preceded_by_newline,
            });
            continue;
        }

        // Numbers (including decimals like `12.34` and scientific `1e-5`)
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
            tokens.push(Tok {
                kind: TokKind::Number,
                text: input[start..i].to_string(),
                preceded_by_newline,
            });
            continue;
        }

        // Words (ASCII identifiers / keywords)
        if is_word_start(bytes[i]) {
            let start = i;
            while i < bytes.len() && is_word_cont(bytes[i]) {
                i += 1;
            }
            tokens.push(Tok {
                kind: TokKind::Word,
                text: input[start..i].to_string(),
                preceded_by_newline,
            });
            continue;
        }

        // Single punctuation
        match bytes[i] {
            b'.' => {
                tokens.push(Tok {
                    kind: TokKind::Dot,
                    text: ".".into(),
                    preceded_by_newline,
                });
                i += 1;
                continue;
            }
            b',' => {
                tokens.push(Tok {
                    kind: TokKind::Comma,
                    text: ",".into(),
                    preceded_by_newline,
                });
                i += 1;
                continue;
            }
            b';' => {
                tokens.push(Tok {
                    kind: TokKind::Semicolon,
                    text: ";".into(),
                    preceded_by_newline,
                });
                i += 1;
                continue;
            }
            b'(' => {
                tokens.push(Tok {
                    kind: TokKind::LParen,
                    text: "(".into(),
                    preceded_by_newline,
                });
                i += 1;
                continue;
            }
            b')' => {
                tokens.push(Tok {
                    kind: TokKind::RParen,
                    text: ")".into(),
                    preceded_by_newline,
                });
                i += 1;
                continue;
            }
            _ => {}
        }

        // Multi-char operators
        let multi = [
            "->>", "#>>", "||/", "<=>", "<>", "!=", "<=", ">=", "||", "->", "#>", "@>", "<@", "?&",
            "?|", "&&", ":=",
        ];
        if let Some(op) = multi.iter().find(|op| bytes[i..].starts_with(op.as_bytes())) {
            tokens.push(Tok {
                kind: TokKind::Operator,
                text: (*op).to_string(),
                preceded_by_newline,
            });
            i += op.len();
            continue;
        }

        // Single-char operator / fallback char
        let ch = input[i..].chars().next().unwrap();
        tokens.push(Tok {
            kind: TokKind::Operator,
            text: ch.to_string(),
            preceded_by_newline,
        });
        i += ch.len_utf8();
    }
    tokens
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ParenKind {
    Root,
    Block,
    Inline,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Clause {
    None,
    With,
    Select,
    From,
    Join,
    Where,
    Set,
    Other,
}

#[derive(Debug, Clone, Copy)]
struct Level {
    base_indent: usize,
    clause: Clause,
    paren_kind: ParenKind,
    in_between: bool,
    stmt_started: bool,
}

fn next_non_comment(tokens: &[Tok], mut idx: usize) -> Option<&Tok> {
    while idx < tokens.len() {
        if !matches!(tokens[idx].kind, TokKind::LineComment | TokKind::BlockComment) {
            return Some(&tokens[idx]);
        }
        idx += 1;
    }
    None
}

fn push_indent(out: &mut String, spaces: usize) {
    for _ in 0..spaces {
        out.push(' ');
    }
}

fn format_redis_cli(input: &str) -> String {
    let lines: Vec<&str> = input
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    lines.join("\n")
}

/// Formats one or more queries according to `engine.spec().classifier`:
/// - SQL engines: uppercase keywords, 2-space clause/subquery indentation, blank-line separation.
/// - MongoDB MQL: 2-space pretty-printed arguments and chained cursor calls.
/// - Redis CLI: trimmed non-empty command lines.
pub fn format_sql(engine: EngineKind, input: &str) -> String {
    match engine.spec().classifier {
        ClassifierKind::Sql => {}
        ClassifierKind::MongoMql => return crate::mql_format::format_mql(input),
        ClassifierKind::RedisCli => return format_redis_cli(input),
    }
    let tokens = tokenize(engine, input);
    if tokens.is_empty() {
        return String::new();
    }

    let mut out = String::with_capacity(input.len() + 32);
    let mut stack = vec![Level {
        base_indent: 0,
        clause: Clause::None,
        paren_kind: ParenKind::Root,
        in_between: false,
        stmt_started: false,
    }];

    let mut prev_non_comment_kind: Option<TokKind> = None;
    let mut prev_non_comment_upper: Option<String> = None;
    let mut prev_was_value = false;
    let mut last_op_was_unary_sign = false;
    let mut at_line_start = true;
    let mut pending_stmt_gap = false;

    let mut i = 0usize;
    while i < tokens.len() {
        let tok = &tokens[i];
        let level = *stack.last().unwrap();
        let is_top_like = matches!(level.paren_kind, ParenKind::Root | ParenKind::Block);

        // Emit pending blank line between statements unless this is an inline trailing comment
        // on the same line as the previous semicolon.
        if pending_stmt_gap {
            if tok.kind == TokKind::LineComment && !tok.preceded_by_newline {
                out.push(' ');
                out.push_str(&tok.text);
                i += 1;
                continue;
            }
            out.push_str("\n\n");
            at_line_start = true;
            pending_stmt_gap = false;
            prev_non_comment_kind = None;
            prev_non_comment_upper = None;
            prev_was_value = false;
            last_op_was_unary_sign = false;
            let top = stack.last_mut().unwrap();
            top.clause = Clause::None;
            top.in_between = false;
            top.stmt_started = false;
        }

        // Line comment (`--` / `#`)
        if tok.kind == TokKind::LineComment {
            if tok.preceded_by_newline && !at_line_start {
                out.push('\n');
                at_line_start = true;
            }
            if at_line_start {
                let ind = if matches!(level.clause, Clause::Select | Clause::Where | Clause::Set)
                    && level.stmt_started
                {
                    level.base_indent + 2
                } else {
                    level.base_indent
                };
                push_indent(&mut out, ind);
            } else {
                out.push(' ');
            }
            out.push_str(&tok.text);
            out.push('\n');
            at_line_start = true;
            i += 1;
            continue;
        }

        // Block comment (`/* ... */` or MySQL `/*! ... */`)
        if tok.kind == TokKind::BlockComment {
            let is_mysql_cond = engine
                .spec()
                .sql
                .is_some_and(|s| s.parser_dialect == SqlParserDialectKind::MySql)
                && tok.text.starts_with("/*!");
            if at_line_start {
                let ind = if !is_mysql_cond
                    && matches!(level.clause, Clause::Select | Clause::Where | Clause::Set)
                    && level.stmt_started
                {
                    level.base_indent + 2
                } else {
                    level.base_indent
                };
                push_indent(&mut out, ind);
            } else if !matches!(prev_non_comment_kind, Some(TokKind::LParen)) {
                out.push(' ');
            }
            out.push_str(&tok.text);
            at_line_start = false;
            if is_mysql_cond {
                stack.last_mut().unwrap().stmt_started = true;
                prev_non_comment_kind = Some(TokKind::BlockComment);
                prev_non_comment_upper = None;
            }
            i += 1;
            continue;
        }

        // Semicolon
        if tok.kind == TokKind::Semicolon {
            out.push(';');
            at_line_start = false;
            prev_non_comment_kind = Some(TokKind::Semicolon);
            prev_non_comment_upper = None;
            prev_was_value = false;
            last_op_was_unary_sign = false;
            // Reset any unclosed parens back to root.
            stack.truncate(1);
            if i + 1 < tokens.len() {
                pending_stmt_gap = true;
            }
            i += 1;
            continue;
        }

        // Dot (`.`) — no space before or after
        if tok.kind == TokKind::Dot {
            out.push('.');
            at_line_start = false;
            prev_non_comment_kind = Some(TokKind::Dot);
            prev_non_comment_upper = None;
            prev_was_value = false;
            last_op_was_unary_sign = false;
            i += 1;
            continue;
        }

        // Cast (`::`) — no space before or after
        if tok.kind == TokKind::Cast {
            out.push_str("::");
            at_line_start = false;
            prev_non_comment_kind = Some(TokKind::Cast);
            prev_non_comment_upper = None;
            prev_was_value = false;
            last_op_was_unary_sign = false;
            i += 1;
            continue;
        }

        // Comma (`,`)
        if tok.kind == TokKind::Comma {
            out.push(',');
            let inline_comment_next = tokens
                .get(i + 1)
                .is_some_and(|n| n.kind == TokKind::LineComment && !n.preceded_by_newline);
            if !inline_comment_next
                && is_top_like
                && matches!(level.clause, Clause::Select | Clause::Set | Clause::With)
            {
                out.push('\n');
                at_line_start = true;
            }
            prev_non_comment_kind = Some(TokKind::Comma);
            prev_non_comment_upper = None;
            prev_was_value = false;
            last_op_was_unary_sign = false;
            i += 1;
            continue;
        }

        // Left paren `(`
        if tok.kind == TokKind::LParen {
            let need_space = if at_line_start
                || matches!(
                    prev_non_comment_kind,
                    Some(TokKind::LParen | TokKind::Dot | TokKind::Cast)
                ) {
                false
            } else if prev_non_comment_kind == Some(TokKind::Word) {
                prev_non_comment_upper
                    .as_deref()
                    .is_some_and(space_before_lparen_keyword)
            } else {
                true
            };
            if at_line_start {
                let ind = if is_top_like
                    && level.stmt_started
                    && matches!(level.clause, Clause::Select | Clause::Where | Clause::Set)
                {
                    level.base_indent + 2
                } else {
                    level.base_indent
                };
                push_indent(&mut out, ind);
            } else if need_space {
                out.push(' ');
            }
            out.push('(');

            let is_subquery = next_non_comment(&tokens, i + 1)
                .is_some_and(|t| t.is_word("SELECT") || t.is_word("WITH"));
            if is_subquery {
                let next_indent = level.base_indent + 2;
                stack.push(Level {
                    base_indent: next_indent,
                    clause: Clause::None,
                    paren_kind: ParenKind::Block,
                    in_between: false,
                    stmt_started: false,
                });
                out.push('\n');
                at_line_start = true;
            } else {
                stack.push(Level {
                    base_indent: level.base_indent,
                    clause: Clause::None,
                    paren_kind: ParenKind::Inline,
                    in_between: false,
                    stmt_started: false,
                });
                at_line_start = false;
            }
            prev_non_comment_kind = Some(TokKind::LParen);
            prev_non_comment_upper = None;
            prev_was_value = false;
            last_op_was_unary_sign = false;
            i += 1;
            continue;
        }

        // Right paren `)`
        if tok.kind == TokKind::RParen {
            let popped = if stack.len() > 1 {
                stack.pop().unwrap()
            } else {
                level
            };
            let new_level = *stack.last().unwrap();
            if popped.paren_kind == ParenKind::Block {
                if !at_line_start {
                    out.push('\n');
                }
                push_indent(&mut out, new_level.base_indent);
                out.push(')');
                at_line_start = false;
            } else {
                out.push(')');
                at_line_start = false;
            }
            prev_non_comment_kind = Some(TokKind::RParen);
            prev_non_comment_upper = None;
            prev_was_value = true;
            last_op_was_unary_sign = false;
            i += 1;
            continue;
        }

        // Words (potential keywords & major clauses)
        if tok.kind == TokKind::Word {
            let after_dot_or_cast =
                matches!(prev_non_comment_kind, Some(TokKind::Dot | TokKind::Cast));
            let upper = tok.text.to_ascii_uppercase();

            // Check compound & single major clause keywords at Root/Block level.
            if !after_dot_or_cast && is_top_like {
                let next1 = next_non_comment(&tokens, i + 1);
                let next2 = next_non_comment(&tokens, i + 2);

                // Compound JOINs: `LEFT [OUTER] JOIN`, `RIGHT [OUTER] JOIN`, `FULL [OUTER] JOIN`,
                // `INNER JOIN`, `CROSS JOIN`, `NATURAL JOIN`
                let is_join_prefix = match upper.as_str() {
                    "LEFT" | "RIGHT" | "FULL" => {
                        next1.is_some_and(|t| t.is_word("JOIN"))
                            || (next1.is_some_and(|t| t.is_word("OUTER"))
                                && next2.is_some_and(|t| t.is_word("JOIN")))
                    }
                    "INNER" | "CROSS" | "NATURAL" => next1.is_some_and(|t| t.is_word("JOIN")),
                    "JOIN" => !matches!(
                        prev_non_comment_upper.as_deref(),
                        Some("LEFT" | "RIGHT" | "FULL" | "OUTER" | "INNER" | "CROSS" | "NATURAL")
                    ),
                    _ => false,
                };

                let is_major_clause = is_join_prefix
                    || match upper.as_str() {
                        "SELECT" | "WITH" => true,
                        "FROM" => prev_non_comment_upper.as_deref() != Some("DELETE"),
                        "WHERE" | "HAVING" | "LIMIT" | "OFFSET" | "FETCH" | "RETURNING"
                        | "SET" | "VALUES" | "UNION" | "EXCEPT" | "INTERSECT" => true,
                        "GROUP" | "ORDER" => next1.is_some_and(|t| t.is_word("BY")),
                        _ => false,
                    };

                if is_major_clause {
                    if level.stmt_started {
                        if !at_line_start {
                            out.push('\n');
                        }
                        push_indent(&mut out, level.base_indent);
                    } else if at_line_start {
                        push_indent(&mut out, level.base_indent);
                    } else {
                        out.push(' ');
                    }
                    out.push_str(&upper);
                    at_line_start = false;
                    let top = stack.last_mut().unwrap();
                    top.stmt_started = true;
                    top.in_between = false;
                    top.clause = if is_join_prefix {
                        Clause::Join
                    } else {
                        match upper.as_str() {
                            "WITH" => Clause::With,
                            "SELECT" => Clause::Select,
                            "FROM" => Clause::From,
                            "WHERE" | "HAVING" => Clause::Where,
                            "SET" => Clause::Set,
                            _ => Clause::Other,
                        }
                    };
                    prev_non_comment_kind = Some(TokKind::Word);
                    prev_non_comment_upper = Some(upper);
                    prev_was_value = false;
                    last_op_was_unary_sign = false;
                    i += 1;
                    continue;
                }

                // `ON` inside a JOIN clause breaks to `base_indent + 2`
                if upper == "ON" && level.clause == Clause::Join {
                    if !at_line_start {
                        out.push('\n');
                    }
                    push_indent(&mut out, level.base_indent + 2);
                    out.push_str("ON");
                    at_line_start = false;
                    let top = stack.last_mut().unwrap();
                    top.clause = Clause::Where;
                    top.in_between = false;
                    prev_non_comment_kind = Some(TokKind::Word);
                    prev_non_comment_upper = Some(upper);
                    prev_was_value = false;
                    last_op_was_unary_sign = false;
                    i += 1;
                    continue;
                }

                // `AND` / `OR` inside WHERE / HAVING / ON break to `base_indent + 2`
                if (upper == "AND" || upper == "OR") && level.clause == Clause::Where {
                    if upper == "AND" && level.in_between {
                        stack.last_mut().unwrap().in_between = false;
                    } else {
                        if !at_line_start {
                            out.push('\n');
                        }
                        push_indent(&mut out, level.base_indent + 2);
                        out.push_str(&upper);
                        at_line_start = false;
                        prev_non_comment_kind = Some(TokKind::Word);
                        prev_non_comment_upper = Some(upper);
                        prev_was_value = false;
                        last_op_was_unary_sign = false;
                        i += 1;
                        continue;
                    }
                }
            }

            // Regular word / keyword
            let is_kw = !after_dot_or_cast && is_sql_keyword(&tok.text);
            let emit = if is_kw {
                upper.as_str()
            } else {
                tok.text.as_str()
            };
            if at_line_start {
                let ind = if is_top_like
                    && level.stmt_started
                    && matches!(level.clause, Clause::Select | Clause::Where | Clause::Set)
                {
                    level.base_indent + 2
                } else {
                    level.base_indent
                };
                push_indent(&mut out, ind);
            } else if !matches!(
                prev_non_comment_kind,
                Some(TokKind::LParen | TokKind::Dot | TokKind::Cast)
            ) && !(prev_non_comment_kind == Some(TokKind::Comma) && out.ends_with(' '))
            {
                out.push(' ');
            }
            out.push_str(emit);
            at_line_start = false;
            let top = stack.last_mut().unwrap();
            top.stmt_started = true;
            if !after_dot_or_cast && upper == "BETWEEN" {
                top.in_between = true;
            }
            prev_was_value =
                !is_kw || matches!(upper.as_str(), "TRUE" | "FALSE" | "NULL" | "END");
            last_op_was_unary_sign = false;
            prev_non_comment_kind = Some(TokKind::Word);
            prev_non_comment_upper = Some(upper);
            i += 1;
            continue;
        }

        // All other tokens: QuotedIdent, StringLit, DollarString, Param, Number, Operator
        let need_space = !(at_line_start
            || matches!(
                prev_non_comment_kind,
                Some(TokKind::LParen | TokKind::Dot | TokKind::Cast)
            )
            || (prev_non_comment_kind == Some(TokKind::Comma) && out.ends_with(' '))
            || (tok.kind == TokKind::Number && last_op_was_unary_sign));

        if at_line_start {
            let ind = if is_top_like
                && level.stmt_started
                && matches!(level.clause, Clause::Select | Clause::Where | Clause::Set)
            {
                level.base_indent + 2
            } else {
                level.base_indent
            };
            push_indent(&mut out, ind);
        } else if need_space {
            out.push(' ');
        }
        out.push_str(&tok.text);
        at_line_start = false;
        stack.last_mut().unwrap().stmt_started = true;
        let is_unary_sign = tok.kind == TokKind::Operator
            && matches!(tok.text.as_str(), "-" | "+")
            && !prev_was_value;
        prev_was_value = matches!(
            tok.kind,
            TokKind::QuotedIdent
                | TokKind::StringLit
                | TokKind::DollarString
                | TokKind::Param
                | TokKind::Number
        );
        last_op_was_unary_sign = is_unary_sign;
        prev_non_comment_kind = Some(tok.kind.clone());
        prev_non_comment_upper = None;
        i += 1;
    }

    out.trim_end().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_basic_select_with_joins_where_group_order_limit() {
        let raw = "select u.id, u.email, count(o.id) as cnt from users u left join orders o on o.user_id = u.id where u.active = true and o.total > 10 group by u.id, u.email order by cnt desc limit 20;";
        let formatted = format_sql(EngineKind::Postgres, raw);
        assert!(
            formatted.contains("SELECT u.id,\n  u.email,\n  COUNT(o.id) AS cnt"),
            "{formatted}"
        );
        assert!(
            formatted.contains("\nFROM users u\nLEFT JOIN orders o"),
            "{formatted}"
        );
        assert!(
            formatted.contains("\nWHERE u.active = TRUE\n  AND o.total > 10"),
            "{formatted}"
        );
        assert!(formatted.contains("\nGROUP BY u.id, u.email"), "{formatted}");
        assert!(formatted.contains("\nORDER BY cnt DESC\nLIMIT 20;"), "{formatted}");
        // Idempotent
        assert_eq!(format_sql(EngineKind::Postgres, &formatted), formatted);
    }

    #[test]
    fn preserves_params_pg_casts_post_dot_keywords_and_comments() {
        let raw = "select u.order, u.status, :user_id::int -- keep comment\n/* block /* nested */ */ from orders u where u.id = :user_id and u.type = 'select from where'";
        let formatted = format_sql(EngineKind::Postgres, raw);
        // Keywords outside dot/cast are uppercased.
        assert!(formatted.starts_with("SELECT "), "{formatted}");
        assert!(formatted.contains("\nFROM orders u\nWHERE "), "{formatted}");
        // Post-dot keyword `order`, `status`, `type` MUST stay lowercase!
        assert!(formatted.contains("u.order"), "{formatted}");
        assert!(formatted.contains("u.status"), "{formatted}");
        assert!(formatted.contains("u.type"), "{formatted}");
        // `:user_id::int` MUST stay intact with no spaces around `:` or `::`.
        assert!(formatted.contains(":user_id::int"), "{formatted}");
        assert!(formatted.contains("= :user_id"), "{formatted}");
        // Comments & string literals preserved verbatim.
        assert!(formatted.contains("-- keep comment"), "{formatted}");
        assert!(formatted.contains("/* block /* nested */ */"), "{formatted}");
        assert!(formatted.contains("'select from where'"), "{formatted}");
        // Idempotent
        assert_eq!(format_sql(EngineKind::Postgres, &formatted), formatted);
    }

    #[test]
    fn formats_cte_and_nested_subquery_with_indentation() {
        let raw = "with active as (select id, email from users where active = true) select a.id from active a where a.id in (select user_id from orders where total > 0)";
        let formatted = format_sql(EngineKind::Postgres, raw);
        assert!(
            formatted.contains("WITH active AS (\n  SELECT id,"),
            "{formatted}"
        );
        assert!(
            formatted.contains("IN (\n  SELECT user_id\n  FROM orders\n  WHERE total > 0\n)"),
            "{formatted}"
        );
        assert_eq!(format_sql(EngineKind::Postgres, &formatted), formatted);
    }

    #[test]
    fn preserves_pg_dollar_quote_and_e_string_and_mysql_comments() {
        let pg = "create function f() returns text as $fn$\nbegin\n  return 'select from';\nend;\n$fn$ language plpgsql; select E'a\\';b';";
        let out = format_sql(EngineKind::Postgres, pg);
        assert!(
            out.contains("$fn$\nbegin\n  return 'select from';\nend;\n$fn$"),
            "{out}"
        );
        assert!(out.contains("E'a\\';b'"), "{out}");
        assert!(out.contains(";\n\nSELECT E'a\\';b';"), "{out}");
        assert_eq!(format_sql(EngineKind::Postgres, &out), out);

        let my = "/*!40101 SET NAMES utf8mb4 */;\n# mysql hash comment\nselect `select` from `orders` where id = 1;";
        let my_out = format_sql(EngineKind::MySql, my);
        assert!(my_out.contains("/*!40101 SET NAMES utf8mb4 */;"), "{my_out}");
        assert!(my_out.contains("# mysql hash comment"), "{my_out}");
        assert!(my_out.contains("`select`"), "{my_out}");
        assert_eq!(format_sql(EngineKind::MySql, &my_out), my_out);
    }

    #[test]
    fn separates_multiple_statements_with_blank_line_and_handles_empty() {
        assert_eq!(format_sql(EngineKind::Sqlite, "   \n  "), "");
        let raw = "insert into users (id, name) values (1, 'a'); update users set name = 'b', active = 1 where id = 1; select * from users;";
        let out = format_sql(EngineKind::Sqlite, raw);
        assert!(
            out.contains(
                ";\n\nUPDATE users\nSET name = 'b',\n  active = 1\nWHERE id = 1;\n\nSELECT *\nFROM users;"
            ),
            "{out}"
        );
        assert_eq!(format_sql(EngineKind::Sqlite, &out), out);
    }

    #[test]
    fn keeps_between_and_inline_and_inline_comment_after_comma() {
        let raw = "select a, -- first\nb from t where x between 1 and 10 and y = 2";
        let out = format_sql(EngineKind::Postgres, raw);
        assert!(out.contains("SELECT a, -- first\n  b\nFROM t"), "{out}");
        assert!(
            out.contains("WHERE x BETWEEN 1 AND 10\n  AND y = 2"),
            "{out}"
        );
        assert_eq!(format_sql(EngineKind::Postgres, &out), out);
    }

    #[test]
    fn preserves_binary_plus_minus_unary_signs_pg_positional_and_mysql_vars() {
        let pg = "select $1 + 2, -5, (a + b) - 1 from t where x = a - 1 and y = -3 and z between -1 and +1";
        let out = format_sql(EngineKind::Postgres, pg);
        assert!(out.contains("SELECT $1 + 2,\n  -5,\n  (a + b) - 1"), "{out}");
        assert!(out.contains("WHERE x = a - 1\n  AND y = -3\n  AND z BETWEEN -1 AND +1"), "{out}");
        assert_eq!(format_sql(EngineKind::Postgres, &out), out);

        let my = "select @id + 1, @@version, @@global.max_connections from t";
        let my_out = format_sql(EngineKind::MySql, my);
        assert!(
            my_out.contains("SELECT @id + 1,\n  @@version,\n  @@global.max_connections"),
            "{my_out}"
        );
        assert_eq!(format_sql(EngineKind::MySql, &my_out), my_out);
    }

    #[test]
    fn preserves_clickhouse_backticks_and_mariadb_comments() {
        let ch = format_sql(
            EngineKind::ClickHouse,
            "select `select` from `events` where `from` = 1;",
        );
        assert_eq!(ch, "SELECT `select`\nFROM `events`\nWHERE `from` = 1;");

        let maria = format_sql(EngineKind::MariaDb, "# note\nselect 1;");
        assert_eq!(maria, "# note\nSELECT 1;");
    }

    #[test]
    fn format_sql_dispatches_mongo_mql_and_redis_cli() {
        let mql = format_sql(
            EngineKind::MongoDb,
            r#"db.users.find({"active":true}).limit(5)"#,
        );
        assert!(mql.contains("db.users.find("), "{mql}");
        assert!(mql.contains("\n  .limit(5)"), "{mql}");

        let redis = format_sql(EngineKind::Redis, "  GET a  \n\n  SET b 1  ");
        assert_eq!(redis, "GET a\nSET b 1");
    }
}
