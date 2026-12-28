//! Span-aware SQL statement splitter and cursor-to-statement resolution.
//!
//! Handles quotes (`'...'`, PG `E'...'`, `"..."`, `` `...` ``), comments (`--`, MySQL `#`,
//! `/* ... */` nested on PostgreSQL, MySQL `/*!...*/`), PostgreSQL `$tag$...$tag$`, and
//! MySQL `DELIMITER`.

use std::ops::Range;

use manta_core::connection::EngineKind;
use manta_core::engine_spec::{ClassifierKind, IdentQuoteStyle, SqlParserDialectKind};

/// One executable SQL statement located within the original source string.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatementSpan {
    /// 1-based statement index in the script.
    pub index: u64,
    /// Byte offset of the first non-whitespace byte of this statement in the original input.
    pub start: usize,
    /// Byte offset immediately after the last non-whitespace byte of this statement (excluding
    /// the terminating delimiter).
    pub end: usize,
    /// 1-based line number of `start`.
    pub line: u64,
    /// Trimmed SQL text of the statement (without the terminating delimiter).
    pub sql: String,
}

#[derive(Debug, Clone)]
struct SpanWindow {
    span: StatementSpan,
    win_start: usize,
    win_end: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum LexState {
    Normal,
    SingleQuote { escape_backslash: bool },
    DoubleQuote,
    BacktickQuote,
    BlockComment { depth: usize },
    DollarQuote { tag: String },
}

fn is_ident_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_'
}

