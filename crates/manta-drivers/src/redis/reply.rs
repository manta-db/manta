//! Turns Redis replies into result tables and cells, without passwords.

use ::redis::Value as Reply;
use manta_core::driver::{ColumnInfo, QueryResult, Value};
use manta_core::keyvalue::KvBytes;
use regex::bytes::Regex;

use super::connect::server_message;

const REDACTED: &str = "<redacted>";

/// The table for the reply to `args`, with at most `limit` rows.
pub(super) fn to_query_result(
    args: &[KvBytes],
    mut reply: Reply,
    elapsed_ms: u64,
    limit: Option<usize>,
) -> QueryResult {
    let word = |i: usize| args.get(i).map(|a| a.0.to_ascii_uppercase()).unwrap_or_default();
    let name = word(0);
    redact(&name, &word(1), &mut reply);

    let (columns, mut rows) = match (name.as_slice(), reply) {
        (b"HGETALL", Reply::Array(items)) if items.len().is_multiple_of(2) => {
            (vec![("field", "string"), ("value", "string")], pairs(items))
        }
        (name, Reply::Array(items)) if has_scores(name, args) && items.len().is_multiple_of(2) => {
            (vec![("member", "string"), ("score", "string")], pairs(items))
        }
        (b"XRANGE" | b"XREVRANGE", Reply::Array(items)) => (
            vec![("id", "string"), ("fields", "json")],
            items.into_iter().map(stream_entry).collect(),
        ),
        (b"INFO", Reply::BulkString(text)) => (
            vec![("section", "string"), ("name", "string"), ("value", "string")],
            info_rows(&text)
                .into_iter()
                .map(|row| row.map(Value::Text).to_vec())
                .collect(),
        ),
        (_, Reply::Array(items)) => (
            vec![("index", "integer"), ("value", "string")],
            items
                .into_iter()
                .enumerate()
                .map(|(i, item)| vec![Value::Int(i as i64), cell(item)])
                .collect(),
        ),
        (_, other) => (vec![("reply", "string")], vec![vec![cell(other)]]),
    };
    let truncated = limit.is_some_and(|l| rows.len() > l);
    rows.truncate(limit.unwrap_or(usize::MAX));
    QueryResult {
        columns: columns
            .into_iter()
            .map(|(name, data_type)| ColumnInfo {
                name: name.into(),
                data_type: data_type.into(),
                ..Default::default()
            })
            .collect(),
        rows,
        execution_time_ms: elapsed_ms,
        truncated,
        ..Default::default()
    }
}

/// Whether `args` ask for scores after each member. A key may be called `WITHSCORES` too, so only
/// the options after the keys count.
fn has_scores(name: &[u8], args: &[KvBytes]) -> bool {
    let options = match name {
        b"ZRANGE" | b"ZREVRANGE" | b"ZRANGEBYSCORE" | b"ZREVRANGEBYSCORE" | b"ZRANDMEMBER" => 2,
        b"ZDIFF" | b"ZINTER" | b"ZUNION" => {
            let keys = args.get(1).and_then(|n| n.as_utf8()?.parse::<usize>().ok());
            keys.unwrap_or(0).saturating_add(2)
        }
        _ => return false,
    };
    args.iter().skip(options).any(|a| a.0.eq_ignore_ascii_case(b"WITHSCORES"))
}

fn pairs(items: Vec<Reply>) -> Vec<Vec<Value>> {
    let mut cells = items.into_iter().map(cell);
    std::iter::from_fn(|| Some(vec![cells.next()?, cells.next()?])).collect()
}

fn stream_entry(entry: Reply) -> Vec<Value> {
    match entry {
        Reply::Array(parts) if parts.len() == 2 => {
            let mut parts = parts.into_iter();
            let id = parts.next().map_or(Value::Null, cell);
            let fields = match parts.next() {
                Some(Reply::Array(items)) => Value::Json(object(items)),
                other => other.map_or(Value::Null, cell),
            };
            vec![id, fields]
        }
        other => vec![Value::Null, cell(other)],
    }
}

