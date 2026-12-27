//! GPUI-free models of the key-value screen.

use std::collections::HashMap;

use manta_core::driver::{QueryResult, Value};
use manta_core::keyvalue::KvType;

pub mod action;
pub mod dialogs;
pub mod json_tree;
pub mod keys;
pub mod scan;
pub mod staged;
pub mod value;

/// The type as the user reads it.
pub fn type_name(kv_type: &KvType) -> &str {
    match kv_type {
        KvType::Json => "json",
        other => other.as_redis(),
    }
}

/// The `SCAN` pattern for what the user typed. Text without a glob matches anywhere in a name.
pub fn search_pattern(input: &str) -> String {
    if input.is_empty() {
        "*".into()
    } else if input.contains(['*', '?', '[']) {
        input.into()
    } else {
        format!("*{}*", input.replace('\\', r"\\"))
    }
}

/// A pattern that matches like `MATCH` on the server, byte by byte.
struct Glob(Vec<GlobPart>);

enum GlobPart {
    Star,
    /// One of the bytes that are set.
    OneOf(Box<[bool; 256]>),
}

impl Glob {
    fn new(pattern: &str) -> Self {
        let mut parts = Vec::new();
        let mut rest = pattern.as_bytes();
        while let Some((&first, after)) = rest.split_first() {
            rest = after;
            let mut set = Box::new([false; 256]);
            match first {
                b'*' => {
                    parts.push(GlobPart::Star);
                    continue;
                }
                b'?' => set.fill(true),
                b'[' => {
                    let negated = rest.first() == Some(&b'^');
                    rest = &rest[usize::from(negated)..];
                    loop {
                        rest = match *rest {
                            [b'\\', byte, ref after @ ..] => {
                                set[usize::from(byte)] = true;
                                after
                            }
                            [b']', ref after @ ..] => {
                                rest = after;
                                break;
                            }
                            [from, b'-', to, ref after @ ..] => {
                                set[usize::from(from.min(to))..=usize::from(from.max(to))]
                                    .fill(true);
                                after
                            }
                            [byte, ref after @ ..] => {
                                set[usize::from(byte)] = true;
                                after
                            }
                            [] => break,
                        };
                    }
                    set.iter_mut().for_each(|byte| *byte ^= negated);
                }
                b'\\' if !rest.is_empty() => {
                    set[usize::from(rest[0])] = true;
                    rest = &rest[1..];
                }
                byte => set[usize::from(byte)] = true,
            }
            parts.push(GlobPart::OneOf(set));
        }
        Self(parts)
    }

    fn matches(&self, text: &[u8]) -> bool {
        let (mut part, mut at) = (0, 0);
        // The part after the last star, and the first byte that this star does not cover.
        let mut star = None;
        loop {
            match (self.0.get(part), text.get(at)) {
                (Some(GlobPart::Star), _) => {
                    part += 1;
                    star = Some((part, at));
                }
                (Some(GlobPart::OneOf(set)), Some(&byte)) if set[usize::from(byte)] => {
                    part += 1;
                    at += 1;
                }
                (None, None) => return true,
                (_, None) => return false,
                (_, Some(_)) => {
                    let Some((after_star, end)) = star else {
                        return false;
                    };
                    (part, at) = (after_star, end + 1);
                    star = Some((after_star, at));
                }
            }
        }
    }
}

pub fn format_ttl(ttl_ms: Option<u64>) -> String {
    let Some(ms) = ttl_ms else {
        return "∞".into();
    };
    match ms / 1000 {
        0 => "<1s".into(),
        s @ 1..60 => format!("{s}s"),
        s @ 60..3_600 => format!("{}m", s / 60),
        s @ 3_600..86_400 => format!("{}h", s / 3_600),
        s => format!("{}d", s / 86_400),
    }
}

/// The choices of the type filter. `json`: the server may have RedisJSON.
pub fn type_filters(json: bool) -> impl Iterator<Item = (&'static str, KvType)> {
    [
        ("String", KvType::String),
        ("Hash", KvType::Hash),
        ("List", KvType::List),
        ("Set", KvType::Set),
        ("Sorted set", KvType::ZSet),
        ("Stream", KvType::Stream),
        ("JSON", KvType::Json),
    ]
    .into_iter()
    .filter(move |(_, kv_type)| json || *kv_type != KvType::Json)
}

