//! MongoDB shell-style MQL classification matching `manta-drivers::mongodb::parse_mql_command`.

use serde_json::Value as JsonValue;

use super::{Classification, StatementKind};

const READ_ONLY_RUN_COMMANDS: &[&str] = &[
    "ping",
    "hello",
    "isMaster",
    "ismaster",
    "serverStatus",
    "dbStats",
    "collStats",
    "listCollections",
    "listDatabases",
    "buildInfo",
    "explain",
    "connectionStatus",
];

/// Classifies a MongoDB shell-style MQL command (`db.<collection>.<op>(...)`,
/// `db.getCollection(...).<op>(...)`, `db.runCommand({...})`, or `use <db>`).
pub fn classify_mongo(input: &str) -> Classification {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Classification {
            kind: StatementKind::Unknown,
            statement_count: 0,
            reason: "empty MongoDB input".into(),
        };
    }

    let first_word = trimmed.split_whitespace().next().unwrap_or("");
    if first_word.eq_ignore_ascii_case("use") {
        return Classification {
            kind: StatementKind::SessionSwitch,
            statement_count: 1,
            reason: "USE switches MongoDB database context".into(),
        };
    }

    let body = trimmed.trim_end_matches(';').trim();
    let Some(rest) = body.strip_prefix("db.") else {
        return Classification {
            kind: StatementKind::Unknown,
            statement_count: 0,
            reason: "MongoDB command must start with `db.<collection>.<op>(...)` or `db.runCommand(...)`".into(),
        };
    };

    let Some((open, close)) = find_outer_call_parens(rest) else {
        return Classification {
            kind: StatementKind::Unknown,
            statement_count: 0,
            reason: "invalid or multi-statement MongoDB MQL call".into(),
        };
    };

    // Reject any trailing content after the matching closing `)` (prevents `; db.b.drop()` smuggling).
    if !rest[close + 1..].trim().is_empty() {
        return Classification {
            kind: StatementKind::Unknown,
            statement_count: 0,
            reason: "multiple or trailing statements in MongoDB MQL input".into(),
        };
    }

    let target = rest[..open].trim();
    let args_raw = rest[open + 1..close].trim();
    let Ok(args) = split_top_level_args(args_raw) else {
        return Classification {
            kind: StatementKind::Unknown,
            statement_count: 0,
            reason: "unbalanced delimiters in MongoDB MQL arguments".into(),
        };
    };

    if target == "runCommand" {
        return classify_run_command(args.first().map(String::as_str).unwrap_or("{}"));
    }

    let Some((collection, op)) = parse_collection_and_op(target) else {
        return Classification {
            kind: StatementKind::Unknown,
            statement_count: 0,
            reason: format!("expected `db.<collection>.<op>(...)`, got `db.{target}`"),
        };
    };
    if collection.is_empty() {
        return Classification {
            kind: StatementKind::Unknown,
            statement_count: 0,
            reason: "MongoDB collection name cannot be empty".into(),
        };
    }

    match op {
        "find" | "findOne" | "count" | "countDocuments" | "estimatedDocumentCount" => {
            if let Some(first) = args.first().filter(|a| !a.is_empty())
                && !is_json_object(first)
            {
                return Classification {
                    kind: StatementKind::Unknown,
                    statement_count: 0,
                    reason: format!("MongoDB `{op}` filter must be a valid JSON object"),
                };
            }
            if let Some(second) = args.get(1).filter(|a| !a.is_empty())
                && !is_json_object(second)
            {
                return Classification {
                    kind: StatementKind::Unknown,
                    statement_count: 0,
                    reason: format!("MongoDB `{op}` projection must be a valid JSON object"),
                };
            }
            Classification {
                kind: StatementKind::Read,
                statement_count: 1,
                reason: format!("read-only MongoDB `{op}` query"),
            }
        }
        "distinct" => {
            if args.first().is_none_or(|a| a.trim().is_empty()) {
                return Classification {
                    kind: StatementKind::Unknown,
                    statement_count: 0,
                    reason: "MongoDB `distinct` requires a field name".into(),
                };
            }
            if let Some(second) = args.get(1).filter(|a| !a.is_empty())
                && !is_json_object(second)
            {
                return Classification {
                    kind: StatementKind::Unknown,
                    statement_count: 0,
                    reason: "MongoDB `distinct` filter must be a valid JSON object".into(),
                };
            }
            Classification {
                kind: StatementKind::Read,
                statement_count: 1,
                reason: "read-only MongoDB `distinct` query".into(),
            }
        }
        "aggregate" => classify_aggregate(args.first().map(String::as_str).unwrap_or("[]")),
        "insertOne" | "insertMany" | "insert" | "updateOne" | "updateMany" | "update"
        | "replaceOne" | "deleteOne" | "deleteMany" | "remove" | "findOneAndUpdate"
        | "findOneAndReplace" | "findOneAndDelete" | "bulkWrite" => Classification {
            kind: StatementKind::Write,
            statement_count: 1,
            reason: format!("MongoDB `{op}` mutates collection documents"),
        },
        "createIndex" | "createIndexes" | "dropIndex" | "dropIndexes" | "drop"
        | "renameCollection" | "createCollection" => Classification {
            kind: StatementKind::Ddl,
            statement_count: 1,
            reason: format!("MongoDB `{op}` modifies collection schema or indexes"),
        },
        other => Classification {
            kind: StatementKind::Unknown,
            statement_count: 0,
            reason: format!("unrecognized MongoDB operation `{other}`"),
        },
    }
}

