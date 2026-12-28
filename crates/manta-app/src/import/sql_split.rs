//! Streaming SQL statement splitter with quotes, comments, PostgreSQL dollar-quoting,
//! MySQL `DELIMITER`, `COPY ... FROM stdin` detection, and cross-database scope guards.

use crate::i18n::tr;
use crate::trf;
use std::io::BufRead;

use manta_core::connection::EngineKind;
use manta_core::driver::SqlChunk;
use manta_core::engine_spec::{IdentQuoteStyle, SqlParserDialectKind};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SqlSplitError {
    pub line: u64,
    pub message: String,
}

#[derive(Debug, Clone, Copy)]
struct SplitSyntax {
    hash_comments: bool,
    delimiter_directive: bool,
    dollar_quoting: bool,
    backtick_ident: bool,
    is_mysql_dialect: bool,
    is_pg_dialect: bool,
}

fn split_syntax(engine: EngineKind) -> SplitSyntax {
    let sql = engine.spec().sql;
    SplitSyntax {
        hash_comments: sql.is_some_and(|s| s.supports_hash_comments),
        delimiter_directive: sql.is_some_and(|s| s.supports_delimiter_directive),
        dollar_quoting: sql.is_some_and(|s| s.supports_dollar_quoting),
        backtick_ident: sql.is_some_and(|s| s.quote_style == IdentQuoteStyle::Backtick),
        is_mysql_dialect: sql.is_some_and(|s| s.parser_dialect == SqlParserDialectKind::MySql),
        is_pg_dialect: sql.is_some_and(|s| s.parser_dialect == SqlParserDialectKind::Postgres),
    }
}