/// The section, name and value of each line of an `INFO` reply.
pub(super) fn info_rows(text: &[u8]) -> Vec<[String; 3]> {
    let mut section = String::new();
    let mut rows = Vec::new();
    for line in String::from_utf8_lossy(text).lines() {
        if let Some(title) = line.strip_prefix('#') {
            section = title.trim().to_string();
        } else if let Some((name, value)) = line.split_once(':') {
            rows.push([section.clone(), name.into(), value.into()]);
        }
    }
    rows
}

/// Hides the passwords in a `CONFIG GET` reply and the password hashes in `ACL` replies.
fn redact(name: &[u8], subcommand: &[u8], reply: &mut Reply) {
    match (name, subcommand, reply) {
        (b"CONFIG", b"GET", Reply::Array(items)) => {
            for [name, value] in items.as_chunks_mut().0 {
                if matches!(name, Reply::BulkString(name) if is_secret(name)) {
                    *value = Reply::BulkString(REDACTED.into());
                }
            }
        }
        (b"ACL", b"LIST" | b"GETUSER", reply) => {
            // `LIST` writes `#<hash>` inside a line, `GETUSER` lists the hashes alone.
            let hash = Regex::new("[0-9a-fA-F]{64}").expect("valid regex");
            redact_hashes(&hash, reply);
        }
        _ => {}
    }
}

/// The server repeats an exact name in the letter case it was asked for.
fn is_secret(name: &[u8]) -> bool {
    let name = name.to_ascii_lowercase();
    matches!(name.as_slice(), b"requirepass" | b"masterauth" | b"primaryauth")
        || name.ends_with(b"-pass")
}

fn redact_hashes(hash: &Regex, reply: &mut Reply) {
    match reply {
        Reply::Array(items) => items.iter_mut().for_each(|item| redact_hashes(hash, item)),
        Reply::BulkString(text) => {
            *text = hash.replace_all(text, REDACTED.as_bytes()).into_owned();
        }
        _ => {}
    }
}

pub(super) fn cell(reply: Reply) -> Value {
    match reply {
        Reply::Nil => Value::Null,
        Reply::Int(i) => Value::Int(i),
        Reply::BulkString(b) => bytes_cell(b),
        Reply::SimpleString(s) => Value::Text(s),
        Reply::Okay => Value::Text("OK".into()),
        Reply::Array(items) => Value::Json(items.into_iter().map(json).collect()),
        Reply::ServerError(e) => Value::Text(server_message(e.code(), e.details())),
        // RESP2 has no other types.
        other => Value::Text(format!("{other:?}")),
    }
}

/// Text when `bytes` are valid UTF-8, otherwise the bytes.
pub(super) fn bytes_cell(bytes: Vec<u8>) -> Value {
    match String::from_utf8(bytes) {
        Ok(s) => Value::Text(s),
        Err(e) => Value::Bytes(e.into_bytes()),
    }
}

pub(super) fn json(reply: Reply) -> serde_json::Value {
    match cell(reply) {
        Value::Null => serde_json::Value::Null,
        Value::Int(n) => n.into(),
        Value::Json(j) => j,
        Value::Bytes(b) => KvBytes(b).display().into(),
        other => other.to_string().into(),
    }
}

/// Alternating names and values as an object. A stream entry may repeat a name, which an object
/// cannot hold, so that stays an array.
pub(super) fn object(items: Vec<Reply>) -> serde_json::Value {
    let flat: Vec<serde_json::Value> = items.into_iter().map(json).collect();
    let (pairs, _) = flat.as_chunks();
    let map: serde_json::Map<String, serde_json::Value> = pairs
        .iter()
        .map(|[name, value]| (name.as_str().unwrap_or_default().to_string(), value.clone()))
        .collect();
    if map.len() * 2 == flat.len() { map.into() } else { flat.into() }
}

#[cfg(test)]
mod tests {
    use manta_core::classifier::redis::parse_cli_args;

    use super::*;

    fn bulk(s: &str) -> Reply {
        Reply::BulkString(s.into())
    }

    fn bulks(items: &[&str]) -> Reply {
        Reply::Array(items.iter().map(|s| bulk(s)).collect())
    }

