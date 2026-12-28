//! Named parameters in Query editor text: `:name` placeholders, found outside string literals,
//! quoted identifiers, comments, dollar-quoted bodies and `::` casts, and bound by inlining
//! each value as an SQL literal before the text goes through the execution policy.

use crate::trf;
use std::ops::Range;

use manta_core::connection::EngineKind;
use manta_core::engine_spec::ClassifierKind;

/// One `:name` placeholder: its name and the byte range of `:name` in the text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Param {
    pub name: String,
    pub range: Range<usize>,
}

fn is_ident_start(c: char) -> bool {
    c.is_alphabetic() || c == '_'
}

fn is_ident(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Backslash escapes inside quoted strings (MySQL/MariaDB default `sql_mode`).
fn backslash_escapes(engine: EngineKind) -> bool {
    matches!(engine, EngineKind::MySql | EngineKind::MariaDb)
}

/// Every placeholder of `sql`, in text order.
pub fn find_params(engine: EngineKind, sql: &str) -> Vec<Param> {
    if engine.spec().classifier != ClassifierKind::Sql {
        return Vec::new();
    }
    let chars: Vec<(usize, char)> = sql.char_indices().collect();
    let at = |i: usize| chars.get(i).map(|&(_, c)| c);
    let offset = |i: usize| chars.get(i).map_or(sql.len(), |&(o, _)| o);
    let mut params = Vec::new();
    let mut i = 0;
    while let Some(c) = at(i) {
        match c {
            '\'' | '"' | '`' => {
                // PostgreSQL E'...' strings also take backslash escapes.
                let escapes = backslash_escapes(engine)
                    || (c == '\''
                        && engine == EngineKind::Postgres
                        && i > 0
                        && matches!(at(i - 1), Some('E' | 'e'))
                        && !(i > 1 && at(i - 2).is_some_and(is_ident)));
                i += 1;
                while let Some(d) = at(i) {
                    i += 1;
                    if escapes && d == '\\' && c != '`' {
                        i += 1;
                    } else if d == c {
                        // A doubled quote is an escaped quote.
                        if at(i) == Some(c) {
                            i += 1;
                        } else {
                            break;
                        }
                    }
                }
            }
            '-' if at(i + 1) == Some('-') => {
                while at(i).is_some_and(|d| d != '\n') {
                    i += 1;
                }
            }
            '#' if backslash_escapes(engine) => {
                while at(i).is_some_and(|d| d != '\n') {
                    i += 1;
                }
            }
            '/' if at(i + 1) == Some('*') => {
                i += 2;
                while at(i).is_some() && !(at(i) == Some('*') && at(i + 1) == Some('/')) {
                    i += 1;
                }
                i += 2;
            }
            '$' if matches!(engine, EngineKind::Postgres | EngineKind::DuckDb) => {
                // `$tag$ ... $tag$` (tag empty or an identifier); `$1` is a positional param.
                let mut j = i + 1;
                if at(j).is_some_and(is_ident_start) {
                    while at(j).is_some_and(is_ident) {
                        j += 1;
                    }
                }
                if at(j) != Some('$') {
                    i += 1;
                    continue;
                }
                let tag: String = chars[i..=j].iter().map(|&(_, c)| c).collect();
                let body = offset(j + 1);
                match sql[body..].find(&tag) {
                    Some(end) => {
                        let close = body + end + tag.len();
                        i = chars.partition_point(|&(o, _)| o < close);
                    }
                    None => break,
                }
            }
            ':' => {
                if at(i + 1) == Some(':') {
                    i += 2;
                    continue;
                }
                let after_word = i > 0 && at(i - 1).is_some_and(is_ident);
                if after_word || !at(i + 1).is_some_and(is_ident_start) {
                    i += 1;
                    continue;
                }
                let mut j = i + 1;
                while at(j).is_some_and(is_ident) {
                    j += 1;
                }
                let range = offset(i)..offset(j);
                params.push(Param {
                    name: sql[range.start + 1..range.end].to_string(),
                    range,
                });
                i = j;
            }
            _ => i += 1,
        }
    }
    params
}

/// Distinct placeholder names of `sql`, in order of first use.
pub fn param_names(engine: EngineKind, sql: &str) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for p in find_params(engine, sql) {
        if !names.contains(&p.name) {
            names.push(p.name);
        }
    }
    names
}

/// A plain decimal number without leading zeros (`42`, `-3.5`, `0.25`), inlined as is.
fn is_plain_number(value: &str) -> bool {
    let digits = value.strip_prefix('-').unwrap_or(value);
    let (int, frac) = match digits.split_once('.') {
        Some((int, frac)) => (int, Some(frac)),
        None => (digits, None),
    };
    let int_ok = !int.is_empty()
        && int.chars().all(|c| c.is_ascii_digit())
        && (int == "0" || !int.starts_with('0'));
    int_ok && frac.is_none_or(|f| !f.is_empty() && f.chars().all(|c| c.is_ascii_digit()))
}