/// Strips leading whitespace and non-executable SQL comments (`--`, `#` on MySQL, `/* ... */`
/// with nested tracking on PostgreSQL). Preserves MySQL conditional comments (`/*!...*/`).
fn strip_leading_comments(engine: EngineKind, mut s: &str) -> &str {
    let syntax = split_syntax(engine);
    loop {
        s = s.trim_start();
        if s.starts_with("--") || (syntax.hash_comments && s.starts_with('#')) {
            s = match s.find('\n') {
                Some(i) => &s[i + 1..],
                None => return "",
            };
        } else if s.starts_with("/*") {
            // MySQL executable conditional comment `/*!...*/` is executable SQL, NOT a comment!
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

/// If `body` is a MySQL conditional comment (`/*!40101 ... */`), unwraps the `/*![digits]` prefix
/// and trailing `*/` so scope checks inspect the inner executable SQL.
fn unwrap_mysql_conditional(engine: EngineKind, body: &str) -> &str {
    if !split_syntax(engine).is_mysql_dialect {
        return body;
    }
    let Some(rest) = body.strip_prefix("/*!") else {
        return body;
    };
    let rest = rest.trim_start_matches(|c: char| c.is_ascii_digit());
    let rest = rest.trim_start();
    if let Some(end) = rest.find("*/") {
        rest[..end].trim()
    } else {
        rest.trim()
    }
}

fn unquote_ident(tok: &str) -> &str {
    let t = tok.trim().trim_end_matches(';').trim();
    t.strip_prefix('`')
        .and_then(|x| x.strip_suffix('`'))
        .or_else(|| t.strip_prefix('"').and_then(|x| x.strip_suffix('"')))
        .or_else(|| t.strip_prefix('[').and_then(|x| x.strip_suffix(']')))
        .unwrap_or(t)
}

/// Extracts the leading keyword (ASCII letters or `\connect`/`\c`) and the remainder of `s`,
/// supporting forms like `USE\`other_db\`` where no space separates `USE` from the backtick.
fn split_leading_command(s: &str) -> (&str, &str) {
    if s.starts_with('\\') {
        let end = s
            .find(|c: char| c.is_whitespace())
            .unwrap_or(s.len());
        return (&s[..end], s[end..].trim_start());
    }
    let end = s
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .unwrap_or(s.len());
    (&s[..end], s[end..].trim_start())
}

/// Checks whether a single SQL statement attempts to switch databases (`USE <other_db>`,
/// `ATTACH DATABASE`, `\connect`/`\c`) or uses unsupported `COPY ... FROM stdin`.
pub fn check_statement_scope(
    engine: EngineKind,
    target_db: &str,
    sql: &str,
) -> Result<(), String> {
    let body = strip_leading_comments(engine, sql);
    if body.is_empty() {
        return Ok(());
    }
    let body = unwrap_mysql_conditional(engine, body);
    let body = strip_leading_comments(engine, body);
    if body.is_empty() {
        return Ok(());
    }
    let (first_tok, rest) = split_leading_command(body);
    let upper = first_tok.to_ascii_uppercase();

    if first_tok.eq_ignore_ascii_case("\\c") || first_tok.eq_ignore_ascii_case("\\connect") {
        return Err(
            tr("psql \\connect / \\c commands are blocked during SQL import; switch databases in the sidebar instead").into(),
        );
    }

    if upper == "ATTACH" {
        return Err(
            tr("ATTACH DATABASE statements are blocked during SQL import to keep writes scoped to the active database").into(),
        );
    }

    if upper == "USE" {
        let db_tok = rest.split_whitespace().next().unwrap_or("");
        let db = unquote_ident(db_tok);
        if db.is_empty() || !db.eq_ignore_ascii_case(target_db) {
            return Err(trf!("USE \"{database}\" switches away from target database \"{target_db}\" and is blocked during SQL import", database = db, target_db = target_db));
        }
    }

    if upper == "COPY" {
        let tokens: Vec<String> = body
            .split_whitespace()
            .map(|t| t.trim_end_matches(';').to_ascii_uppercase())
            .collect();
        if tokens
            .windows(2)
            .any(|w| w[0] == "FROM" && w[1] == "STDIN")
        {
            return Err(
                tr("PostgreSQL COPY ... FROM stdin dumps are not yet supported; use Backup & Restore / psql or INSERT-based dumps").into(),
            );
        }
    }

    Ok(())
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

/// Streaming lexer yielding individual SQL statements from any `BufRead` without loading the
/// entire file into memory.
pub struct SqlStatementStream<R: BufRead> {
    reader: R,
    engine: EngineKind,
    delimiter: String,
    state: LexState,
    buf: String,
    stmt_start_line: u64,
    current_line: u64,
    index: u64,
    pending: std::collections::VecDeque<SqlChunk>,
    eof: bool,
    line_scratch: String,
}

impl<R: BufRead> SqlStatementStream<R> {
    pub fn new(reader: R, engine: EngineKind) -> Self {
        Self {
            reader,
            engine,
            delimiter: ";".to_string(),
            state: LexState::Normal,
            buf: String::new(),
            stmt_start_line: 1,
            current_line: 0,
            index: 0,
            pending: std::collections::VecDeque::new(),
            eof: false,
            line_scratch: String::new(),
        }
    }

    fn flush_statement(&mut self) {
        let trimmed = self.buf.trim();
        if !trimmed.is_empty() && !strip_leading_comments(self.engine, trimmed).is_empty() {
            self.index += 1;
            self.pending.push_back(SqlChunk {
                index: self.index,
                line: self.stmt_start_line,
                sql: trimmed.to_string(),
            });
        }
        self.buf.clear();
    }

    fn process_line(&mut self, line: &str) {
        self.current_line += 1;
        let line = if self.current_line == 1 {
            line.strip_prefix('\u{feff}').unwrap_or(line)
        } else {
            line
        };

        let syntax = split_syntax(self.engine);

        // MySQL `DELIMITER <tok>` directive when outside quotes/comments and buffer holds at
        // most whitespace/comments (e.g. `-- Dumping routines` right before `DELIMITER ;;`).
        if self.state == LexState::Normal
            && syntax.delimiter_directive
            && strip_leading_comments(self.engine, &self.buf).is_empty()
        {
            let trimmed = line.trim();
            if let Some(prefix) = trimmed.get(..9)
                && prefix.eq_ignore_ascii_case("DELIMITER")
                && let Some(rest) = trimmed.get(9..)
                && rest.starts_with(char::is_whitespace)
            {
                let new_delim = rest.trim();
                if !new_delim.is_empty() {
                    self.delimiter = new_delim.to_string();
                    self.buf.clear();
                    return;
                }
            }
        }

        // psql meta-command line (`\connect ...`, `\c ...`) when outside quotes/comments.
        if self.state == LexState::Normal
            && syntax.is_pg_dialect
            && strip_leading_comments(self.engine, &self.buf).is_empty()
        {
            let trimmed = line.trim();
            if trimmed.starts_with("\\c ")
                || trimmed == "\\c"
                || trimmed.starts_with("\\connect ")
                || trimmed == "\\connect"
            {
                self.stmt_start_line = self.current_line;
                self.buf.clear();
                self.buf.push_str(trimmed);
                self.flush_statement();
                return;
            }
        }

        let bytes = line.as_bytes();
        let mut i = 0usize;

        while i < bytes.len() {
            if self.buf.is_empty() && !bytes[i].is_ascii_whitespace() {
                self.stmt_start_line = self.current_line;
            }
            match &mut self.state {
                LexState::Normal => {
                    // Check delimiter match first.
                    let d_len = self.delimiter.len();
                    if d_len > 0 && bytes[i..].starts_with(self.delimiter.as_bytes()) {
                        self.flush_statement();
                        i += d_len;
                        continue;
                    }
                    // Line comments: `--` or `#` (MySQL/MariaDB)
                    if bytes[i..].starts_with(b"--")
                        || (syntax.hash_comments && bytes[i] == b'#')
                    {
                        self.buf.push_str(&line[i..]);
                        break;
                    }
                    // Block comment start `/*`
                    if bytes[i..].starts_with(b"/*") {
                        self.buf.push_str("/*");
                        self.state = LexState::BlockComment { depth: 1 };
                        i += 2;
                        continue;
                    }
                    // PostgreSQL dollar-quoting `$tag$`
                    if syntax.dollar_quoting
                        && bytes[i] == b'$'
                        && let Some((tag, next_i)) = try_dollar_tag(bytes, i)
                    {
                        self.buf.push_str(&tag);
                        self.state = LexState::DollarQuote { tag };
                        i = next_i;
                        continue;
                    }
                    match bytes[i] {
                        b'\'' => {
                            let pg_e_escape = syntax.is_pg_dialect
                                && i > 0
                                && matches!(bytes[i - 1], b'E' | b'e')
                                && !(i > 1 && is_ident_cont(bytes[i - 2]));
                            self.buf.push('\'');
                            self.state = LexState::SingleQuote {
                                escape_backslash: syntax.is_mysql_dialect || pg_e_escape,
                            };
                            i += 1;
                        }
                        b'"' => {
                            self.buf.push('"');
                            self.state = LexState::DoubleQuote;
                            i += 1;
                        }
                        b'`' if syntax.backtick_ident => {
                            self.buf.push('`');
                            self.state = LexState::BacktickQuote;
                            i += 1;
                        }
                        _ => {
                            let ch = line[i..].chars().next().unwrap();
                            self.buf.push(ch);
                            i += ch.len_utf8();
                        }
                    }
                }
                LexState::SingleQuote { escape_backslash } => {
                    if *escape_backslash && bytes[i] == b'\\' && i + 1 < bytes.len() {
                        let c2 = line[i + 1..].chars().next().unwrap();
                        self.buf.push('\\');
                        self.buf.push(c2);
                        i += 1 + c2.len_utf8();
                    } else if bytes[i] == b'\'' {
                        self.buf.push('\'');
                        if bytes.get(i + 1) == Some(&b'\'') {
                            self.buf.push('\'');
                            i += 2;
                        } else {
                            self.state = LexState::Normal;
                            i += 1;
                        }
                    } else {
                        let ch = line[i..].chars().next().unwrap();
                        self.buf.push(ch);
                        i += ch.len_utf8();
                    }
                }
                LexState::DoubleQuote => {
                    if bytes[i] == b'"' {
                        self.buf.push('"');
                        if bytes.get(i + 1) == Some(&b'"') {
                            self.buf.push('"');
                            i += 2;
                        } else {
                            self.state = LexState::Normal;
                            i += 1;
                        }
                    } else {
                        let ch = line[i..].chars().next().unwrap();
                        self.buf.push(ch);
                        i += ch.len_utf8();
                    }
                }
                LexState::BacktickQuote => {
                    if bytes[i] == b'`' {
                        self.buf.push('`');
                        if bytes.get(i + 1) == Some(&b'`') {
                            self.buf.push('`');
                            i += 2;
                        } else {
                            self.state = LexState::Normal;
                            i += 1;
                        }
                    } else {
                        let ch = line[i..].chars().next().unwrap();
                        self.buf.push(ch);
                        i += ch.len_utf8();
                    }
                }
                LexState::BlockComment { depth } => {
                    if syntax.is_pg_dialect && bytes[i..].starts_with(b"/*") {
                        self.buf.push_str("/*");
                        *depth += 1;
                        i += 2;
                    } else if bytes[i..].starts_with(b"*/") {
                        self.buf.push_str("*/");
                        *depth -= 1;
                        if *depth == 0 {
                            self.state = LexState::Normal;
                        }
                        i += 2;
                    } else {
                        let ch = line[i..].chars().next().unwrap();
                        self.buf.push(ch);
                        i += ch.len_utf8();
                    }
                }
                LexState::DollarQuote { tag } => {
                    if bytes[i..].starts_with(tag.as_bytes()) {
                        let len = tag.len();
                        self.buf.push_str(tag);
                        self.state = LexState::Normal;
                        i += len;
                    } else {
                        let ch = line[i..].chars().next().unwrap();
                        self.buf.push(ch);
                        i += ch.len_utf8();
                    }
                }
            }
        }
    }
}

impl<R: BufRead> Iterator for SqlStatementStream<R> {
    type Item = Result<SqlChunk, SqlSplitError>;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if let Some(chunk) = self.pending.pop_front() {
                return Some(Ok(chunk));
            }
            if self.eof {
                return None;
            }
            self.line_scratch.clear();
            match self.reader.read_line(&mut self.line_scratch) {
                Ok(0) => {
                    self.eof = true;
                    self.flush_statement();
                    if let Some(chunk) = self.pending.pop_front() {
                        return Some(Ok(chunk));
                    }
                    return None;
                }
                Ok(_) => {
                    let line = std::mem::take(&mut self.line_scratch);
                    self.process_line(&line);
                    self.line_scratch = line;
                }
                Err(e) => {
                    self.eof = true;
                    return Some(Err(SqlSplitError {
                        line: self.current_line.max(1),
                        message: trf!("Error reading SQL file: {err}", err = e),
                    }));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;

    #[test]
    fn splits_quotes_comments_pg_dollar_quotes_and_mysql_delimiters() {
        let pg_sql = "-- header; comment\n\
            CREATE FUNCTION f() RETURNS INT AS $fn$\n\
            BEGIN\n\
              RETURN 1; -- semi inside dollar quote\n\
            END;\n\
            $fn$ LANGUAGE plpgsql;\n\
            INSERT INTO t VALUES ('a;b', 'it''s');\n";
        let stmts: Vec<SqlChunk> =
            SqlStatementStream::new(Cursor::new(pg_sql), EngineKind::Postgres)
                .map(|r| r.unwrap())
                .collect();
        assert_eq!(stmts.len(), 2);
        assert!(stmts[0].sql.contains("RETURN 1;"));
        assert!(stmts[1].sql.contains("'a;b'"));

        let my_sql = "DELIMITER $$\n\
            CREATE TRIGGER tr AFTER INSERT ON t FOR EACH ROW\n\
            BEGIN\n\
              INSERT INTO log VALUES (1);\n\
            END$$\n\
            DELIMITER ;\n\
            INSERT INTO t VALUES ('x\\';y');\n";
        let stmts: Vec<SqlChunk> = SqlStatementStream::new(Cursor::new(my_sql), EngineKind::MySql)
            .map(|r| r.unwrap())
            .collect();
        assert_eq!(stmts.len(), 2);
        assert!(stmts[0].sql.contains("INSERT INTO log VALUES (1);"));
        assert!(stmts[1].sql.contains("'x\\';y'"));
    }

    #[test]
    fn scope_guard_allows_same_db_and_set_but_blocks_cross_db_and_copy_stdin() {
        assert!(
            check_statement_scope(EngineKind::MySql, "shop", "SET FOREIGN_KEY_CHECKS = 0").is_ok()
        );
        assert!(check_statement_scope(EngineKind::MySql, "shop", "USE `SHOP`").is_ok());
        assert!(check_statement_scope(EngineKind::MySql, "shop", "USE other_db").is_err());
        assert!(
            check_statement_scope(
                EngineKind::Sqlite,
                "main",
                "ATTACH DATABASE '/tmp/x.db' AS x"
            )
            .is_err()
        );
        assert!(
            check_statement_scope(EngineKind::Postgres, "app", "\\connect prod_db").is_err()
        );
        assert!(
            check_statement_scope(
                EngineKind::Postgres,
                "app",
                "COPY public.users (id) FROM stdin"
            )
            .is_err()
        );
    }

    #[test]
    fn mysql_conditional_comments_are_emitted_and_scope_checked() {
        let dump = "/*!40014 SET FOREIGN_KEY_CHECKS=0 */;\nINSERT INTO t VALUES (1);\n";
        let stmts: Vec<SqlChunk> = SqlStatementStream::new(Cursor::new(dump), EngineKind::MySql)
            .map(|r| r.unwrap())
            .collect();
        assert_eq!(stmts.len(), 2, "conditional comment must not be dropped");
        assert!(stmts[0].sql.contains("FOREIGN_KEY_CHECKS=0"));
        assert!(
            check_statement_scope(EngineKind::MySql, "shop", "/*! USE other_db */").is_err(),
            "conditional USE other_db must be blocked"
        );
        assert!(
            check_statement_scope(EngineKind::MySql, "shop", "/*!40014 SET FOREIGN_KEY_CHECKS=0 */")
                .is_ok()
        );
    }

    #[test]
    fn mysql_delimiter_after_comments_and_utf8_lines_never_panic() {
        let dump = "-- Dumping routines\nDELIMITER ;;\nCREATE PROCEDURE p() BEGIN SELECT 1; END;;\nDELIMITER ;\n-- tiếng Việt có dấu\nSELECT 'tiếng Việt';\n";
        let stmts: Vec<SqlChunk> = SqlStatementStream::new(Cursor::new(dump), EngineKind::MySql)
            .map(|r| r.unwrap())
            .collect();
        assert_eq!(stmts.len(), 2, "got {stmts:?}");
        assert!(stmts[0].sql.contains("SELECT 1;"));
        assert!(stmts[1].sql.contains("tiếng Việt"));
    }

    #[test]
    fn postgres_escape_strings_do_not_split_on_escaped_quote() {
        let sql = "INSERT INTO t VALUES (E'it\\'s; still one', e'also\\'s;ok');\nSELECT 2;\n";
        let stmts: Vec<SqlChunk> = SqlStatementStream::new(Cursor::new(sql), EngineKind::Postgres)
            .map(|r| r.unwrap())
            .collect();
        assert_eq!(stmts.len(), 2, "got {stmts:?}");
        assert!(stmts[0].sql.contains("still one"));
    }

    #[test]
    fn scope_guard_catches_no_space_use_multiline_copy_and_nested_pg_comments() {
        assert!(check_statement_scope(EngineKind::MySql, "shop", "USE`other_db`").is_err());
        assert!(
            check_statement_scope(EngineKind::Postgres, "app", "COPY t (a)\nFROM\nstdin").is_err()
        );
        assert!(
            check_statement_scope(
                EngineKind::Postgres,
                "app",
                "/* outer /* inner */ still comment */ COPY t FROM stdin"
            )
            .is_err()
        );
    }

    #[test]
    fn clickhouse_backticks_and_mariadb_delimiters_split_cleanly() {
        let ch_sql = "SELECT `a;b`, 1 FROM `events`;\nSELECT 2;";
        let ch_stmts: Vec<SqlChunk> =
            SqlStatementStream::new(Cursor::new(ch_sql), EngineKind::ClickHouse)
                .map(|r| r.unwrap())
                .collect();
        assert_eq!(ch_stmts.len(), 2, "{ch_stmts:?}");
        assert_eq!(ch_stmts[0].sql, "SELECT `a;b`, 1 FROM `events`");
        assert_eq!(ch_stmts[1].sql, "SELECT 2");

        let maria_sql = "# maria comment\nDELIMITER $$\nCREATE PROCEDURE p() BEGIN SELECT 1; END$$\nDELIMITER ;\nSELECT 2;";
        let maria_stmts: Vec<SqlChunk> =
            SqlStatementStream::new(Cursor::new(maria_sql), EngineKind::MariaDb)
                .map(|r| r.unwrap())
                .collect();
        assert_eq!(maria_stmts.len(), 2, "{maria_stmts:?}");
    }
}
