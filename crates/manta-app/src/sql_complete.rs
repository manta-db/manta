//! Context-aware SQL autocomplete engine (GPUI-free).
//!
//! Resolves aliases, CTEs (explicit and inferred columns), subquery aliases, schema-qualified
//! tables (`schema.table` and `schema.table.col`), and clause-aware ranking (`FROM`/`JOIN` vs
//! `SELECT`/`WHERE`/`ON`/`ORDER BY`/`SET`) while remaining tolerant of incomplete mid-edit SQL.

use std::collections::HashSet;

use manta_core::connection::EngineKind;
use manta_core::driver::ObjectSchema;
use manta_core::engine_spec::{IdentQuoteStyle, SqlParserDialectKind};

use crate::sql_spans::{clamp_char_boundary, statement_at_cursor};

const MAX_SUGGESTIONS: usize = 50;

const SQL_KEYWORDS: &[&str] = &[
    "ALL",
    "ALTER",
    "AND",
    "AS",
    "ASC",
    "BEGIN",
    "BETWEEN",
    "BY",
    "CASE",
    "CAST",
    "CHECK",
    "COMMIT",
    "CONSTRAINT",
    "CREATE",
    "CROSS",
    "DEFAULT",
    "DELETE",
    "DESC",
    "DISTINCT",
    "DROP",
    "ELSE",
    "END",
    "EXCEPT",
    "EXISTS",
    "EXPLAIN",
    "FALSE",
    "FOREIGN",
    "FROM",
    "FULL",
    "GROUP",
    "HAVING",
    "IN",
    "INDEX",
    "INNER",
    "INSERT",
    "INTERSECT",
    "INTO",
    "IS",
    "JOIN",
    "KEY",
    "LEFT",
    "LIKE",
    "ILIKE",
    "LIMIT",
    "NOT",
    "NULL",
    "OFFSET",
    "ON",
    "OR",
    "ORDER",
    "OUTER",
    "OVER",
    "PARTITION",
    "PRIMARY",
    "RECURSIVE",
    "REFERENCES",
    "RETURNING",
    "RIGHT",
    "ROLLBACK",
    "SELECT",
    "SET",
    "TABLE",
    "THEN",
    "TRUE",
    "UNION",
    "UNIQUE",
    "UPDATE",
    "USING",
    "VALUES",
    "VIEW",
    "WHEN",
    "WHERE",
    "WITH",
];