fn is_ident_cont(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn try_dollar_tag(bytes: &[u8], i: usize) -> Option<(String, usize)> {
    if bytes.get(i) != Some(&b'$') {
        return None;
    }
    let mut j = i + 1;
    if j < bytes.len() && is_ident_start(bytes[j]) {
        j += 1;
        while j < bytes.len() && is_ident_cont(bytes[j]) {
            j += 1;
        }
    }
    if bytes.get(j) == Some(&b'$') {
        let tag = std::str::from_utf8(&bytes[i..=j]).ok()?.to_string();
        Some((tag, j + 1))
    } else {
        None
    }
}

#[derive(Debug, Clone, Copy)]
struct SpanSyntax {
    hash_comments: bool,
    delimiter_directive: bool,
    dollar_quoting: bool,
    backtick_ident: bool,
    is_mysql_dialect: bool,
    is_pg_dialect: bool,
}

fn span_syntax(engine: EngineKind) -> SpanSyntax {
    let sql = engine.spec().sql;
    SpanSyntax {
        hash_comments: sql.is_some_and(|s| s.supports_hash_comments),
        delimiter_directive: sql.is_some_and(|s| s.supports_delimiter_directive),
        dollar_quoting: sql.is_some_and(|s| s.supports_dollar_quoting),
        backtick_ident: sql.is_some_and(|s| s.quote_style == IdentQuoteStyle::Backtick),
        is_mysql_dialect: sql.is_some_and(|s| s.parser_dialect == SqlParserDialectKind::MySql),
        is_pg_dialect: sql.is_some_and(|s| s.parser_dialect == SqlParserDialectKind::Postgres),
    }
}

/// Strips leading whitespace and non-executable SQL comments (`--`, `#` on MySQL/MariaDB,
/// `/* ... */` nested on PostgreSQL). Preserves MySQL conditional comments (`/*!...*/`).
pub(crate) fn strip_leading_comments(engine: EngineKind, mut s: &str) -> &str {
    let syntax = span_syntax(engine);
    loop {
        s = s.trim_start();
        if s.starts_with("--") || (syntax.hash_comments && s.starts_with('#')) {
            s = match s.find('\n') {
                Some(i) => &s[i + 1..],
                None => return "",
            };
        } else if s.starts_with("/*") {
            if syntax.is_mysql_dialect && s.starts_with("/*!") {
                return s;
            }
            let bytes = s.as_bytes();
            let mut i = 2usize;
            let mut depth = 1usize;
            while i + 1 < bytes.len() && depth > 0 {
                if syntax.is_pg_dialect && bytes[i] == b'/' && bytes[i + 1] == b'*' {
                    depth += 1;
                    i += 2;
                } else if bytes[i] == b'*' && bytes[i + 1] == b'/' {
                    depth -= 1;
                    i += 2;
                } else {
                    i += 1;
                }
            }
            if depth > 0 {
                return "";
            }
            s = &s[i..];
        } else {
            return s;
        }
    }
}

/// Clamps `byte` to `s.len()` and snaps down to the nearest valid UTF-8 char boundary.
pub(crate) fn clamp_char_boundary(s: &str, byte: usize) -> usize {
    let mut c = byte.min(s.len());
    while c > 0 && !s.is_char_boundary(c) {
        c -= 1;
    }
    c
}

fn line_number_at(sql: &str, byte: usize) -> u64 {
    1 + sql[..byte].bytes().filter(|&b| b == b'\n').count() as u64
}

fn trim_span(sql: &str, raw_start: usize, raw_end: usize) -> Option<(usize, usize)> {
    let slice = &sql[raw_start..raw_end];
    let trimmed_start_delta = slice.len() - slice.trim_start().len();
    let trimmed = slice.trim();
    if trimmed.is_empty() {
        return None;
    }
    let start = raw_start + trimmed_start_delta;
    let end = start + trimmed.len();
    Some((start, end))
}

fn split_with_windows(engine: EngineKind, sql: &str) -> Vec<SpanWindow> {
    let syntax = span_syntax(engine);
    let bytes = sql.as_bytes();
    let mut delimiter = ";".to_string();
    let mut state = LexState::Normal;
    let content_start = if sql.starts_with('\u{feff}') {
        '\u{feff}'.len_utf8()
    } else {
        0
    };
    let mut i = content_start;
    let mut stmt_raw_start = i;
    let mut win_start = 0usize;
    let mut out = Vec::new();
    let mut next_index = 1u64;

    let mut push_chunk = |raw_start: usize, raw_end: usize, w_start: usize, w_end: usize| {
        if let Some((start, end)) = trim_span(sql, raw_start, raw_end) {
            let trimmed = &sql[start..end];
            if !strip_leading_comments(engine, trimmed).is_empty() {
                let span = StatementSpan {
                    index: next_index,
                    start,
                    end,
                    line: line_number_at(sql, start),
                    sql: trimmed.to_string(),
                };
                next_index += 1;
                out.push(SpanWindow {
                    span,
                    win_start: w_start,
                    win_end: w_end,
                });
            }
        }
    };

    while i < bytes.len() {
        match &mut state {
            LexState::Normal => {
                // MySQL `DELIMITER <tok>` directive at start of a line when outside quotes/comments
                // and current chunk has at most whitespace/comments.
                let at_line_start = i == content_start || (i > 0 && bytes[i - 1] == b'\n');
                if at_line_start
                    && syntax.delimiter_directive
                    && strip_leading_comments(engine, &sql[stmt_raw_start..i]).is_empty()
                {
                    let line_end = bytes[i..]
                        .iter()
                        .position(|&b| b == b'\n')
                        .map_or(bytes.len(), |off| i + off);
                    let line_str = sql[i..line_end].trim();
                    if let Some(prefix) = line_str.get(..9)
                        && prefix.eq_ignore_ascii_case("DELIMITER")
                        && let Some(rest) = line_str.get(9..)
                        && rest.starts_with(char::is_whitespace)
                    {
                        let new_delim = rest.trim();
                        if !new_delim.is_empty() {
                            delimiter = new_delim.to_string();
                            i = (line_end + 1).min(bytes.len());
                            stmt_raw_start = i;
                            win_start = i;
                            continue;
                        }
                    }
                }

                // Delimiter match.
                let d_len = delimiter.len();
                if d_len > 0 && bytes[i..].starts_with(delimiter.as_bytes()) {
                    let delim_end = i + d_len;
                    push_chunk(stmt_raw_start, i, win_start, delim_end);
                    i = delim_end;
                    stmt_raw_start = i;
                    win_start = i;
                    continue;
                }

                // Line comments: `--` or MySQL `#`.
                if bytes[i..].starts_with(b"--") || (syntax.hash_comments && bytes[i] == b'#') {
                    i = bytes[i..]
                        .iter()
                        .position(|&b| b == b'\n')
                        .map_or(bytes.len(), |off| i + off + 1);
                    continue;
                }

                // Block comment start `/*`.
                if bytes[i..].starts_with(b"/*") {
                    state = LexState::BlockComment { depth: 1 };
                    i += 2;
                    continue;
                }

                // PostgreSQL dollar-quoting `$tag$`.
                if syntax.dollar_quoting
                    && bytes[i] == b'$'
                    && let Some((tag, next_i)) = try_dollar_tag(bytes, i)
                {
                    state = LexState::DollarQuote { tag };
                    i = next_i;
                    continue;
                }

                match bytes[i] {
                    b'\'' => {
                        let pg_e_escape = syntax.is_pg_dialect
                            && i > 0
                            && matches!(bytes[i - 1], b'E' | b'e')
                            && !(i > 1 && is_ident_cont(bytes[i - 2]));
                        state = LexState::SingleQuote {
                            escape_backslash: syntax.is_mysql_dialect || pg_e_escape,
                        };
                        i += 1;
                    }
                    b'"' => {
                        state = LexState::DoubleQuote;
                        i += 1;
                    }
                    b'`' if syntax.backtick_ident => {
                        state = LexState::BacktickQuote;
                        i += 1;
                    }
                    _ => {
                        let ch = sql[i..].chars().next().unwrap();
                        i += ch.len_utf8();
                    }
                }
            }
            LexState::SingleQuote { escape_backslash } => {
                if *escape_backslash && bytes[i] == b'\\' && i + 1 < bytes.len() {
                    let ch = sql[i + 1..].chars().next().unwrap();
                    i += 1 + ch.len_utf8();
                } else if bytes[i] == b'\'' {
                    if bytes.get(i + 1) == Some(&b'\'') {
                        i += 2;
                    } else {
                        state = LexState::Normal;
                        i += 1;
                    }
                } else {
                    let ch = sql[i..].chars().next().unwrap();
                    i += ch.len_utf8();
                }
            }
            LexState::DoubleQuote => {
                if bytes[i] == b'"' {
                    if bytes.get(i + 1) == Some(&b'"') {
                        i += 2;
                    } else {
                        state = LexState::Normal;
                        i += 1;
                    }
                } else {
                    let ch = sql[i..].chars().next().unwrap();
                    i += ch.len_utf8();
                }
            }
            LexState::BacktickQuote => {
                if bytes[i] == b'`' {
                    if bytes.get(i + 1) == Some(&b'`') {
                        i += 2;
                    } else {
                        state = LexState::Normal;
                        i += 1;
                    }
                } else {
                    let ch = sql[i..].chars().next().unwrap();
                    i += ch.len_utf8();
                }
            }
            LexState::BlockComment { depth } => {
                if syntax.is_pg_dialect && bytes[i..].starts_with(b"/*") {
                    *depth += 1;
                    i += 2;
                } else if bytes[i..].starts_with(b"*/") {
                    *depth -= 1;
                    i += 2;
                    if *depth == 0 {
                        state = LexState::Normal;
                    }
                } else {
                    let ch = sql[i..].chars().next().unwrap();
                    i += ch.len_utf8();
                }
            }
            LexState::DollarQuote { tag } => {
                if bytes[i..].starts_with(tag.as_bytes()) {
                    i += tag.len();
                    state = LexState::Normal;
                } else {
                    let ch = sql[i..].chars().next().unwrap();
                    i += ch.len_utf8();
                }
            }
        }
    }

    // Flush trailing statement without a final delimiter.
    push_chunk(stmt_raw_start, bytes.len(), win_start, bytes.len());
    out
}

/// The lines of a Redis script, each with the start of the next one. A byte order mark and the
/// line breaks do not belong to the lines.
pub fn redis_lines(input: &str) -> impl Iterator<Item = (Range<usize>, usize)> + '_ {
    let mut next = if input.starts_with('\u{feff}') {
        '\u{feff}'.len_utf8()
    } else {
        0
    };
    std::iter::from_fn(move || {
        let start = next;
        let rest = input.get(start..).filter(|rest| !rest.is_empty())?;
        let line = rest.find('\n').map_or(rest, |end| &rest[..end]);
        next = (start + line.len() + 1).min(input.len());
        let line = line.strip_suffix('\r').unwrap_or(line);
        Some((start..start + line.len(), next))
    })
}