    /// The column names, and the cells of each row joined with `|`.
    fn table(command: &str, reply: Reply) -> (String, Vec<String>) {
        let result = to_query_result(&parse_cli_args(command).unwrap(), reply, 0, None);
        let names: Vec<&str> = result.columns.iter().map(|c| c.name.as_str()).collect();
        let line = |r: &Vec<Value>| r.iter().map(Value::to_string).collect::<Vec<_>>().join("|");
        (names.join("|"), result.rows.iter().map(line).collect())
    }

    #[test]
    fn scores_get_their_own_column() {
        for command in [
            "ZRANGE z 0 -1 WITHSCORES",
            "zrevrangebyscore z +inf -inf withscores LIMIT 0 2",
            "ZUNION 2 a WITHSCORES WITHSCORES",
        ] {
            let (columns, rows) = table(command, bulks(&["a", "1", "b", "2.5"]));
            assert_eq!(columns, "member|score", "{command}");
            assert_eq!(rows, ["a|1", "b|2.5"], "{command}");
        }
        for command in [
            "ZRANGE z 0 -1",
            "ZRANGE WITHSCORES 0 -1",
            "ZUNION 2 a WITHSCORES",
            "ZMSCORE z WITHSCORES a",
        ] {
            let (columns, rows) = table(command, bulks(&["a", "b"]));
            assert_eq!(columns, "index|value", "{command}");
            assert_eq!(rows, ["0|a", "1|b"], "{command}");
        }
    }

    #[test]
    fn stream_entries_have_an_id_and_fields() {
        let entry = |id: &str, fields: &[&str]| Reply::Array(vec![bulk(id), bulks(fields)]);
        let reply = Reply::Array(vec![
            entry("1-0", &["a", "x", "b", "y"]),
            entry("2-0", &["a", "x", "a", "y"]),
        ]);
        for command in ["XRANGE s - +", "xrevrange s + -"] {
            let (columns, rows) = table(command, reply.clone());
            assert_eq!(columns, "id|fields");
            assert_eq!(rows, [r#"1-0|{"a":"x","b":"y"}"#, r#"2-0|["a","x","a","y"]"#]);
        }
    }

    #[test]
    fn info_is_a_table_with_or_without_a_section() {
        let text = "# Server\r\nredis_version:8.0.1\r\nos:Linux: x\r\n\r\n# Keyspace\r\ndb0:keys=3,expires=1\r\n";
        for command in ["INFO", "info keyspace"] {
            let (columns, rows) = table(command, bulk(text));
            assert_eq!(columns, "section|name|value");
            assert_eq!(
                rows,
                ["Server|redis_version|8.0.1", "Server|os|Linux: x", "Keyspace|db0|keys=3,expires=1"]
            );
        }
    }

    #[test]
    fn plain_replies_keep_their_shape() {
        assert_eq!(table("SET a 1", Reply::Okay), ("reply".into(), vec!["OK".into()]));
        assert_eq!(table("INCR a", Reply::Int(2)), ("reply".into(), vec!["2".into()]));
        let hash = Reply::Array(vec![bulk("f"), Reply::BulkString(vec![0xff])]);
        let result = to_query_result(&parse_cli_args("HGETALL h").unwrap(), hash, 0, None);
        assert_eq!(result.columns[0].name, "field");
        assert_eq!(result.rows, [[Value::Text("f".into()), Value::Bytes(vec![0xff])]]);
        let nested = Reply::Array(vec![Reply::Array(vec![
            Reply::Int(1),
            Reply::Nil,
            Reply::BulkString(vec![0xff]),
        ])]);
        assert_eq!(table("EVAL x 0", nested).1, [r#"0|[1,null,"\"\\xff\""]"#]);
    }

    #[test]
    fn a_limit_cuts_the_table() {
        let args = parse_cli_args("KEYS *").unwrap();
        let result = to_query_result(&args, bulks(&["a", "b", "c"]), 0, Some(2));
        assert_eq!((result.rows.len(), result.truncated), (2, true));
        let result = to_query_result(&args, bulks(&["a", "b"]), 0, Some(2));
        assert_eq!((result.rows.len(), result.truncated), (2, false));
    }
}