const SQL_FUNCTIONS: &[&str] = &[
    "ABS",
    "ARRAY_AGG",
    "AVG",
    "CEIL",
    "COALESCE",
    "CONCAT",
    "COUNT",
    "CURRENT_DATE",
    "CURRENT_TIMESTAMP",
    "DATE_TRUNC",
    "DENSE_RANK",
    "FLOOR",
    "GROUP_CONCAT",
    "JSON_EXTRACT",
    "JSONB_EXTRACT_PATH",
    "LAG",
    "LEAD",
    "LENGTH",
    "LOWER",
    "MAX",
    "MIN",
    "NOW",
    "NULLIF",
    "RANK",
    "REPLACE",
    "ROUND",
    "ROW_NUMBER",
    "STRING_AGG",
    "SUBSTRING",
    "SUM",
    "TRIM",
    "UPPER",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompletionColumn {
    pub name: String,
    pub data_type: String,
    pub is_primary_key: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompletionObject {
    pub schema: Option<String>,
    pub name: String,
    pub kind: String,
    pub columns: Vec<CompletionColumn>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompletionSchema {
    pub engine: EngineKind,
    pub objects: Vec<CompletionObject>,
}

impl Default for CompletionSchema {
    fn default() -> Self {
        Self {
            engine: EngineKind::Postgres,
            objects: Vec::new(),
        }
    }
}

impl CompletionSchema {
    pub fn from_objects(engine: EngineKind, objects: &[ObjectSchema]) -> Self {
        Self {
            engine,
            objects: objects
                .iter()
                .map(|o| CompletionObject {
                    schema: o.schema.clone(),
                    name: o.name.clone(),
                    kind: o.kind.clone(),
                    columns: o
                        .columns
                        .iter()
                        .map(|c| CompletionColumn {
                            name: c.name.clone(),
                            data_type: c.data_type.clone(),
                            is_primary_key: c.is_primary_key,
                        })
                        .collect(),
                })
                .collect(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SuggestionKind {
    Column,
    Table,
    View,
    Cte,
    Schema,
    Keyword,
    Function,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SqlSuggestion {
    pub label: String,
    pub kind: SuggestionKind,
    pub detail: Option<String>,
}

#[derive(Debug, Clone)]
enum TokKind {
    Word(String),
    Ident(String),
    Dot,
    Comma,
    LParen,
    RParen,
    Star,
    Other,
}

#[derive(Debug, Clone)]
struct Tok {
    kind: TokKind,
    start: usize,
    end: usize,
}

impl Tok {
    fn as_name(&self) -> Option<&str> {
        match &self.kind {
            TokKind::Word(s) | TokKind::Ident(s) => Some(s.as_str()),
            _ => None,
        }
    }

    fn is_kw(&self, kw: &str) -> bool {
        matches!(&self.kind, TokKind::Word(w) if w.eq_ignore_ascii_case(kw))
    }
}

fn is_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn is_clause_stop_keyword(word: &str) -> bool {
    matches!(
        word.to_ascii_uppercase().as_str(),
        "WHERE"
            | "ON"
            | "USING"
            | "SET"
            | "JOIN"
            | "INNER"
            | "LEFT"
            | "RIGHT"
            | "FULL"
            | "CROSS"
            | "NATURAL"
            | "OUTER"
            | "GROUP"
            | "ORDER"
            | "HAVING"
            | "LIMIT"
            | "OFFSET"
            | "UNION"
            | "EXCEPT"
            | "INTERSECT"
            | "VALUES"
            | "RETURNING"
            | "WINDOW"
            | "FETCH"
            | "FOR"
            | "INTO"
            | "SELECT"
            | "FROM"
            | "AND"
            | "OR"
            | "AS"
            | "WHEN"
            | "THEN"
            | "ELSE"
            | "END"
            | "CASE"
            | "LATERAL"
    )
}

#[derive(Debug, Clone, Copy)]
struct LexFlags {
    hash_comments: bool,
    dollar_quoting: bool,
    backtick_ident: bool,
    is_mysql_dialect: bool,
    is_pg_dialect: bool,
}

fn lex_flags(engine: EngineKind) -> LexFlags {
    let sql = engine.spec().sql;
    LexFlags {
        hash_comments: sql.is_some_and(|s| s.supports_hash_comments),
        dollar_quoting: sql.is_some_and(|s| s.supports_dollar_quoting),
        backtick_ident: sql.is_some_and(|s| s.quote_style == IdentQuoteStyle::Backtick),
        is_mysql_dialect: sql.is_some_and(|s| s.parser_dialect == SqlParserDialectKind::MySql),
        is_pg_dialect: sql.is_some_and(|s| s.parser_dialect == SqlParserDialectKind::Postgres),
    }
}

fn scan_tokens(engine: EngineKind, sql: &str) -> Vec<Tok> {
    let flags = lex_flags(engine);
    let bytes = sql.as_bytes();
    let mut i = 0usize;
    let mut out = Vec::new();

    while i < bytes.len() {
        if bytes[i].is_ascii_whitespace() {
            i += 1;
            continue;
        }
        // Line comment
        if bytes[i..].starts_with(b"--") || (flags.hash_comments && bytes[i] == b'#') {
            i = bytes[i..]
                .iter()
                .position(|&b| b == b'\n')
                .map_or(bytes.len(), |off| i + off + 1);
            continue;
        }
        // Block comment
        if bytes[i..].starts_with(b"/*") {
            let mut depth = 1usize;
            i += 2;
            while i < bytes.len() && depth > 0 {
                if flags.is_pg_dialect && bytes[i..].starts_with(b"/*") {
                    depth += 1;
                    i += 2;
                } else if bytes[i..].starts_with(b"*/") {
                    depth -= 1;
                    i += 2;
                } else {
                    i += 1;
                }
            }
            continue;
        }
        // PG dollar string
        if flags.dollar_quoting && bytes[i] == b'$' {
            let mut j = i + 1;
            if j < bytes.len() && (bytes[j].is_ascii_alphabetic() || bytes[j] == b'_') {
                j += 1;
                while j < bytes.len() && is_word_byte(bytes[j]) {
                    j += 1;
                }
            }
            if bytes.get(j) == Some(&b'$') {
                let tag = &bytes[i..=j];
                let mut k = j + 1;
                while k < bytes.len() && !bytes[k..].starts_with(tag) {
                    k += 1;
                }
                let end = if k < bytes.len() {
                    k + tag.len()
                } else {
                    bytes.len()
                };
                out.push(Tok {
                    kind: TokKind::Other,
                    start: i,
                    end,
                });
                i = end;
                continue;
            }
        }
        // Single-quoted string literal
        if bytes[i] == b'\'' {
            let start = i;
            let esc = flags.is_mysql_dialect
                || (flags.is_pg_dialect && i > 0 && matches!(bytes[i - 1], b'E' | b'e'));
            i += 1;
            while i < bytes.len() {
                if esc && bytes[i] == b'\\' {
                    i = (i + 2).min(bytes.len());
                } else if bytes[i] == b'\'' {
                    if bytes.get(i + 1) == Some(&b'\'') {
                        i += 2;
                    } else {
                        i += 1;
                        break;
                    }
                } else {
                    i += 1;
                }
            }
            out.push(Tok {
                kind: TokKind::Other,
                start,
                end: i,
            });
            continue;
        }
        // Quoted identifier ("..." or `...`)
        if bytes[i] == b'"' || (flags.backtick_ident && bytes[i] == b'`') {
            let q = bytes[i];
            let start = i;
            i += 1;
            let mut name = String::new();
            while i < bytes.len() {
                if bytes[i] == q {
                    if bytes.get(i + 1) == Some(&q) {
                        name.push(q as char);
                        i += 2;
                    } else {
                        i += 1;
                        break;
                    }
                } else {
                    let ch = sql[i..].chars().next().unwrap();
                    name.push(ch);
                    i += ch.len_utf8();
                }
            }
            out.push(Tok {
                kind: TokKind::Ident(name),
                start,
                end: i,
            });
            continue;
        }
        // Unquoted word / identifier
        if bytes[i].is_ascii_alphabetic() || bytes[i] == b'_' {
            let start = i;
            while i < bytes.len() && is_word_byte(bytes[i]) {
                i += 1;
            }
            out.push(Tok {
                kind: TokKind::Word(sql[start..i].to_string()),
                start,
                end: i,
            });
            continue;
        }
        // Punctuation
        let start = i;
        let kind = match bytes[i] {
            b'.' => TokKind::Dot,
            b',' => TokKind::Comma,
            b'(' => TokKind::LParen,
            b')' => TokKind::RParen,
            b'*' => TokKind::Star,
            _ => {
                let ch = sql[i..].chars().next().unwrap();
                i += ch.len_utf8();
                out.push(Tok {
                    kind: TokKind::Other,
                    start,
                    end: i,
                });
                continue;
            }
        };
        i += 1;
        out.push(Tok {
            kind,
            start,
            end: i,
        });
    }
    out
}

#[derive(Debug)]
struct CursorExpr {
    /// Preceding dot-separated qualifiers (0, 1, or 2 elements).
    qualifiers: Vec<String>,
    /// Currently typed identifier prefix immediately left of cursor.
    prefix: String,
    /// Byte offset where the full qualified expression begins.
    expr_start: usize,
}

fn read_ident_backwards(sql: &str, mut end: usize) -> Option<(String, usize)> {
    let bytes = sql.as_bytes();
    if end == 0 {
        return None;
    }
    if bytes[end - 1] == b'"' || bytes[end - 1] == b'`' {
        let q = bytes[end - 1];
        let mut p = end - 1;
        while p > 0 {
            p -= 1;
            if bytes[p] == q {
                if p > 0 && bytes[p - 1] == q {
                    p -= 1;
                } else {
                    let inner = &sql[p + 1..end - 1];
                    let unescaped = inner.replace(&format!("{}{}", q as char, q as char), &(q as char).to_string());
                    return Some((unescaped, p));
                }
            }
        }
        return None;
    }
    let start_end = end;
    while end > 0 && is_word_byte(bytes[end - 1]) {
        end -= 1;
    }
    if end < start_end {
        Some((sql[end..start_end].to_string(), end))
    } else {
        None
    }
}

fn extract_cursor_expr(sql: &str, rel_cursor: usize) -> CursorExpr {
    let bytes = sql.as_bytes();
    let mut pos = rel_cursor;
    while pos > 0 && is_word_byte(bytes[pos - 1]) {
        pos -= 1;
    }
    let prefix = sql[pos..rel_cursor].to_string();
    let mut expr_start = pos;
    let mut qualifiers = Vec::new();

    // Up to 2 qualifiers before dots (`schema.table.col` or `alias.col`).
    for _ in 0..2 {
        let mut p = expr_start;
        while p > 0 && bytes[p - 1].is_ascii_whitespace() {
            p -= 1;
        }
        if p > 0 && bytes[p - 1] == b'.' {
            p -= 1;
            while p > 0 && bytes[p - 1].is_ascii_whitespace() {
                p -= 1;
            }
            if let Some((ident, ident_start)) = read_ident_backwards(sql, p) {
                qualifiers.push(ident);
                expr_start = ident_start;
                continue;
            }
        }
        break;
    }
    qualifiers.reverse();

    CursorExpr {
        qualifiers,
        prefix,
        expr_start,
    }
}

#[derive(Debug, Clone)]
struct VirtualRelation {
    name: String,
    columns: Vec<CompletionColumn>,
}

#[derive(Debug, Clone)]
struct TableBinding {
    /// Alias if provided, else table/CTE name.
    ref_name: String,
    /// Display name for column details.
    display_source: String,
    /// Underlying table name (if any), so both `alias.` and `table.` can match when no alias.
    table_name: Option<String>,
    columns: Vec<CompletionColumn>,
    /// Byte range `(start, end)` of the enclosing paren block (or `(0, stmt.len())`).
    scope: (usize, usize),
}

fn find_matching_rparen(tokens: &[Tok], lparen_idx: usize) -> usize {
    let mut depth = 0usize;
    for (idx, tok) in tokens.iter().enumerate().skip(lparen_idx) {
        match tok.kind {
            TokKind::LParen => depth += 1,
            TokKind::RParen => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return idx;
                }
            }
            _ => {}
        }
    }
    tokens.len()
}

/// Returns true if `cursor` lies inside a string literal, dollar-quoted string, line comment,
/// or block comment in `sql`.
fn cursor_in_literal_or_comment(engine: EngineKind, sql: &str, cursor: usize) -> bool {
    let flags = lex_flags(engine);
    let bytes = sql.as_bytes();
    let mut i = 0usize;

    while i < cursor && i < bytes.len() {
        // Line comment (`--` or MySQL `#`)
        if bytes[i..].starts_with(b"--") || (flags.hash_comments && bytes[i] == b'#') {
            let end = bytes[i..]
                .iter()
                .position(|&b| b == b'\n')
                .map_or(bytes.len(), |off| i + off);
            if cursor <= end {
                return true;
            }
            i = (end + 1).min(bytes.len());
            continue;
        }
        // Block comment (`/* ... */`, nested on PG)
        if bytes[i..].starts_with(b"/*") {
            let start = i;
            let mut depth = 1usize;
            i += 2;
            while i < bytes.len() && depth > 0 {
                if flags.is_pg_dialect && bytes[i..].starts_with(b"/*") {
                    depth += 1;
                    i += 2;
                } else if bytes[i..].starts_with(b"*/") {
                    depth -= 1;
                    i += 2;
                } else {
                    i += 1;
                }
            }
            // Cursor strictly inside `/* ... */` (or inside an unclosed block comment)
            if cursor > start && (depth > 0 || cursor < i) {
                return true;
            }
            continue;
        }
        // PostgreSQL dollar-quoted string (`$tag$...$tag$`)
        if flags.dollar_quoting && bytes[i] == b'$' {
            let mut j = i + 1;
            if j < bytes.len() && (bytes[j].is_ascii_alphabetic() || bytes[j] == b'_') {
                j += 1;
                while j < bytes.len() && is_word_byte(bytes[j]) {
                    j += 1;
                }
            }
            if bytes.get(j) == Some(&b'$') {
                let tag = &bytes[i..=j];
                let body_start = j + 1;
                let mut k = body_start;
                while k < bytes.len() && !bytes[k..].starts_with(tag) {
                    k += 1;
                }
                let closed = k < bytes.len();
                let end = if closed { k + tag.len() } else { bytes.len() };
                if cursor >= body_start && (!closed || cursor <= k) {
                    return true;
                }
                i = end;
                continue;
            }
        }
        // Single-quoted string literal
        if bytes[i] == b'\'' {
            let start = i;
            let esc = flags.is_mysql_dialect
                || (flags.is_pg_dialect
                    && i > 0
                    && matches!(bytes[i - 1], b'E' | b'e')
                    && !(i > 1 && is_word_byte(bytes[i - 2])));
            i += 1;
            let mut closed = false;
            while i < bytes.len() {
                if esc && bytes[i] == b'\\' && i + 1 < bytes.len() {
                    let ch = sql[i + 1..].chars().next().unwrap();
                    i += 1 + ch.len_utf8();
                } else if bytes[i] == b'\'' {
                    if bytes.get(i + 1) == Some(&b'\'') {
                        i += 2;
                    } else {
                        i += 1;
                        closed = true;
                        break;
                    }
                } else {
                    let ch = sql[i..].chars().next().unwrap();
                    i += ch.len_utf8();
                }
            }
            if cursor > start && (!closed || cursor < i) {
                return true;
            }
            continue;
        }
        // Skip quoted identifiers so `'` inside `"a'b"` doesn't start a string
        if bytes[i] == b'"' || (flags.backtick_ident && bytes[i] == b'`') {
            let q = bytes[i];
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
                    let ch = sql[i..].chars().next().unwrap();
                    i += ch.len_utf8();
                }
            }
            continue;
        }
        let ch = sql[i..].chars().next().unwrap();
        i += ch.len_utf8();
    }
    false
}

/// Infers top-level output column names from a `SELECT ... [FROM ...]` token slice.
fn infer_select_columns(tokens: &[Tok]) -> Vec<CompletionColumn> {
    // Skip leading `WITH ...` if nested inside subquery/CTE to reach the outer `SELECT`.
    let mut idx = 0usize;
    let mut depth = 0usize;
    while idx < tokens.len() {
        match tokens[idx].kind {
            TokKind::LParen => depth += 1,
            TokKind::RParen => depth = depth.saturating_sub(1),
            _ if depth == 0 && tokens[idx].is_kw("SELECT") => {
                idx += 1;
                break;
            }
            _ => {}
        }
        idx += 1;
    }
    if idx >= tokens.len() {
        return Vec::new();
    }
    // Skip `DISTINCT` / `ALL` (and PG `DISTINCT ON (...)`).
    if tokens.get(idx).is_some_and(|t| t.is_kw("DISTINCT") || t.is_kw("ALL")) {
        idx += 1;
        if tokens.get(idx).is_some_and(|t| t.is_kw("ON"))
            && tokens
                .get(idx + 1)
                .is_some_and(|t| matches!(t.kind, TokKind::LParen))
        {
            idx = find_matching_rparen(tokens, idx + 1) + 1;
        }
    }

    let mut cols = Vec::new();
    let mut item_start = idx;
    depth = 0;

    let push_item = |slice: &[Tok], out: &mut Vec<CompletionColumn>| {
        if slice.is_empty() {
            return;
        }
        // Check for trailing `AS <name>` at depth 0.
        if slice.len() >= 2
            && slice[slice.len() - 2].is_kw("AS")
            && let Some(alias) = slice[slice.len() - 1].as_name()
        {
            out.push(CompletionColumn {
                name: alias.to_string(),
                data_type: String::new(),
                is_primary_key: false,
            });
            return;
        }
        // Trailing identifier (e.g. `id`, `u.email`, `count(*) total`).
        if let Some(last) = slice.last()
            && !matches!(last.kind, TokKind::Star)
            && let Some(name) = last.as_name()
            && !is_clause_stop_keyword(name)
        {
            out.push(CompletionColumn {
                name: name.to_string(),
                data_type: String::new(),
                is_primary_key: false,
            });
        }
    };

    while idx < tokens.len() {
        match tokens[idx].kind {
            TokKind::LParen => depth += 1,
            TokKind::RParen => depth = depth.saturating_sub(1),
            TokKind::Comma if depth == 0 => {
                push_item(&tokens[item_start..idx], &mut cols);
                item_start = idx + 1;
            }
            _ if depth == 0
                && (tokens[idx].is_kw("FROM")
                    || tokens[idx].is_kw("UNION")
                    || tokens[idx].is_kw("EXCEPT")
                    || tokens[idx].is_kw("INTERSECT")) =>
            {
                push_item(&tokens[item_start..idx], &mut cols);
                return cols;
            }
            _ => {}
        }
        idx += 1;
    }
    push_item(&tokens[item_start..], &mut cols);
    cols
}

fn extract_ctes(tokens: &[Tok]) -> Vec<VirtualRelation> {
    let mut ctes = Vec::new();
    let mut i = 0usize;
    while i < tokens.len() {
        if !tokens[i].is_kw("WITH") {
            i += 1;
            continue;
        }
        i += 1;
        if tokens.get(i).is_some_and(|t| t.is_kw("RECURSIVE")) {
            i += 1;
        }
        while let Some(cte_name) = tokens.get(i).and_then(Tok::as_name) {
            if is_clause_stop_keyword(cte_name) {
                break;
            }
            let cte_name = cte_name.to_string();
            i += 1;

            // Optional explicit column list `(col1, col2, ...)`
            let mut explicit_cols: Option<Vec<CompletionColumn>> = None;
            if tokens
                .get(i)
                .is_some_and(|t| matches!(t.kind, TokKind::LParen))
            {
                let close = find_matching_rparen(tokens, i);
                let inner_start = (i + 1).min(close);
                let mut cols = Vec::new();
                for tok in &tokens[inner_start..close] {
                    if let Some(col_name) = tok.as_name() {
                        cols.push(CompletionColumn {
                            name: col_name.to_string(),
                            data_type: String::new(),
                            is_primary_key: false,
                        });
                    }
                }
                explicit_cols = Some(cols);
                i = close.saturating_add(1).min(tokens.len());
            }

            // Expect `AS [NOT] [MATERIALIZED] (...)`
            if tokens.get(i).is_some_and(|t| t.is_kw("AS")) {
                i += 1;
            } else {
                break;
            }
            if tokens.get(i).is_some_and(|t| t.is_kw("NOT")) {
                i += 1;
            }
            if tokens.get(i).is_some_and(|t| t.is_kw("MATERIALIZED")) {
                i += 1;
            }
            if !tokens
                .get(i)
                .is_some_and(|t| matches!(t.kind, TokKind::LParen))
            {
                break;
            }
            let close = find_matching_rparen(tokens, i);
            let inner_start = (i + 1).min(close);
            let cols = explicit_cols
                .unwrap_or_else(|| infer_select_columns(&tokens[inner_start..close]));
            ctes.push(VirtualRelation {
                name: cte_name,
                columns: cols,
            });
            i = close.saturating_add(1).min(tokens.len());

            if tokens
                .get(i)
                .is_some_and(|t| matches!(t.kind, TokKind::Comma))
            {
                i += 1;
                continue;
            }
            break;
        }
    }
    ctes
}

fn enclosing_scope(tokens: &[Tok], tok_idx: usize, stmt_len: usize) -> (usize, usize) {
    let mut stack: Vec<(usize, usize)> = Vec::new();
    for (i, tok) in tokens.iter().enumerate() {
        if i == tok_idx {
            if let Some(&(lparen_idx, lparen_start)) = stack.last() {
                let rparen_idx = find_matching_rparen(tokens, lparen_idx);
                let end = tokens.get(rparen_idx).map_or(stmt_len, |t| t.end);
                return (lparen_start, end);
            }
            return (0, stmt_len);
        }
        match tok.kind {
            TokKind::LParen => stack.push((i, tok.start)),
            TokKind::RParen => {
                stack.pop();
            }
            _ => {}
        }
    }
    (0, stmt_len)
}

fn lookup_object_columns(
    schema: &CompletionSchema,
    ctes: &[VirtualRelation],
    schema_name: Option<&str>,
    table_name: &str,
) -> Option<Vec<CompletionColumn>> {
    if schema_name.is_none()
        && let Some(cte) = ctes
            .iter()
            .find(|c| c.name.eq_ignore_ascii_case(table_name))
    {
        return Some(cte.columns.clone());
    }
    schema
        .objects
        .iter()
        .find(|o| {
            o.name.eq_ignore_ascii_case(table_name)
                && match schema_name {
                    Some(s) => o.schema.as_deref().is_some_and(|os| os.eq_ignore_ascii_case(s)),
                    None => true,
                }
        })
        .map(|o| o.columns.clone())
}

fn parse_optional_alias(tokens: &[Tok], mut idx: usize) -> (Option<String>, usize) {
    if tokens.get(idx).is_some_and(|t| t.is_kw("AS")) {
        idx += 1;
        if let Some(name) = tokens.get(idx).and_then(Tok::as_name) {
            return (Some(name.to_string()), idx + 1);
        }
        return (None, idx);
    }
    if let Some(tok) = tokens.get(idx)
        && let Some(name) = tok.as_name()
        && !is_clause_stop_keyword(name)
    {
        return (Some(name.to_string()), idx + 1);
    }
    (None, idx)
}

fn parse_table_ref(
    tokens: &[Tok],
    idx: usize,
    stmt_len: usize,
    ctes: &[VirtualRelation],
    schema: &CompletionSchema,
) -> Option<(TableBinding, usize)> {
    let tok = tokens.get(idx)?;
    let scope = enclosing_scope(tokens, idx, stmt_len);

    // Subquery: `(SELECT ...)` or `(WITH ...)` followed by `[AS] alias`
    if matches!(tok.kind, TokKind::LParen) {
        let close = find_matching_rparen(tokens, idx);
        let inner_start = (idx + 1).min(close);
        let inner = &tokens[inner_start..close];
        if inner
            .first()
            .is_some_and(|t| t.is_kw("SELECT") || t.is_kw("WITH"))
        {
            let cols = infer_select_columns(inner);
            let (alias, next_idx) = parse_optional_alias(tokens, close.saturating_add(1));
            if let Some(alias) = alias {
                return Some((
                    TableBinding {
                        ref_name: alias.clone(),
                        display_source: alias,
                        table_name: None,
                        columns: cols,
                        scope,
                    },
                    next_idx,
                ));
            }
        }
        return None;
    }

    let first_name = tok.as_name()?;
    if is_clause_stop_keyword(first_name) {
        return None;
    }

    let (schema_name, table_name, after_name) = if tokens
        .get(idx + 1)
        .is_some_and(|t| matches!(t.kind, TokKind::Dot))
        && let Some(tbl) = tokens.get(idx + 2).and_then(Tok::as_name)
    {
        (Some(first_name), tbl, idx + 3)
    } else {
        (None, first_name, idx + 1)
    };

    let (alias, next_idx) = parse_optional_alias(tokens, after_name);
    let columns = lookup_object_columns(schema, ctes, schema_name, table_name).unwrap_or_default();
    let ref_name = alias.clone().unwrap_or_else(|| table_name.to_string());
    let display_source = table_name.to_string();
    Some((
        TableBinding {
            ref_name,
            display_source,
            table_name: Some(table_name.to_string()),
            columns,
            scope,
        },
        next_idx,
    ))
}

fn extract_bindings(
    tokens: &[Tok],
    stmt_len: usize,
    ctes: &[VirtualRelation],
    schema: &CompletionSchema,
) -> Vec<TableBinding> {
    let mut bindings = Vec::new();
    let mut i = 0usize;
    while i < tokens.len() {
        let is_from = tokens[i].is_kw("FROM");
        let introduces_table = is_from
            || tokens[i].is_kw("JOIN")
            || tokens[i].is_kw("UPDATE")
            || tokens[i].is_kw("INTO");
        if introduces_table {
            let mut next = i + 1;
            if tokens.get(next).is_some_and(|t| t.is_kw("ONLY") || t.is_kw("LATERAL")) {
                next += 1;
            }
            if let Some((binding, mut after)) = parse_table_ref(tokens, next, stmt_len, ctes, schema)
            {
                bindings.push(binding);
                // Comma-separated tables in `FROM a, b`
                if is_from {
                    while tokens
                        .get(after)
                        .is_some_and(|t| matches!(t.kind, TokKind::Comma))
                    {
                        if let Some((b2, after2)) =
                            parse_table_ref(tokens, after + 1, stmt_len, ctes, schema)
                        {
                            bindings.push(b2);
                            after = after2;
                        } else {
                            break;
                        }
                    }
                }
            }
        }
        i += 1;
    }
    bindings
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ClauseContext {
    Table,
    Column,
    General,
}

fn detect_clause_context(tokens: &[Tok], expr_start: usize) -> ClauseContext {
    // Walk backwards through tokens strictly before `expr_start`, skipping balanced `(...)`.
    let mut depth = 0usize;
    for tok in tokens.iter().rev() {
        if tok.end > expr_start {
            continue;
        }
        match &tok.kind {
            TokKind::RParen => depth += 1,
            TokKind::LParen => {
                if depth > 0 {
                    depth -= 1;
                } else {
                    // Cursor is inside an unclosed `(`; keep scanning outer tokens.
                }
            }
            TokKind::Word(w) if depth == 0 => {
                let u = w.to_ascii_uppercase();
                match u.as_str() {
                    "FROM" | "JOIN" | "INTO" | "UPDATE" | "TRUNCATE" | "TABLE" | "DESCRIBE" => {
                        return ClauseContext::Table;
                    }
                    "SELECT" | "WHERE" | "AND" | "OR" | "ON" | "HAVING" | "GROUP" | "ORDER"
                    | "BY" | "SET" | "RETURNING" | "WHEN" | "THEN" | "ELSE" | "CASE"
                    | "DISTINCT" | "NOT" | "IS" | "IN" | "LIKE" | "ILIKE" | "BETWEEN"
                    | "VALUES" => {
                        return ClauseContext::Column;
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
    ClauseContext::General
}

fn format_col_detail(source: Option<&str>, col: &CompletionColumn) -> Option<String> {
    let mut parts = Vec::new();
    if let Some(src) = source
        && !src.is_empty()
    {
        parts.push(src.to_string());
    }
    if !col.data_type.is_empty() {
        parts.push(col.data_type.clone());
    }
    if col.is_primary_key {
        parts.push("PK".to_string());
    }
    if parts.is_empty() {
        Some("column".to_string())
    } else {
        Some(parts.join(" · "))
    }
}

fn object_kind(obj: &CompletionObject) -> SuggestionKind {
    if obj.kind.eq_ignore_ascii_case("view")
        || obj.kind.eq_ignore_ascii_case("materialized view")
    {
        SuggestionKind::View
    } else {
        SuggestionKind::Table
    }
}

fn is_default_namespace(engine: EngineKind, schema_name: &str) -> bool {
    engine
        .spec()
        .default_schema
        .is_some_and(|def| schema_name.eq_ignore_ascii_case(def))
}

fn unqualified_object_label(engine: EngineKind, obj: &CompletionObject) -> String {
    if engine.spec().uses_schema_namespace
        && let Some(s) = &obj.schema
        && !s.is_empty()
        && !is_default_namespace(engine, s)
    {
        return format!("{s}.{}", obj.name);
    }
    obj.name.clone()
}

fn match_score(label: &str, prefix_lower: &str, allow_exact: bool) -> Option<u8> {
    if prefix_lower.is_empty() {
        return Some(0);
    }
    let lower = label.to_ascii_lowercase();
    if lower == prefix_lower {
        return allow_exact.then_some(0);
    }
    if lower.starts_with(prefix_lower) {
        return Some(0);
    }
    // For schema-qualified labels (`analytics.daily_revenue`), also treat a prefix match on the
    // bare object name (`daily`) as a tier-0 prefix match.
    if let Some((_, bare)) = lower.split_once('.') {
        if bare == prefix_lower && !allow_exact {
            return None;
        }
        if bare.starts_with(prefix_lower) {
            return Some(0);
        }
    }
    if lower.contains(prefix_lower) {
        Some(1)
    } else {
        None
    }
}

/// Computes ranked, context-aware SQL completions at `cursor_byte` in `full_sql`.
pub fn complete_sql(
    schema: &CompletionSchema,
    full_sql: &str,
    cursor_byte: usize,
) -> Vec<SqlSuggestion> {
    let cursor = clamp_char_boundary(full_sql, cursor_byte);

    // Scope strictly to the active statement. If cursor sits after the active statement's
    // semicolon, do not leak aliases/CTEs from the finished statement.
    let (stmt_sql, rel_cursor): (&str, usize) =
        match statement_at_cursor(schema.engine, full_sql, cursor) {
            Some(span) => {
                if cursor > span.end && full_sql[span.end..cursor].contains(';') {
                    let after_semi = span.end
                        + full_sql[span.end..cursor].rfind(';').map_or(0, |p| p + 1);
                    (&full_sql[after_semi..cursor], cursor - after_semi)
                } else {
                    let slice_end = span.end.max(cursor).min(full_sql.len());
                    let slice_start = span.start.min(cursor);
                    (&full_sql[slice_start..slice_end], cursor - slice_start)
                }
            }
            None => (&full_sql[..cursor], cursor),
        };

    if cursor_in_literal_or_comment(schema.engine, stmt_sql, rel_cursor) {
        return Vec::new();
    }

    let expr = extract_cursor_expr(stmt_sql, rel_cursor);
    if expr.qualifiers.is_empty()
        && (expr.prefix.is_empty()
            || expr.prefix.bytes().next().is_some_and(|b| b.is_ascii_digit()))
    {
        return Vec::new();
    }

    let tokens = scan_tokens(schema.engine, stmt_sql);
    let ctes = extract_ctes(&tokens);
    let all_bindings = extract_bindings(&tokens, stmt_sql.len(), &ctes, schema);
    let active_bindings: Vec<&TableBinding> = all_bindings
        .iter()
        .filter(|b| rel_cursor >= b.scope.0 && rel_cursor <= b.scope.1)
        .collect();

    let prefix_lower = expr.prefix.to_ascii_lowercase();
    let allow_exact = !expr.qualifiers.is_empty() && expr.prefix.is_empty();

    // Ranked bucketed candidates: `(tier, match_quality, order, suggestion)`.
    let mut ranked: Vec<(u8, u8, usize, SqlSuggestion)> = Vec::new();
    let mut seq = 0usize;
    let mut push = |tier: u8, label: String, kind: SuggestionKind, detail: Option<String>| {
        if let Some(q) = match_score(&label, &prefix_lower, allow_exact) {
            ranked.push((tier, q, seq, SqlSuggestion { label, kind, detail }));
            seq += 1;
        }
    };

    match expr.qualifiers.as_slice() {
        // `schema.table.<col>`
        [sch, tbl] => {
            for obj in &schema.objects {
                if obj.name.eq_ignore_ascii_case(tbl)
                    && obj
                        .schema
                        .as_deref()
                        .is_some_and(|s| s.eq_ignore_ascii_case(sch))
                {
                    for col in &obj.columns {
                        push(
                            0,
                            col.name.clone(),
                            SuggestionKind::Column,
                            format_col_detail(None, col),
                        );
                    }
                }
            }
        }
        // `alias.<col>` or `table.<col>` or `schema.<table>`
        [qual] => {
            let mut matched_binding = false;
            for b in &active_bindings {
                let matches_alias = b.ref_name.eq_ignore_ascii_case(qual);
                let matches_table = b
                    .table_name
                    .as_deref()
                    .is_some_and(|t| t.eq_ignore_ascii_case(qual));
                if matches_alias || matches_table {
                    matched_binding = true;
                    for col in &b.columns {
                        push(
                            0,
                            col.name.clone(),
                            SuggestionKind::Column,
                            format_col_detail(None, col),
                        );
                    }
                }
            }
            // Direct table/CTE reference even before `FROM` is typed (e.g. `SELECT users.`)
            if !matched_binding {
                if let Some(cte) = ctes.iter().find(|c| c.name.eq_ignore_ascii_case(qual)) {
                    for col in &cte.columns {
                        push(
                            1,
                            col.name.clone(),
                            SuggestionKind::Column,
                            format_col_detail(None, col),
                        );
                    }
                }
                for obj in &schema.objects {
                    if obj.name.eq_ignore_ascii_case(qual) {
                        for col in &obj.columns {
                            push(
                                1,
                                col.name.clone(),
                                SuggestionKind::Column,
                                format_col_detail(None, col),
                            );
                        }
                    }
                }
            }
            // Schema qualifier (`public.` / `analytics.`)
            for obj in &schema.objects {
                if obj
                    .schema
                    .as_deref()
                    .is_some_and(|s| s.eq_ignore_ascii_case(qual))
                {
                    let kind = object_kind(obj);
                    push(2, obj.name.clone(), kind, Some(obj.kind.clone()));
                }
            }
        }
        // Unqualified `<prefix>`
        _ => {
            let ctx = detect_clause_context(&tokens, expr.expr_start);
            let mut schemas: Vec<String> = schema
                .objects
                .iter()
                .filter_map(|o| o.schema.clone())
                .collect();
            schemas.sort();
            schemas.dedup();

            match ctx {
                ClauseContext::Table => {
                    for cte in &ctes {
                        push(0, cte.name.clone(), SuggestionKind::Cte, Some("cte".into()));
                    }
                    for obj in &schema.objects {
                        let kind = object_kind(obj);
                        let label = unqualified_object_label(schema.engine, obj);
                        let detail = match &obj.schema {
                            Some(s)
                                if !s.is_empty()
                                    && !is_default_namespace(schema.engine, s)
                                    && s != "main" =>
                            {
                                format!("{s} · {}", obj.kind)
                            }
                            _ => obj.kind.clone(),
                        };
                        push(1, label, kind, Some(detail));
                    }
                    for s in &schemas {
                        push(2, s.clone(), SuggestionKind::Schema, Some("schema".into()));
                    }
                    for kw in SQL_KEYWORDS {
                        push(
                            3,
                            (*kw).to_string(),
                            SuggestionKind::Keyword,
                            Some("keyword".into()),
                        );
                    }
                }
                ClauseContext::Column => {
                    let multi = active_bindings.len() > 1;
                    for b in &active_bindings {
                        for col in &b.columns {
                            let src = multi.then_some(b.display_source.as_str());
                            push(
                                0,
                                col.name.clone(),
                                SuggestionKind::Column,
                                format_col_detail(src, col),
                            );
                        }
                    }
                    for b in &active_bindings {
                        push(
                            1,
                            b.ref_name.clone(),
                            SuggestionKind::Table,
                            Some(format!("alias · {}", b.display_source)),
                        );
                    }
                    for func in SQL_FUNCTIONS {
                        push(
                            2,
                            (*func).to_string(),
                            SuggestionKind::Function,
                            Some("function".into()),
                        );
                    }
                    for kw in SQL_KEYWORDS {
                        push(
                            3,
                            (*kw).to_string(),
                            SuggestionKind::Keyword,
                            Some("keyword".into()),
                        );
                    }
                    if active_bindings.is_empty() {
                        for obj in &schema.objects {
                            for col in &obj.columns {
                                push(
                                    4,
                                    col.name.clone(),
                                    SuggestionKind::Column,
                                    format_col_detail(Some(&obj.name), col),
                                );
                            }
                            push(
                                5,
                                unqualified_object_label(schema.engine, obj),
                                object_kind(obj),
                                Some(obj.kind.clone()),
                            );
                        }
                    }
                }
                ClauseContext::General => {
                    for kw in SQL_KEYWORDS {
                        push(
                            0,
                            (*kw).to_string(),
                            SuggestionKind::Keyword,
                            Some("keyword".into()),
                        );
                    }
                    for cte in &ctes {
                        push(1, cte.name.clone(), SuggestionKind::Cte, Some("cte".into()));
                    }
                    for obj in &schema.objects {
                        push(
                            2,
                            unqualified_object_label(schema.engine, obj),
                            object_kind(obj),
                            Some(obj.kind.clone()),
                        );
                    }
                    for s in &schemas {
                        push(3, s.clone(), SuggestionKind::Schema, Some("schema".into()));
                    }
                    for func in SQL_FUNCTIONS {
                        push(
                            4,
                            (*func).to_string(),
                            SuggestionKind::Function,
                            Some("function".into()),
                        );
                    }
                }
            }
        }
    }

    ranked.sort_by_key(|(tier, qual, order, _)| (*tier, *qual, *order));

    let mut seen: HashSet<(String, SuggestionKind)> = HashSet::new();
    let mut out = Vec::new();
    for (_, _, _, item) in ranked {
        if seen.insert((item.label.to_ascii_lowercase(), item.kind)) {
            out.push(item);
            if out.len() >= MAX_SUGGESTIONS {
                break;
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_schema() -> CompletionSchema {
        CompletionSchema {
            engine: EngineKind::Postgres,
            objects: vec![
                CompletionObject {
                    schema: Some("public".into()),
                    name: "users".into(),
                    kind: "table".into(),
                    columns: vec![
                        CompletionColumn {
                            name: "id".into(),
                            data_type: "bigint".into(),
                            is_primary_key: true,
                        },
                        CompletionColumn {
                            name: "email".into(),
                            data_type: "text".into(),
                            is_primary_key: false,
                        },
                        CompletionColumn {
                            name: "created_at".into(),
                            data_type: "timestamptz".into(),
                            is_primary_key: false,
                        },
                    ],
                },
                CompletionObject {
                    schema: Some("public".into()),
                    name: "orders".into(),
                    kind: "table".into(),
                    columns: vec![
                        CompletionColumn {
                            name: "id".into(),
                            data_type: "bigint".into(),
                            is_primary_key: true,
                        },
                        CompletionColumn {
                            name: "user_id".into(),
                            data_type: "bigint".into(),
                            is_primary_key: false,
                        },
                        CompletionColumn {
                            name: "total".into(),
                            data_type: "numeric".into(),
                            is_primary_key: false,
                        },
                        CompletionColumn {
                            name: "status".into(),
                            data_type: "text".into(),
                            is_primary_key: false,
                        },
                    ],
                },
                CompletionObject {
                    schema: Some("analytics".into()),
                    name: "daily_revenue".into(),
                    kind: "view".into(),
                    columns: vec![
                        CompletionColumn {
                            name: "day".into(),
                            data_type: "date".into(),
                            is_primary_key: false,
                        },
                        CompletionColumn {
                            name: "revenue".into(),
                            data_type: "numeric".into(),
                            is_primary_key: false,
                        },
                    ],
                },
            ],
        }
    }

    fn labels(items: &[SqlSuggestion]) -> Vec<&str> {
        items.iter().map(|s| s.label.as_str()).collect()
    }

    #[test]
    fn alias_dot_resolves_columns_for_from_and_join() {
        let schema = sample_schema();
        let sql = "SELECT u. FROM users u JOIN orders AS o ON o.user_id = u.id";
        let cursor = sql.find("u.").unwrap() + 2;
        let items = complete_sql(&schema, sql, cursor);
        let got = labels(&items);
        assert_eq!(got, vec!["id", "email", "created_at"]);
        assert!(items.iter().all(|i| i.kind == SuggestionKind::Column));
        assert!(items[0].detail.as_deref().unwrap_or("").contains("bigint"));

        // Alias `o.` with prefix `st`
        let sql2 = "SELECT o.st FROM users u JOIN orders AS o ON o.user_id = u.id";
        let cursor2 = sql2.find("o.st").unwrap() + 4;
        let items2 = complete_sql(&schema, sql2, cursor2);
        assert_eq!(labels(&items2), vec!["status"]);
    }

    #[test]
    fn cte_explicit_and_inferred_columns() {
        let schema = sample_schema();
        // Explicit CTE column list
        let sql = "WITH active (uid, mail) AS (SELECT id, email FROM users) SELECT a. FROM active a";
        let cursor = sql.find("a.").unwrap() + 2;
        let items = complete_sql(&schema, sql, cursor);
        assert_eq!(labels(&items), vec!["uid", "mail"]);

        // Inferred CTE columns from SELECT list + AS alias
        let sql2 = "WITH recent AS (SELECT id, total AS amt FROM orders) SELECT r. FROM recent r";
        let cursor2 = sql2.find("r.").unwrap() + 2;
        let items2 = complete_sql(&schema, sql2, cursor2);
        assert_eq!(labels(&items2), vec!["id", "amt"]);

        // CTE name suggested in FROM clause
        let sql3 = "WITH recent AS (SELECT id FROM orders) SELECT * FROM rec";
        let cursor3 = sql3.len();
        let items3 = complete_sql(&schema, sql3, cursor3);
        assert_eq!(items3[0].label, "recent");
        assert_eq!(items3[0].kind, SuggestionKind::Cte);
    }

    #[test]
    fn subquery_alias_resolves_inferred_columns() {
        let schema = sample_schema();
        let sql = "SELECT sub. FROM (SELECT id, status AS state FROM orders) sub";
        let cursor = sql.find("sub.").unwrap() + 4;
        let items = complete_sql(&schema, sql, cursor);
        assert_eq!(labels(&items), vec!["id", "state"]);
    }

    #[test]
    fn schema_dot_lists_tables_and_schema_table_dot_lists_columns() {
        let schema = sample_schema();
        let sql = "SELECT * FROM analytics.";
        let items = complete_sql(&schema, sql, sql.len());
        assert_eq!(labels(&items), vec!["daily_revenue"]);
        assert_eq!(items[0].kind, SuggestionKind::View);

        let sql2 = "SELECT analytics.daily_revenue. FROM analytics.daily_revenue";
        let cursor2 = sql2.find("daily_revenue.").unwrap() + "daily_revenue.".len();
        let items2 = complete_sql(&schema, sql2, cursor2);
        assert_eq!(labels(&items2), vec!["day", "revenue"]);
    }

    #[test]
    fn from_prioritizes_tables_and_where_prioritizes_in_scope_columns() {
        let schema = sample_schema();
        // After FROM, tables come before columns/keywords.
        let sql = "SELECT * FROM u";
        let items = complete_sql(&schema, sql, sql.len());
        assert_eq!(items[0].label, "users");
        assert_eq!(items[0].kind, SuggestionKind::Table);

        // In WHERE with `orders` in scope, `status` / `user_id` come first.
        let sql2 = "SELECT * FROM orders WHERE st";
        let items2 = complete_sql(&schema, sql2, sql2.len());
        assert_eq!(items2[0].label, "status");
        assert_eq!(items2[0].kind, SuggestionKind::Column);
    }

    #[test]
    fn incomplete_mid_edit_sql_is_safe_and_resolves_scope() {
        let schema = sample_schema();
        // Broken/incomplete SQL (unclosed paren, unfinished WHERE)
        let sql = "SELECT u.em FROM users u WHERE (u.id = ";
        let cursor = sql.find("u.em").unwrap() + 4;
        let items = complete_sql(&schema, sql, cursor);
        assert_eq!(labels(&items), vec!["email"]);

        // UTF-8 mid-char byte offset never panics.
        let utf8 = "SELECT 'chào' FROM users WHERE em";
        let _ = complete_sql(&schema, utf8, utf8.find('à').unwrap() + 1);
    }

    #[test]
    fn multi_statement_aliases_do_not_leak() {
        let schema = sample_schema();
        let sql = "SELECT u.id FROM users u;\nSELECT u. FROM orders o";
        let cursor = sql.rfind("u.").unwrap() + 2;
        let items = complete_sql(&schema, sql, cursor);
        // `u` was only defined in statement #1, NOT statement #2!
        assert!(items.is_empty(), "expected no leak from stmt 1, got {items:?}");

        // Meanwhile `o.` in statement #2 DOES resolve to `orders`.
        let sql2 = "SELECT u.id FROM users u;\nSELECT o. FROM orders o";
        let cursor2 = sql2.rfind("o.").unwrap() + 2;
        let items2 = complete_sql(&schema, sql2, cursor2);
        assert_eq!(labels(&items2), vec!["id", "user_id", "total", "status"]);
    }

    #[test]
    fn trailing_unclosed_lparen_never_panics() {
        let schema = sample_schema();
        for (sql, needle) in [
            ("SELECT u. FROM users u JOIN (", "u."),
            ("SELECT u. FROM users u WHERE EXISTS (WITH a (", "u."),
            ("SELECT u. FROM users u WHERE EXISTS (WITH a AS (", "u."),
        ] {
            let cursor = sql.find(needle).unwrap() + needle.len();
            let items = complete_sql(&schema, sql, cursor);
            assert_eq!(labels(&items), vec!["id", "email", "created_at"], "{sql}");
        }
    }

    #[test]
    fn suppresses_completion_inside_strings_comments_and_numbers() {
        let mut schema = sample_schema();
        schema.objects[0].columns.push(CompletionColumn {
            name: "address_1".into(),
            data_type: "text".into(),
            is_primary_key: false,
        });

        let in_str = "SELECT 'users.' FROM users";
        let c_str = in_str.find("users.").unwrap() + "users.".len();
        assert!(complete_sql(&schema, in_str, c_str).is_empty());

        let in_line_comment = "SELECT * FROM users u -- u.";
        assert!(complete_sql(&schema, in_line_comment, in_line_comment.len()).is_empty());

        let in_block_comment = "SELECT /* u. */ * FROM users u";
        let c_blk = in_block_comment.find("u.").unwrap() + 2;
        assert!(complete_sql(&schema, in_block_comment, c_blk).is_empty());

        let num = "SELECT * FROM users WHERE id = 1";
        assert!(complete_sql(&schema, num, num.len()).is_empty());
    }

    #[test]
    fn pg_non_default_schema_tables_are_qualified_without_colliding() {
        let mut schema = sample_schema();
        schema.objects.push(CompletionObject {
            schema: Some("public".into()),
            name: "events".into(),
            kind: "table".into(),
            columns: vec![],
        });
        schema.objects.push(CompletionObject {
            schema: Some("analytics".into()),
            name: "events".into(),
            kind: "table".into(),
            columns: vec![],
        });

        let sql = "SELECT * FROM daily";
        let items = complete_sql(&schema, sql, sql.len());
        assert_eq!(items[0].label, "analytics.daily_revenue");

        let sql2 = "SELECT * FROM ev";
        let items2 = complete_sql(&schema, sql2, sql2.len());
        let got = labels(&items2);
        assert!(got.contains(&"events"), "{got:?}");
        assert!(got.contains(&"analytics.events"), "{got:?}");
    }

    #[test]
    fn mssql_default_dbo_omits_prefix_and_non_default_schema_qualifies() {
        let schema = CompletionSchema {
            engine: EngineKind::MsSql,
            objects: vec![
                CompletionObject {
                    schema: Some("dbo".into()),
                    name: "orders".into(),
                    kind: "table".into(),
                    columns: vec![],
                },
                CompletionObject {
                    schema: Some("sales".into()),
                    name: "orders".into(),
                    kind: "table".into(),
                    columns: vec![],
                },
            ],
        };
        let items = complete_sql(&schema, "SELECT * FROM ord", "SELECT * FROM ord".len());
        let got = labels(&items);
        assert!(got.contains(&"orders"), "{got:?}");
        assert!(got.contains(&"sales.orders"), "{got:?}");
    }
}