/// The number of keys per database in the reply to `INFO keyspace`, which leaves out databases
/// without keys.
pub fn keyspace_counts(info: &QueryResult) -> HashMap<String, u64> {
    let count = |row: &Vec<Value>| {
        let [_, Value::Text(database), Value::Text(stats)] = row.as_slice() else {
            return None;
        };
        let keys = stats
            .split(',')
            .find_map(|stat| stat.strip_prefix("keys="))?;
        Some((database.clone(), keys.parse().ok()?))
    };
    info.rows.iter().filter_map(count).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_pattern_examples() {
        for (input, pattern) in [
            ("", "*"),
            ("user", "*user*"),
            ("user:*", "user:*"),
            ("user:?", "user:?"),
            ("user:[12]", "user:[12]"),
            (" a ", "* a *"),
            (r"a\b", r"*a\\b*"),
        ] {
            assert_eq!(search_pattern(input), pattern, "{input:?}");
        }
    }

    #[test]
    fn glob_matches_like_redis() {
        for (pattern, text, matches) in [
            ("*", "", true),
            ("*a*", "bab", true),
            ("*a*", "bbb", false),
            ("a*b*c", "a__b_b_c", true),
            ("a*b*c", "a__b_b_", false),
            ("**", "x", true),
            ("a?c", "abc", true),
            ("a?c", "ac", false),
            // One byte, not one character.
            ("?", "é", false),
            ("??", "é", true),
            ("abc", "abcd", false),
            ("ABC", "abc", false),
            ("[ab]c", "bc", true),
            ("[^ab]c", "bc", false),
            ("[^ab]c", "xc", true),
            ("[a-c]", "b", true),
            ("[c-a]", "b", true),
            ("[a-c]", "d", false),
            (r"[\]]", "]", true),
            (r"[a\-c]", "b", false),
            ("[]", "a", false),
            ("[ab", "b", true),
            (r"a\*", "a*", true),
            (r"a\*", "ab", false),
            (r"a\", r"a\", true),
            (r"*a\\b*", r"xa\bx", true),
            ("*\n*", "a\nb", true),
        ] {
            assert_eq!(
                Glob::new(pattern).matches(text.as_bytes()),
                matches,
                "{pattern:?} {text:?}"
            );
        }
        // Must not try every way to split the text between the stars.
        let text = "a".repeat(100_000);
        assert!(!Glob::new("*a*a*a*a*a*a*a*b").matches(text.as_bytes()));
    }

    #[test]
    fn keyspace_counts_reads_the_info_table() {
        let row = |section: &str, name: &str, value: &str| {
            [section, name, value]
                .map(|s| Value::Text(s.into()))
                .to_vec()
        };
        let table = |rows| QueryResult {
            rows,
            ..Default::default()
        };
        let counts = keyspace_counts(&table(vec![
            row(
                "Keyspace",
                "db0",
                "keys=1003421,expires=1212,avg_ttl=4280157,subexpiry=0",
            ),
            row("Keyspace", "db12", "keys=2,expires=0,avg_ttl=0"),
            // Not a count: ignored.
            row("Keyspace", "db3", "expires=0"),
            row("Keyspace", "db4", "keys=many"),
        ]));
        assert_eq!(
            counts,
            HashMap::from([("db0".into(), 1_003_421), ("db12".into(), 2)])
        );
        assert!(keyspace_counts(&table(Vec::new())).is_empty());
    }

    #[test]
    fn type_filters_leave_out_json_without_the_module() {
        let labels = |json| {
            type_filters(json)
                .map(|(label, _)| label)
                .collect::<Vec<_>>()
        };
        let mut all = vec![
            "String",
            "Hash",
            "List",
            "Set",
            "Sorted set",
            "Stream",
            "JSON",
        ];
        assert_eq!(labels(true), all);
        all.pop();
        assert_eq!(labels(false), all);
    }

    #[test]
    fn format_ttl_examples() {
        for (ttl_ms, text) in [
            (None, "∞"),
            (Some(0), "<1s"),
            (Some(999), "<1s"),
            (Some(1_999), "1s"),
            (Some(59_000), "59s"),
            (Some(60_000), "1m"),
            (Some(3_540_000), "59m"),
            (Some(3_600_000), "1h"),
            (Some(86_399_999), "23h"),
            (Some(172_800_000), "2d"),
        ] {
            assert_eq!(format_ttl(ttl_ms), text, "{ttl_ms:?}");
        }
    }
}