fn classify_aggregate(raw: &str) -> Classification {
    let Ok(JsonValue::Array(stages)) = serde_json::from_str::<JsonValue>(raw) else {
        return Classification {
            kind: StatementKind::Unknown,
            statement_count: 0,
            reason: "MongoDB `aggregate` pipeline must be a valid JSON array".into(),
        };
    };
    for stage in &stages {
        let Some(obj) = stage.as_object() else {
            return Classification {
                kind: StatementKind::Unknown,
                statement_count: 0,
                reason: "MongoDB `aggregate` stage must be a JSON object".into(),
            };
        };
        if obj.contains_key("$out") || obj.contains_key("$merge") {
            return Classification {
                kind: StatementKind::Write,
                statement_count: 1,
                reason: "MongoDB `aggregate` pipeline writes via `$out` or `$merge`".into(),
            };
        }
    }
    Classification {
        kind: StatementKind::Read,
        statement_count: 1,
        reason: "read-only MongoDB `aggregate` pipeline".into(),
    }
}

fn classify_run_command(raw: &str) -> Classification {
    let Ok(JsonValue::Object(map)) = serde_json::from_str::<JsonValue>(raw) else {
        return Classification {
            kind: StatementKind::Unknown,
            statement_count: 0,
            reason: "MongoDB `runCommand` expects a valid JSON object".into(),
        };
    };
    let Some(cmd_name) = map.keys().next() else {
        return Classification {
            kind: StatementKind::Unknown,
            statement_count: 0,
            reason: "empty MongoDB `runCommand` document".into(),
        };
    };
    if READ_ONLY_RUN_COMMANDS.contains(&cmd_name.as_str()) {
        Classification {
            kind: StatementKind::Read,
            statement_count: 1,
            reason: format!("read-only MongoDB `runCommand` (`{cmd_name}`)"),
        }
    } else {
        Classification {
            kind: StatementKind::Write,
            statement_count: 1,
            reason: format!("MongoDB `runCommand` (`{cmd_name}`) may mutate database state"),
        }
    }
}

fn is_json_object(raw: &str) -> bool {
    matches!(serde_json::from_str::<JsonValue>(raw), Ok(JsonValue::Object(_)))
}

fn parse_collection_and_op(target: &str) -> Option<(String, &str)> {
    if let Some(after_get) = target.strip_prefix("getCollection(") {
        let close_col = after_get.find(").")?;
        let col = after_get[..close_col]
            .trim()
            .trim_matches('"')
            .trim_matches('\'')
            .to_string();
        let op = after_get[close_col + 2..].trim();
        Some((col, op))
    } else {
        let dot = target.rfind('.')?;
        Some((target[..dot].trim().to_string(), target[dot + 1..].trim()))
    }
}

/// Finds the opening `(` of the operation call (skipping `getCollection(...)`) and its matching `)`.
fn find_outer_call_parens(s: &str) -> Option<(usize, usize)> {
    let search_start = if let Some(after_get) = s.strip_prefix("getCollection(") {
        let close_col = after_get.find(").")?;
        "getCollection(".len() + close_col + 2
    } else {
        0
    };
    let open = s[search_start..].find('(')? + search_start;
    let mut depth = 0usize;
    let mut in_str: Option<char> = None;
    let mut escaped = false;
    for (idx, ch) in s[open..].char_indices() {
        if let Some(q) = in_str {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == q {
                in_str = None;
            }
            continue;
        }
        match ch {
            '"' | '\'' => in_str = Some(ch),
            '(' => depth += 1,
            ')' => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    return Some((open, open + idx));
                }
            }
            _ => {}
        }
    }
    None
}

fn split_top_level_args(raw: &str) -> Result<Vec<String>, ()> {
    if raw.trim().is_empty() {
        return Ok(Vec::new());
    }
    let mut args = Vec::new();
    let mut cur = String::new();
    let mut depth_brace = 0usize;
    let mut depth_bracket = 0usize;
    let mut depth_paren = 0usize;
    let mut in_str: Option<char> = None;
    let mut escaped = false;

    for ch in raw.chars() {
        if let Some(q) = in_str {
            cur.push(ch);
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == q {
                in_str = None;
            }
            continue;
        }
        match ch {
            '"' | '\'' => {
                in_str = Some(ch);
                cur.push(ch);
            }
            '{' => {
                depth_brace += 1;
                cur.push(ch);
            }
            '}' => {
                depth_brace = depth_brace.checked_sub(1).ok_or(())?;
                cur.push(ch);
            }
            '[' => {
                depth_bracket += 1;
                cur.push(ch);
            }
            ']' => {
                depth_bracket = depth_bracket.checked_sub(1).ok_or(())?;
                cur.push(ch);
            }
            '(' => {
                depth_paren += 1;
                cur.push(ch);
            }
            ')' => {
                depth_paren = depth_paren.checked_sub(1).ok_or(())?;
                cur.push(ch);
            }
            ',' if depth_brace == 0 && depth_bracket == 0 && depth_paren == 0 => {
                args.push(cur.trim().to_string());
                cur.clear();
            }
            _ => cur.push(ch),
        }
    }
    if in_str.is_some() || depth_brace != 0 || depth_bracket != 0 || depth_paren != 0 {
        return Err(());
    }
    if !cur.trim().is_empty() {
        args.push(cur.trim().to_string());
    }
    Ok(args)
}