/// The SQL literal for a typed value: a plain number as is, `NULL` (any case) as NULL,
/// anything else as a quoted string (quotes doubled; backslashes doubled on MySQL/MariaDB).
pub fn literal(engine: EngineKind, value: &str) -> String {
    let trimmed = value.trim();
    if is_plain_number(trimmed) {
        return trimmed.to_string();
    }
    if trimmed.eq_ignore_ascii_case("null") {
        return "NULL".into();
    }
    let mut escaped = value.replace('\'', "''");
    if backslash_escapes(engine) {
        escaped = escaped.replace('\\', "\\\\");
    }
    format!("'{escaped}'")
}

/// `sql` with every placeholder replaced by the literal of its value. Fails, naming the first
/// placeholder, when a value is missing or blank.
pub fn bind_params<'a>(
    engine: EngineKind,
    sql: &str,
    value: impl Fn(&str) -> Option<&'a str>,
) -> Result<String, String> {
    let mut out = String::with_capacity(sql.len());
    let mut last = 0;
    for p in find_params(engine, sql) {
        let v = value(&p.name)
            .filter(|v| !v.trim().is_empty())
            .ok_or_else(|| trf!("Set a value for :{name}", name = p.name))?;
        out.push_str(&sql[last..p.range.start]);
        out.push_str(&literal(engine, v));
        last = p.range.end;
    }
    out.push_str(&sql[last..]);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use EngineKind::{MySql, Postgres, Sqlite};

    fn names(engine: EngineKind, sql: &str) -> Vec<String> {
        param_names(engine, sql)
    }

    #[test]
    fn finds_named_params_in_order_without_duplicates() {
        assert_eq!(
            names(
                Sqlite,
                "select * from t where a = :a and b in (:b, :a) or c=:c_1"
            ),
            ["a", "b", "c_1"]
        );
        let p = &find_params(Sqlite, "x = :id")[0];
        assert_eq!((p.name.as_str(), p.range.clone()), ("id", 4..7));
        assert_eq!(names(Sqlite, "where tên = :tên"), ["tên"]);
    }

    #[test]
    fn skips_casts_slices_and_non_params() {
        assert!(
            names(
                Postgres,
                "select a::int, '1'::text, x[1:2], x[lo:hi] from t"
            )
            .is_empty()
        );
        assert!(names(MySql, "set @x := 1; select 1 : 2, :1").is_empty());
        assert!(names(Postgres, "select $1, $2").is_empty());
    }

    #[test]
    fn skips_strings_identifiers_and_comments() {
        let sql = "select ':a', \"col:b\", `x:c`, 'it''s :d' -- :e\n\
                   /* :f */ from t where x = :real";
        assert_eq!(names(Sqlite, sql), ["real"]);
        assert_eq!(names(MySql, "select 'a\\' :no', :yes # :no2\n"), ["yes"]);
        // Outside MySQL a backslash is an ordinary character in a string.
        assert_eq!(names(Sqlite, "select 'a\\', :yes"), ["yes"]);
        assert_eq!(names(Postgres, "select E'a\\' :no', :yes"), ["yes"]);
    }

    #[test]
    fn skips_dollar_quoted_bodies() {
        let sql = "do $$ select :no $$; create function f() as $fn$ :no2 $fn$; select :yes";
        assert_eq!(names(Postgres, sql), ["yes"]);
        // Unterminated: nothing after it is a parameter.
        assert!(names(Postgres, "select $$ :no").is_empty());
    }

    #[test]
    fn literals() {
        assert_eq!(literal(Sqlite, "42"), "42");
        assert_eq!(literal(Sqlite, " -3.5 "), "-3.5");
        assert_eq!(literal(Sqlite, "0.25"), "0.25");
        assert_eq!(literal(Sqlite, "007"), "'007'");
        assert_eq!(literal(Sqlite, "1."), "'1.'");
        assert_eq!(literal(Sqlite, "null"), "NULL");
        assert_eq!(literal(Sqlite, "O'Brien"), "'O''Brien'");
        assert_eq!(literal(Postgres, "a\\b"), "'a\\b'");
        assert_eq!(literal(MySql, "a\\' or 1=1 -- "), "'a\\\\'' or 1=1 -- '");
    }

    #[test]
    fn binds_every_occurrence() {
        let values = |n: &str| match n {
            "id" => Some("7"),
            "name" => Some("Ann"),
            _ => None,
        };
        assert_eq!(
            bind_params(
                Sqlite,
                "select :name, ':id' where id = :id or p = :id",
                values
            ),
            Ok("select 'Ann', ':id' where id = 7 or p = 7".into())
        );
        assert_eq!(
            bind_params(Sqlite, "select :id, :missing", values),
            Err("Set a value for :missing".into())
        );
        assert_eq!(
            bind_params(Sqlite, "select :blank", |_| Some("  ")),
            Err("Set a value for :blank".into())
        );
        assert_eq!(
            bind_params(Sqlite, "select 1", values),
            Ok("select 1".into())
        );
    }

    #[test]
    fn ignores_non_sql_engines_like_mongodb_json_colons() {
        assert!(
            find_params(
                EngineKind::MongoDb,
                r#"db.users.find({"active":true,"name":"alice"})"#
            )
            .is_empty()
        );
        assert!(find_params(EngineKind::Redis, "GET user:active").is_empty());
    }
}