/// Whether a line of a Redis script is a note, not a command.
pub(crate) fn is_redis_note(line: &str) -> bool {
    let line = line.trim_start();
    line.starts_with('#') || line.starts_with("//")
}

fn split_redis_with_windows(input: &str) -> Vec<SpanWindow> {
    let mut out = Vec::new();
    let mut next_index = 1u64;
    for (line, win_end) in redis_lines(input) {
        if let Some((start, end)) = trim_span(input, line.start, line.end)
            && !is_redis_note(&input[start..end])
        {
            out.push(SpanWindow {
                span: StatementSpan {
                    index: next_index,
                    start,
                    end,
                    line: line_number_at(input, start),
                    sql: input[start..end].to_string(),
                },
                win_start: line.start,
                win_end,
            });
            next_index += 1;
        }
    }
    out
}

fn split_windows_for_engine(engine: EngineKind, input: &str) -> Vec<SpanWindow> {
    match engine.spec().classifier {
        ClassifierKind::Sql => split_with_windows(engine, input),
        ClassifierKind::MongoMql => crate::mql_format::split_mql_with_windows(input)
            .into_iter()
            .map(|w| SpanWindow {
                span: w.span,
                win_start: w.win_start,
                win_end: w.win_end,
            })
            .collect(),
        ClassifierKind::RedisCli => split_redis_with_windows(input),
    }
}

/// Splits `sql` into executable statements with exact byte spans and 1-based line numbers.
pub fn split_statements_with_spans(engine: EngineKind, sql: &str) -> Vec<StatementSpan> {
    split_windows_for_engine(engine, sql)
        .into_iter()
        .map(|w| w.span)
        .collect()
}

/// Returns the statement covering `cursor_byte` (clamped and snapped to a UTF-8 char boundary).
///
/// Effective selection windows run from the previous delimiter up to and including a statement's
/// own terminating delimiter. If `cursor_byte` falls in trailing whitespace/comments after the
/// final delimiter, returns the last statement before the cursor (or the first statement if the
/// cursor is before all statements).
pub fn statement_at_cursor(
    engine: EngineKind,
    sql: &str,
    cursor_byte: usize,
) -> Option<StatementSpan> {
    let windows = split_windows_for_engine(engine, sql);
    if windows.is_empty() {
        return None;
    }
    let cursor = clamp_char_boundary(sql, cursor_byte);

    // Prefer the first statement whose effective window `[win_start, win_end]` contains `cursor`.
    // Because windows are ordered and share only the boundary byte right after a delimiter,
    // `cursor == prev.win_end` matches `prev` (user typing right after `SELECT 1;`).
    if let Some(hit) = windows
        .iter()
        .find(|w| cursor >= w.win_start && cursor <= w.win_end)
    {
        return Some(hit.span.clone());
    }

    // Cursor fell outside any window (e.g. trailing comment/whitespace after final `;`, or
    // inside a skipped `DELIMITER` directive). Return the last statement before cursor, else first.
    windows
        .iter()
        .rfind(|w| w.span.start <= cursor)
        .or_else(|| windows.first())
        .map(|w| w.span.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_multiple_statements_with_exact_spans_and_lines() {
        let sql = "SELECT 1;\nSELECT 2;\nSELECT 3";
        let spans = split_statements_with_spans(EngineKind::Postgres, sql);
        assert_eq!(spans.len(), 3);
        assert_eq!(spans[0].index, 1);
        assert_eq!(spans[0].line, 1);
        assert_eq!(spans[0].sql, "SELECT 1");
        assert_eq!(&sql[spans[0].start..spans[0].end], "SELECT 1");

        assert_eq!(spans[1].index, 2);
        assert_eq!(spans[1].line, 2);
        assert_eq!(spans[1].sql, "SELECT 2");
        assert_eq!(&sql[spans[1].start..spans[1].end], "SELECT 2");

        assert_eq!(spans[2].index, 3);
        assert_eq!(spans[2].line, 3);
        assert_eq!(spans[2].sql, "SELECT 3");
        assert_eq!(&sql[spans[2].start..spans[2].end], "SELECT 3");
    }

    #[test]
    fn cursor_resolution_at_every_boundary_position() {
        let sql = "  SELECT 1;\n\n  SELECT 2;  SELECT 3;\n-- trailing comment\n";
        let spans = split_statements_with_spans(EngineKind::Sqlite, sql);
        assert_eq!(spans.len(), 3);

        // Before statement #1 -> statement #1.
        assert_eq!(
            statement_at_cursor(EngineKind::Sqlite, sql, 0).unwrap().sql,
            "SELECT 1"
        );
        // Inside statement #1.
        assert_eq!(
            statement_at_cursor(EngineKind::Sqlite, sql, spans[0].start + 3)
                .unwrap()
                .sql,
            "SELECT 1"
        );
        // Right after ';' of statement #1 (spans[0].end + 1) -> statement #1.
        assert_eq!(
            statement_at_cursor(EngineKind::Sqlite, sql, spans[0].end + 1)
                .unwrap()
                .sql,
            "SELECT 1"
        );
        // In blank line between statement #1 and #2 -> statement #2 (its window starts after stmt 1's ';').
        let blank_line_pos = spans[0].end + 2;
        assert_eq!(
            statement_at_cursor(EngineKind::Sqlite, sql, blank_line_pos)
                .unwrap()
                .sql,
            "SELECT 2"
        );
        // Right after ';' of statement #2 on same line as statement #3 -> statement #2.
        assert_eq!(
            statement_at_cursor(EngineKind::Sqlite, sql, spans[1].end + 1)
                .unwrap()
                .sql,
            "SELECT 2"
        );
        // At start of statement #3 -> statement #3.
        assert_eq!(
            statement_at_cursor(EngineKind::Sqlite, sql, spans[2].start)
                .unwrap()
                .sql,
            "SELECT 3"
        );
        // In trailing comment / EOF after final ';' -> last statement (#3).
        assert_eq!(
            statement_at_cursor(EngineKind::Sqlite, sql, sql.len())
                .unwrap()
                .sql,
            "SELECT 3"
        );
        // Out-of-bounds cursor_byte clamps safely.
        assert_eq!(
            statement_at_cursor(EngineKind::Sqlite, sql, sql.len() + 99)
                .unwrap()
                .sql,
            "SELECT 3"
        );
    }

    #[test]
    fn semicolons_inside_strings_comments_and_dollar_quotes_do_not_split() {
        let sql = "CREATE FUNCTION f() RETURNS int AS $fn$\nBEGIN\n  RETURN 1;\nEND;\n$fn$ LANGUAGE plpgsql;\nSELECT 'a;b', E'c\\';d' -- semi;comment\n/* nested /* ; */ ; */ ;";
        let spans = split_statements_with_spans(EngineKind::Postgres, sql);
        assert_eq!(spans.len(), 2, "{spans:?}");
        assert!(spans[0].sql.contains("RETURN 1;"));
        assert!(spans[1].sql.contains("'a;b'"));

        // Cursor inside the string literal containing ';' resolves to statement #2.
        let semi_in_str = sql.find("a;b").unwrap() + 1;
        assert_eq!(
            statement_at_cursor(EngineKind::Postgres, sql, semi_in_str)
                .unwrap()
                .index,
            2
        );
    }

    #[test]
    fn mysql_delimiter_and_conditional_comments() {
        let sql = "/*!40101 SET NAMES utf8mb4 */;\nDELIMITER $$\nCREATE PROCEDURE p()\nBEGIN\n  SELECT 1;\nEND$$\nDELIMITER ;\nSELECT 2;";
        let spans = split_statements_with_spans(EngineKind::MySql, sql);
        assert_eq!(spans.len(), 3, "{spans:?}");
        assert!(spans[0].sql.starts_with("/*!40101"));
        assert!(spans[1].sql.contains("CREATE PROCEDURE"));
        assert_eq!(spans[2].sql, "SELECT 2");
    }

    #[test]
    fn utf8_mid_char_cursor_never_panics() {
        let sql = "SELECT 'xin chào'; SELECT 'việt nam';";
        let multi_byte = sql.find('à').unwrap() + 1; // middle of UTF-8 char
        assert!(!sql.is_char_boundary(multi_byte));
        let span = statement_at_cursor(EngineKind::Postgres, sql, multi_byte).unwrap();
        assert_eq!(span.index, 1);
    }

    #[test]
    fn comments_only_input_returns_none() {
        let sql = "-- just a comment\n/* block */\n   ";
        assert!(split_statements_with_spans(EngineKind::Postgres, sql).is_empty());
        assert!(statement_at_cursor(EngineKind::Postgres, sql, 5).is_none());
    }

    #[test]
    fn bom_before_mysql_delimiter_is_handled() {
        let sql = "\u{feff}DELIMITER ;;\nCREATE PROCEDURE p() BEGIN SELECT 1; END;;\nDELIMITER ;\nSELECT 2;";
        let spans = split_statements_with_spans(EngineKind::MySql, sql);
        assert_eq!(spans.len(), 2, "{spans:?}");
        assert!(spans[0].sql.contains("CREATE PROCEDURE"));
        assert_eq!(spans[1].sql, "SELECT 2");
    }

    #[test]
    fn clickhouse_backticks_and_mariadb_delimiters_preserve_spans() {
        let ch_sql = "SELECT `a;b` FROM `events`;\nSELECT 2;";
        let ch_spans = split_statements_with_spans(EngineKind::ClickHouse, ch_sql);
        assert_eq!(ch_spans.len(), 2, "{ch_spans:?}");
        assert_eq!(ch_spans[0].sql, "SELECT `a;b` FROM `events`");
        assert_eq!(ch_spans[1].sql, "SELECT 2");

        let maria_sql = "# maria comment\nDELIMITER $$\nSELECT 1; SELECT 2$$\nDELIMITER ;\nSELECT 3;";
        let maria_spans = split_statements_with_spans(EngineKind::MariaDb, maria_sql);
        assert_eq!(maria_spans.len(), 2, "{maria_spans:?}");
        assert_eq!(maria_spans[1].sql, "SELECT 3");
    }

    #[test]
    fn dispatches_mongo_mql_and_redis_cli_by_classifier_kind() {
        let mql = "db.users.find({ a: 'x;y' }).limit(5);\ndb.orders.countDocuments({})";
        let mql_spans = split_statements_with_spans(EngineKind::MongoDb, mql);
        assert_eq!(mql_spans.len(), 2, "{mql_spans:?}");
        assert_eq!(mql_spans[0].sql, "db.users.find({ a: 'x;y' }).limit(5)");
        assert_eq!(mql_spans[1].sql, "db.orders.countDocuments({})");
        assert_eq!(
            statement_at_cursor(EngineKind::MongoDb, mql, mql_spans[1].start + 3)
                .unwrap()
                .index,
            2
        );

        let redis = "# comment\nGET user:1\n\nSET user:2 \"hello\"\n";
        let redis_spans = split_statements_with_spans(EngineKind::Redis, redis);
        assert_eq!(redis_spans.len(), 2, "{redis_spans:?}");
        assert_eq!(redis_spans[0].sql, "GET user:1");
        assert_eq!(redis_spans[1].sql, "SET user:2 \"hello\"");
    }
}
