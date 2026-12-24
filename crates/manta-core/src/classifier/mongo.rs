//! MongoDB shell-style MQL parser and security classifier shared with `manta-drivers::mongodb`.

use std::collections::HashSet;

use serde_json::Value as JsonValue;

use super::mql_relax::{normalize_relaxed_mql_json, skip_ws_and_comments};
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
    "usersInfo",
    "rolesInfo",
    "validate",
    "listIndexes",
];

const READ_ONLY_ADMIN_COMMANDS: &[&str] = &[
    "ping",
    "hello",
    "isMaster",
    "ismaster",
    "serverStatus",
    "buildInfo",
    "hostInfo",
    "listDatabases",
    "currentOp",
    "connectionStatus",
    "usersInfo",
    "rolesInfo",
];

const ALLOWED_CURSOR_CHAINS: &[&str] = &[
    "sort",
    "skip",
    "limit",
    "projection",
    "maxTimeMS",
    "explain",
];

/// Target of a top-level `db.<target>(...)` MQL call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MqlTarget<'a> {
    /// `db.runCommand(...)`
    RunCommand,
    /// `db.adminCommand(...)`
    AdminCommand,
    /// `db.createCollection(...)`
    CreateCollection,
    /// `db.<collection>.<op>(...)` or `db.getCollection("<collection>").<op>(...)`
    Collection { collection: String, op: &'a str },
}

/// A chained cursor/modifier call such as `.sort({ a: 1 })` or `.limit(50)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MqlChainCall<'a> {
    pub method: &'a str,
    pub args_raw: &'a str,
    pub args: Vec<String>,
}

/// Parsed single MQL call with optional chained cursor methods.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedMqlCall<'a> {
    pub target: MqlTarget<'a>,
    pub args_raw: &'a str,
    pub args: Vec<String>,
    pub chains: Vec<MqlChainCall<'a>>,
}

/// Parses a single MongoDB shell-style call `db.<target>(<args>)[.<chain>(<args>)]*`.
///
/// Rejects trailing statements, multiple statements, unterminated strings/comments,
/// and any unrecognized cursor chain methods so both the classifier and the MongoDB driver
/// share identical parsing semantics.
pub fn parse_mql_call_and_chains(input: &str) -> Result<ParsedMqlCall<'_>, String> {
    let start = skip_ws_and_comments(input, 0)?;
    let s = &input[start..];
    if s.is_empty() {
        return Err("empty MongoDB input".into());
    }

    let Some(rest) = s.strip_prefix("db.") else {
        return Err(
            "MongoDB command must start with `db.<collection>.<op>(...)`, `db.runCommand(...)`, `db.adminCommand(...)`, or `db.createCollection(...)`"
                .into(),
        );
    };

    let (target, open) = parse_target_and_open_paren(rest)?;
    let close = find_matching_paren(rest, open)?;

    let args_raw = rest[open + 1..close].trim();
    let args = split_top_level_args(args_raw)?;

    let mut chains = Vec::new();
    let mut pos = close + 1;
    let bytes = rest.as_bytes();

    loop {
        pos = skip_ws_and_comments(rest, pos)?;
        if pos >= rest.len() {
            break;
        }
        if bytes[pos] == b';' {
            pos = skip_ws_and_comments(rest, pos + 1)?;
            if pos >= rest.len() {
                break;
            }
            return Err("multiple or trailing statements in MongoDB MQL input".into());
        }
        if bytes[pos] == b'.' {
            pos = skip_ws_and_comments(rest, pos + 1)?;
            let method_start = pos;
            while pos < rest.len() && is_ident_char(bytes[pos]) {
                pos += 1;
            }
            let method = &rest[method_start..pos];
            if method.is_empty() {
                return Err("expected cursor chain method name after `.`".into());
            }
            if !ALLOWED_CURSOR_CHAINS.contains(&method) {
                return Err(format!(
                    "unrecognized MongoDB cursor chain method `{method}`"
                ));
            }
            pos = skip_ws_and_comments(rest, pos)?;
            if pos >= rest.len() || bytes[pos] != b'(' {
                return Err(format!("expected `(` after `.{method}`"));
            }
            let chain_close = find_matching_paren(rest, pos)?;
            let chain_args_raw = rest[pos + 1..chain_close].trim();
            let chain_args = split_top_level_args(chain_args_raw)?;
            chains.push(MqlChainCall {
                method,
                args_raw: chain_args_raw,
                args: chain_args,
            });
            pos = chain_close + 1;
            continue;
        }
        return Err("multiple or trailing statements in MongoDB MQL input".into());
    }

    Ok(ParsedMqlCall {
        target,
        args_raw,
        args,
        chains,
    })
}

/// Classifies a MongoDB shell-style MQL command (`db.<collection>.<op>(...)[.<chain>(...)]*`,
/// `db.getCollection(...).<op>(...)`, `db.runCommand({...})`, `db.adminCommand({...})`,
/// `db.createCollection(...)`, or `use <db>`).
pub fn classify_mongo(input: &str) -> Classification {
    let start = match skip_ws_and_comments(input, 0) {
        Ok(pos) => pos,
        Err(reason) => {
            return Classification {
                kind: StatementKind::Unknown,
                statement_count: 0,
                reason,
            };
        }
    };

    let trimmed = &input[start..];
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

    let parsed = match parse_mql_call_and_chains(trimmed) {
        Ok(parsed) => parsed,
        Err(reason) => {
            return Classification {
                kind: StatementKind::Unknown,
                statement_count: 0,
                reason,
            };
        }
    };

    match parsed.target {
        MqlTarget::RunCommand => {
            if !parsed.chains.is_empty() {
                return Classification {
                    kind: StatementKind::Unknown,
                    statement_count: 0,
                    reason: "cursor chains are not supported on `db.runCommand`".into(),
                };
            }
            if parsed.args.len() != 1 {
                return Classification {
                    kind: StatementKind::Unknown,
                    statement_count: 0,
                    reason: "MongoDB `runCommand` expects a single command object argument".into(),
                };
            }
            classify_run_command(&parsed.args[0], false)
        }
        MqlTarget::AdminCommand => {
            if !parsed.chains.is_empty() {
                return Classification {
                    kind: StatementKind::Unknown,
                    statement_count: 0,
                    reason: "cursor chains are not supported on `db.adminCommand`".into(),
                };
            }
            if parsed.args.len() != 1 {
                return Classification {
                    kind: StatementKind::Unknown,
                    statement_count: 0,
                    reason: "MongoDB `adminCommand` expects a single command object argument".into(),
                };
            }
            classify_run_command(&parsed.args[0], true)
        }
        MqlTarget::CreateCollection => {
            if !parsed.chains.is_empty() {
                return Classification {
                    kind: StatementKind::Unknown,
                    statement_count: 0,
                    reason: "cursor chains are not supported on `db.createCollection`".into(),
                };
            }
            Classification {
                kind: StatementKind::Ddl,
                statement_count: 1,
                reason: "MongoDB `createCollection` creates a collection".into(),
            }
        }
        MqlTarget::Collection { op, .. } => {
            classify_collection_op(op, &parsed.args, &parsed.chains)
        }
    }
}

fn classify_collection_op(
    op: &str,
    args: &[String],
    chains: &[MqlChainCall<'_>],
) -> Classification {
    match op {
        "find" | "findOne" | "count" | "countDocuments" | "estimatedDocumentCount" => {
            let allows_chains = matches!(op, "find" | "count" | "countDocuments");
            if !chains.is_empty() && !allows_chains {
                return Classification {
                    kind: StatementKind::Unknown,
                    statement_count: 0,
                    reason: format!("cursor chains are not supported on MongoDB `{op}`"),
                };
            }
            let max_args = match op {
                "find" | "findOne" => 3,
                "count" | "countDocuments" => 2,
                "estimatedDocumentCount" => 1,
                _ => unreachable!(),
            };
            if args.len() > max_args {
                return Classification {
                    kind: StatementKind::Unknown,
                    statement_count: 0,
                    reason: format!("too many arguments for MongoDB `{op}`"),
                };
            }
            for (idx, arg) in args.iter().enumerate() {
                if !arg.is_empty() && !is_relaxed_json_object(arg) {
                    let label = match idx {
                        0 => "filter",
                        1 => "projection",
                        _ => "options",
                    };
                    return Classification {
                        kind: StatementKind::Unknown,
                        statement_count: 0,
                        reason: format!("MongoDB `{op}` {label} must be a valid JSON object"),
                    };
                }
            }
            if let Err(reason) = validate_read_chains(chains) {
                return Classification {
                    kind: StatementKind::Unknown,
                    statement_count: 0,
                    reason,
                };
            }
            Classification {
                kind: StatementKind::Read,
                statement_count: 1,
                reason: format!("read-only MongoDB `{op}` query"),
            }
        }
        "distinct" => {
            if !chains.is_empty() {
                return Classification {
                    kind: StatementKind::Unknown,
                    statement_count: 0,
                    reason: "cursor chains are not supported on MongoDB `distinct`".into(),
                };
            }
            if args.is_empty() || args.len() > 3 || !is_non_empty_relaxed_json_string(&args[0]) {
                return Classification {
                    kind: StatementKind::Unknown,
                    statement_count: 0,
                    reason: "MongoDB `distinct` requires a non-empty quoted field name and optional filter/options"
                        .into(),
                };
            }
            for arg in args.iter().skip(1) {
                if !arg.is_empty() && !is_relaxed_json_object(arg) {
                    return Classification {
                        kind: StatementKind::Unknown,
                        statement_count: 0,
                        reason: "MongoDB `distinct` filter/options must be valid JSON objects"
                            .into(),
                    };
                }
            }
            Classification {
                kind: StatementKind::Read,
                statement_count: 1,
                reason: "read-only MongoDB `distinct` query".into(),
            }
        }
        "aggregate" => {
            if args.len() > 2 {
                return Classification {
                    kind: StatementKind::Unknown,
                    statement_count: 0,
                    reason: "too many arguments for MongoDB `aggregate`".into(),
                };
            }
            if let Some(opts) = args.get(1).filter(|a| !a.is_empty())
                && !is_relaxed_json_object(opts)
            {
                return Classification {
                    kind: StatementKind::Unknown,
                    statement_count: 0,
                    reason: "MongoDB `aggregate` options must be a valid JSON object".into(),
                };
            }
            let base = classify_aggregate(args.first().map(String::as_str).unwrap_or("[]"));
            if let Err(reason) = validate_read_chains(chains) {
                return Classification {
                    kind: StatementKind::Unknown,
                    statement_count: 0,
                    reason,
                };
            }
            // Write pipelines (`$out` / `$merge`) remain Write even when chained with `.explain(...)`.
            base
        }
        "getIndexes" | "listIndexes" | "stats" => {
            if !chains.is_empty() {
                return Classification {
                    kind: StatementKind::Unknown,
                    statement_count: 0,
                    reason: format!("cursor chains are not supported on MongoDB `{op}`"),
                };
            }
            if !args.is_empty() {
                return Classification {
                    kind: StatementKind::Unknown,
                    statement_count: 0,
                    reason: format!("MongoDB `{op}` does not accept arguments"),
                };
            }
            Classification {
                kind: StatementKind::Read,
                statement_count: 1,
                reason: format!("read-only MongoDB `{op}` metadata query"),
            }
        }
        "validate" => {
            if !chains.is_empty() {
                return Classification {
                    kind: StatementKind::Unknown,
                    statement_count: 0,
                    reason: "cursor chains are not supported on MongoDB `validate`".into(),
                };
            }
            if args.len() > 1 {
                return Classification {
                    kind: StatementKind::Unknown,
                    statement_count: 0,
                    reason: "too many arguments for MongoDB `validate`".into(),
                };
            }
            if let Some(arg) = args.first().filter(|a| !a.is_empty()) {
                let Ok(norm) = normalize_relaxed_mql_json(arg) else {
                    return Classification {
                        kind: StatementKind::Unknown,
                        statement_count: 0,
                        reason: "invalid relaxed JSON in MongoDB `validate` options".into(),
                    };
                };
                let Ok(JsonValue::Object(map)) = serde_json::from_str::<JsonValue>(&norm) else {
                    return Classification {
                        kind: StatementKind::Unknown,
                        statement_count: 0,
                        reason: "MongoDB `validate` options must be a valid JSON object".into(),
                    };
                };
                if let Err(reason) = top_level_object_keys(&norm) {
                    return Classification {
                        kind: StatementKind::Unknown,
                        statement_count: 0,
                        reason: format!("{reason} in MongoDB `validate` options"),
                    };
                }
                if map
                    .get("repair")
                    .is_some_and(|v| !matches!(v, JsonValue::Bool(false)))
                {
                    return Classification {
                        kind: StatementKind::Write,
                        statement_count: 1,
                        reason: "MongoDB `validate` with `repair` mutates collection data".into(),
                    };
                }
            }
            Classification {
                kind: StatementKind::Read,
                statement_count: 1,
                reason: "read-only MongoDB `validate` query".into(),
            }
        }
        "insertOne" | "insertMany" | "insert" | "updateOne" | "updateMany" | "update"
        | "replaceOne" | "deleteOne" | "deleteMany" | "remove" | "findOneAndUpdate"
        | "findOneAndReplace" | "findOneAndDelete" | "bulkWrite" => {
            if !chains.is_empty() {
                return Classification {
                    kind: StatementKind::Unknown,
                    statement_count: 0,
                    reason: format!("cursor chains are not supported on MongoDB `{op}`"),
                };
            }
            Classification {
                kind: StatementKind::Write,
                statement_count: 1,
                reason: format!("MongoDB `{op}` mutates collection documents"),
            }
        }
        "createIndex" | "createIndexes" | "dropIndex" | "dropIndexes" | "drop"
        | "renameCollection" | "createCollection" => {
            if !chains.is_empty() {
                return Classification {
                    kind: StatementKind::Unknown,
                    statement_count: 0,
                    reason: format!("cursor chains are not supported on MongoDB `{op}`"),
                };
            }
            Classification {
                kind: StatementKind::Ddl,
                statement_count: 1,
                reason: format!("MongoDB `{op}` modifies collection schema or indexes"),
            }
        }
        other => Classification {
            kind: StatementKind::Unknown,
            statement_count: 0,
            reason: format!("unrecognized MongoDB operation `{other}`"),
        },
    }
}

fn validate_read_chains(chains: &[MqlChainCall<'_>]) -> Result<(), String> {
    for chain in chains {
        match chain.method {
            "sort" | "projection" => {
                if chain.args.len() != 1 || !is_relaxed_json_object(&chain.args[0]) {
                    return Err(format!(
                        "MongoDB `.{}` requires a single JSON object argument",
                        chain.method
                    ));
                }
            }
            "skip" | "limit" | "maxTimeMS" => {
                if chain.args.len() != 1 {
                    return Err(format!(
                        "MongoDB `.{}` requires a single non-negative integer argument",
                        chain.method
                    ));
                }
                let norm = normalize_relaxed_mql_json(&chain.args[0])?;
                let parsed: JsonValue = serde_json::from_str(&norm).map_err(|_| {
                    format!(
                        "MongoDB `.{}` requires a non-negative integer argument",
                        chain.method
                    )
                })?;
                if parsed.as_u64().is_none() {
                    return Err(format!(
                        "MongoDB `.{}` requires a non-negative integer argument",
                        chain.method
                    ));
                }
            }
            "explain" => {
                if chain.args.len() > 1 {
                    return Err("MongoDB `.explain()` accepts at most one verbosity argument".into());
                }
                if let Some(arg) = chain.args.first() {
                    let norm = normalize_relaxed_mql_json(arg)?;
                    let parsed: JsonValue = serde_json::from_str(&norm)
                        .map_err(|_| "invalid MongoDB `.explain(...)` verbosity argument".to_string())?;
                    let valid = match &parsed {
                        JsonValue::Bool(_) => true,
                        JsonValue::String(s) => matches!(
                            s.as_str(),
                            "queryPlanner" | "executionStats" | "allPlansExecution"
                        ),
                        _ => false,
                    };
                    if !valid {
                        return Err(
                            "MongoDB `.explain(...)` verbosity must be `queryPlanner`, `executionStats`, `allPlansExecution`, or boolean"
                                .into(),
                        );
                    }
                }
            }
            other => {
                return Err(format!(
                    "unrecognized MongoDB cursor chain method `{other}`"
                ));
            }
        }
    }
    Ok(())
}

fn classify_aggregate(raw: &str) -> Classification {
    let Ok(norm) = normalize_relaxed_mql_json(raw) else {
        return Classification {
            kind: StatementKind::Unknown,
            statement_count: 0,
            reason: "invalid relaxed JSON in MongoDB `aggregate` pipeline".into(),
        };
    };
    let Ok(JsonValue::Array(stages)) = serde_json::from_str::<JsonValue>(&norm) else {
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

fn classify_run_command(raw: &str, is_admin: bool) -> Classification {
    let label = if is_admin {
        "adminCommand"
    } else {
        "runCommand"
    };
    let Ok(norm) = normalize_relaxed_mql_json(raw) else {
        return Classification {
            kind: StatementKind::Unknown,
            statement_count: 0,
            reason: format!("invalid relaxed JSON in MongoDB `{label}`"),
        };
    };
    let Ok(JsonValue::Object(map)) = serde_json::from_str::<JsonValue>(&norm) else {
        return Classification {
            kind: StatementKind::Unknown,
            statement_count: 0,
            reason: format!("MongoDB `{label}` expects a valid JSON object"),
        };
    };
    // MongoDB dispatches on the FIRST key in document order, not alphabetical order.
    // Also reject duplicate top-level keys so document-order scanning and `serde_json::Map`
    // (which keeps the last value for duplicate keys) can never desynchronize.
    let keys = match top_level_object_keys(&norm) {
        Ok(keys) => keys,
        Err(reason) => {
            return Classification {
                kind: StatementKind::Unknown,
                statement_count: 0,
                reason: format!("{reason} in MongoDB `{label}`"),
            };
        }
    };
    let Some((cmd_name, after_key_pos)) = keys.first() else {
        return Classification {
            kind: StatementKind::Unknown,
            statement_count: 0,
            reason: format!("empty MongoDB `{label}` document"),
        };
    };

    let allowlist = if is_admin {
        READ_ONLY_ADMIN_COMMANDS
    } else {
        READ_ONLY_RUN_COMMANDS
    };

    if !is_admin && cmd_name == "explain" {
        return classify_explain_run_command(&norm, *after_key_pos, &map);
    }

    if !is_admin
        && cmd_name == "validate"
        && map
            .get("repair")
            .is_some_and(|v| !matches!(v, JsonValue::Bool(false)))
    {
        return Classification {
            kind: StatementKind::Write,
            statement_count: 1,
            reason: "MongoDB `validate` with `repair` mutates collection data".into(),
        };
    }

    if allowlist.contains(&cmd_name.as_str()) {
        Classification {
            kind: StatementKind::Read,
            statement_count: 1,
            reason: format!("read-only MongoDB `{label}` (`{cmd_name}`)"),
        }
    } else {
        Classification {
            kind: StatementKind::Write,
            statement_count: 1,
            reason: format!("MongoDB `{label}` (`{cmd_name}`) may mutate database state"),
        }
    }
}

/// Inspects `db.runCommand({ explain: <innerCmd>, ... })` so explaining a write command
/// or a `$out`/`$merge` aggregation never classifies as `Read`.
fn classify_explain_run_command(
    normalized_json: &str,
    after_key_pos: usize,
    outer_map: &serde_json::Map<String, JsonValue>,
) -> Classification {
    let Some(JsonValue::Object(inner_map)) = outer_map.get("explain") else {
        return Classification {
            kind: StatementKind::Write,
            statement_count: 1,
            reason: "MongoDB `explain` command must wrap a read-only command object".into(),
        };
    };

    // Locate the `{` of the `"explain"` value in `normalized_json` to read its keys in order
    // and reject any duplicate inner keys.
    let rest = normalized_json[after_key_pos..].trim_start();
    let Some(after_colon) = rest.strip_prefix(':') else {
        return Classification {
            kind: StatementKind::Write,
            statement_count: 1,
            reason: "MongoDB `explain` command could not be inspected".into(),
        };
    };
    let inner_keys = match top_level_object_keys(after_colon) {
        Ok(keys) => keys,
        Err(reason) => {
            return Classification {
                kind: StatementKind::Unknown,
                statement_count: 0,
                reason: format!("{reason} in MongoDB `explain` inner command"),
            };
        }
    };
    let Some((inner_cmd, _)) = inner_keys.first() else {
        return Classification {
            kind: StatementKind::Write,
            statement_count: 1,
            reason: "empty inner command in MongoDB `explain`".into(),
        };
    };

    match inner_cmd.as_str() {
        "find" | "count" | "distinct" => Classification {
            kind: StatementKind::Read,
            statement_count: 1,
            reason: format!("read-only MongoDB `explain` of `{inner_cmd}`"),
        },
        "aggregate" => {
            if let Some(JsonValue::Array(stages)) = inner_map.get("pipeline") {
                for stage in stages {
                    if let Some(obj) = stage.as_object()
                        && (obj.contains_key("$out") || obj.contains_key("$merge"))
                    {
                        return Classification {
                            kind: StatementKind::Write,
                            statement_count: 1,
                            reason: "MongoDB `explain` of write `aggregate` pipeline (`$out`/`$merge`)"
                                .into(),
                        };
                    }
                }
                Classification {
                    kind: StatementKind::Read,
                    statement_count: 1,
                    reason: "read-only MongoDB `explain` of `aggregate`".into(),
                }
            } else {
                Classification {
                    kind: StatementKind::Write,
                    statement_count: 1,
                    reason: "MongoDB `explain` of `aggregate` missing valid pipeline".into(),
                }
            }
        }
        other => Classification {
            kind: StatementKind::Write,
            statement_count: 1,
            reason: format!("MongoDB `explain` wraps potentially mutating command `{other}`"),
        },
    }
}

/// Extracts all top-level keys (in document order) from an already-validated JSON object string,
/// returning `(key, byte_offset_after_key_string)` pairs and rejecting duplicate top-level keys.
fn top_level_object_keys(json: &str) -> Result<Vec<(String, usize)>, &'static str> {
    let bytes = json.as_bytes();
    let len = bytes.len();
    let mut pos = 0usize;
    while pos < len && bytes[pos].is_ascii_whitespace() {
        pos += 1;
    }
    if pos >= len || bytes[pos] != b'{' {
        return Err("expected JSON object");
    }
    pos += 1;

    let mut keys = Vec::new();
    let mut seen = HashSet::new();

    loop {
        while pos < len && bytes[pos].is_ascii_whitespace() {
            pos += 1;
        }
        if pos >= len {
            return Err("unterminated JSON object");
        }
        if bytes[pos] == b'}' {
            return Ok(keys);
        }
        if bytes[pos] != b'"' {
            return Err("expected JSON object key");
        }
        let key_start = pos;
        pos = scan_json_string_end(bytes, pos)?;
        let key: String = serde_json::from_str(&json[key_start..pos])
            .map_err(|_| "invalid JSON object key")?;
        if !seen.insert(key.clone()) {
            return Err("duplicate top-level key");
        }
        keys.push((key, pos));

        while pos < len && bytes[pos].is_ascii_whitespace() {
            pos += 1;
        }
        if pos >= len || bytes[pos] != b':' {
            return Err("expected `:` after JSON object key");
        }
        pos += 1;

        // Skip the value for this key at depth 0 until `,` or `}`.
        let mut depth = 0usize;
        while pos < len {
            match bytes[pos] {
                b'"' => {
                    pos = scan_json_string_end(bytes, pos)?;
                }
                b'{' | b'[' => {
                    depth += 1;
                    pos += 1;
                }
                b'}' | b']' => {
                    if depth == 0 {
                        break;
                    }
                    depth -= 1;
                    pos += 1;
                }
                b',' if depth == 0 => {
                    pos += 1;
                    break;
                }
                _ => pos += 1,
            }
        }
    }
}

fn scan_json_string_end(bytes: &[u8], start: usize) -> Result<usize, &'static str> {
    let mut pos = start + 1;
    let mut escaped = false;
    while pos < bytes.len() {
        let b = bytes[pos];
        pos += 1;
        if escaped {
            escaped = false;
        } else if b == b'\\' {
            escaped = true;
        } else if b == b'"' {
            return Ok(pos);
        }
    }
    Err("unterminated JSON string")
}

fn is_non_empty_relaxed_json_string(raw: &str) -> bool {
    let Ok(norm) = normalize_relaxed_mql_json(raw) else {
        return false;
    };
    matches!(
        serde_json::from_str::<JsonValue>(&norm),
        Ok(JsonValue::String(s)) if !s.is_empty()
    )
}

fn is_relaxed_json_object(raw: &str) -> bool {
    let Ok(norm) = normalize_relaxed_mql_json(raw) else {
        return false;
    };
    matches!(serde_json::from_str::<JsonValue>(&norm), Ok(JsonValue::Object(_)))
}

fn is_ident_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// Parses `rest` (the substring after `db.`) into `(MqlTarget, open_paren_byte_index)`.
fn parse_target_and_open_paren(rest: &str) -> Result<(MqlTarget<'_>, usize), String> {
    if rest.starts_with("getCollection(") {
        let open_get = "getCollection".len();
        let close_get = find_matching_paren(rest, open_get)?;
        let col_raw = rest[open_get + 1..close_get].trim();
        let collection = parse_quoted_collection_name(col_raw)?;
        let mut pos = skip_ws_and_comments(rest, close_get + 1)?;
        if pos >= rest.len() || rest.as_bytes()[pos] != b'.' {
            return Err("expected `.<operation>(...)` after `db.getCollection(...)`".into());
        }
        pos = skip_ws_and_comments(rest, pos + 1)?;
        let op_start = pos;
        while pos < rest.len() && is_ident_char(rest.as_bytes()[pos]) {
            pos += 1;
        }
        let op = &rest[op_start..pos];
        if op.is_empty() {
            return Err("missing operation name after `db.getCollection(...)`".into());
        }
        pos = skip_ws_and_comments(rest, pos)?;
        if pos >= rest.len() || rest.as_bytes()[pos] != b'(' {
            return Err(format!("expected `(` after `db.getCollection(...).{op}`"));
        }
        return Ok((MqlTarget::Collection { collection, op }, pos));
    }

    let bytes = rest.as_bytes();
    let mut open = None;
    for (idx, &b) in bytes.iter().enumerate() {
        match b {
            b'(' => {
                open = Some(idx);
                break;
            }
            b';' | b'{' | b'}' | b'[' | b']' | b'"' | b'\'' => {
                return Err("invalid syntax before `(` in MongoDB MQL call".into());
            }
            _ => {}
        }
    }
    let open = open.ok_or_else(|| "missing `(` in MongoDB MQL call".to_string())?;
    let target_raw = rest[..open].trim();
    if target_raw.is_empty() {
        return Err("missing target after `db.`".into());
    }

    match target_raw {
        "runCommand" => return Ok((MqlTarget::RunCommand, open)),
        "adminCommand" => return Ok((MqlTarget::AdminCommand, open)),
        "createCollection" => return Ok((MqlTarget::CreateCollection, open)),
        _ => {}
    }

    let Some(dot) = target_raw.rfind('.') else {
        return Err(format!(
            "expected `db.<collection>.<op>(...)`, got `db.{target_raw}`"
        ));
    };
    let collection = target_raw[..dot].trim();
    let op = target_raw[dot + 1..].trim();
    if collection.is_empty()
        || collection
            .chars()
            .any(|c| c.is_whitespace() || matches!(c, ';' | '(' | ')' | '{' | '}' | '[' | ']'))
    {
        return Err("invalid MongoDB collection name".into());
    }
    if op.is_empty() || !op.bytes().all(is_ident_char) {
        return Err(format!("invalid MongoDB operation name `{op}`"));
    }

    Ok((
        MqlTarget::Collection {
            collection: collection.to_string(),
            op,
        },
        open,
    ))
}

fn parse_quoted_collection_name(raw: &str) -> Result<String, String> {
    let norm = normalize_relaxed_mql_json(raw)?;
    let val: JsonValue = serde_json::from_str(&norm)
        .map_err(|_| "db.getCollection(...) requires a quoted collection name".to_string())?;
    let Some(name) = val.as_str() else {
        return Err("db.getCollection(...) requires a string collection name".into());
    };
    if name.is_empty() {
        return Err("MongoDB collection name cannot be empty".into());
    }
    Ok(name.to_string())
}

/// Finds the matching `)` for the `(` at `open`, respecting strings and comments.
fn find_matching_paren(s: &str, open: usize) -> Result<usize, String> {
    let bytes = s.as_bytes();
    let len = bytes.len();
    if open >= len || bytes[open] != b'(' {
        return Err("expected `(` in MongoDB MQL call".into());
    }
    let mut depth = 0usize;
    let mut in_str: Option<u8> = None;
    let mut escaped = false;
    let mut pos = open;

    while pos < len {
        let b = bytes[pos];
        if let Some(q) = in_str {
            pos += 1;
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == q {
                in_str = None;
            }
            continue;
        }
        if b == b'/' && pos + 1 < len && bytes[pos + 1] == b'/' {
            pos += 2;
            while pos < len && bytes[pos] != b'\n' {
                pos += 1;
            }
            continue;
        }
        if b == b'/' && pos + 1 < len && bytes[pos + 1] == b'*' {
            pos = skip_ws_and_comments(s, pos)?;
            continue;
        }
        match b {
            b'"' | b'\'' => {
                in_str = Some(b);
                pos += 1;
            }
            b'(' => {
                depth += 1;
                pos += 1;
            }
            b')' => {
                depth = depth
                    .checked_sub(1)
                    .ok_or_else(|| "unbalanced `)` in MongoDB MQL call".to_string())?;
                if depth == 0 {
                    return Ok(pos);
                }
                pos += 1;
            }
            _ => pos += 1,
        }
    }

    if in_str.is_some() {
        Err("unterminated string literal in MongoDB MQL call".into())
    } else {
        Err("unclosed `(` in MongoDB MQL call".into())
    }
}

fn split_top_level_args(raw: &str) -> Result<Vec<String>, String> {
    let start = skip_ws_and_comments(raw, 0)?;
    if start >= raw.len() {
        return Ok(Vec::new());
    }
    let bytes = raw.as_bytes();
    let len = bytes.len();
    let mut args = Vec::new();
    let mut arg_start = 0usize;
    let mut depth_brace = 0usize;
    let mut depth_bracket = 0usize;
    let mut depth_paren = 0usize;
    let mut in_str: Option<u8> = None;
    let mut escaped = false;
    let mut pos = 0usize;

    while pos < len {
        let b = bytes[pos];
        if let Some(q) = in_str {
            pos += 1;
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == q {
                in_str = None;
            }
            continue;
        }
        if b == b'/' && pos + 1 < len && bytes[pos + 1] == b'/' {
            pos += 2;
            while pos < len && bytes[pos] != b'\n' {
                pos += 1;
            }
            continue;
        }
        if b == b'/' && pos + 1 < len && bytes[pos + 1] == b'*' {
            pos = skip_ws_and_comments(raw, pos)?;
            continue;
        }
        match b {
            b'"' | b'\'' => {
                in_str = Some(b);
                pos += 1;
            }
            b'{' => {
                depth_brace += 1;
                pos += 1;
            }
            b'}' => {
                depth_brace = depth_brace
                    .checked_sub(1)
                    .ok_or_else(|| "unbalanced `}` in MongoDB MQL arguments".to_string())?;
                pos += 1;
            }
            b'[' => {
                depth_bracket += 1;
                pos += 1;
            }
            b']' => {
                depth_bracket = depth_bracket
                    .checked_sub(1)
                    .ok_or_else(|| "unbalanced `]` in MongoDB MQL arguments".to_string())?;
                pos += 1;
            }
            b'(' => {
                depth_paren += 1;
                pos += 1;
            }
            b')' => {
                depth_paren = depth_paren
                    .checked_sub(1)
                    .ok_or_else(|| "unbalanced `)` in MongoDB MQL arguments".to_string())?;
                pos += 1;
            }
            b',' if depth_brace == 0 && depth_bracket == 0 && depth_paren == 0 => {
                args.push(raw[arg_start..pos].trim().to_string());
                pos += 1;
                arg_start = pos;
            }
            _ => pos += 1,
        }
    }

    if in_str.is_some() || depth_brace != 0 || depth_bracket != 0 || depth_paren != 0 {
        return Err("unbalanced delimiters in MongoDB MQL arguments".into());
    }
    let tail = raw[arg_start..].trim();
    if !tail.is_empty() {
        args.push(tail.to_string());
    }
    Ok(args)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_relaxed_mql_cursor_chains_and_admin_commands() {
        assert_eq!(
            classify_mongo("db.users.find({ status: 'active', _id: ObjectId(\"507f1f77bcf86cd799439011\") }).sort({ createdAt: -1 }).skip(10).limit(50)").kind,
            StatementKind::Read
        );
        assert_eq!(
            classify_mongo(r#"db.adminCommand({"currentOp": true, "allUsers": false})"#).kind,
            StatementKind::Read
        );
        assert_eq!(
            classify_mongo(r#"db.adminCommand({"killOp": 1, "op": 42})"#).kind,
            StatementKind::Write
        );
        assert_eq!(
            classify_mongo(r#"db.users.createIndex({ email: 1 }, { unique: true })"#).kind,
            StatementKind::Ddl
        );
        assert_eq!(
            classify_mongo(r#"db.createCollection("events", { capped: true, size: 1024 })"#).kind,
            StatementKind::Ddl
        );
    }

    #[test]
    fn rejects_smuggled_chains_and_write_pipeline_explain_analyze() {
        assert_eq!(
            classify_mongo("db.users.find({}).limit(1); db.users.drop()").kind,
            StatementKind::Unknown
        );
        assert_eq!(
            classify_mongo("db.users.find({}).evilChain()").kind,
            StatementKind::Unknown
        );
        assert_eq!(
            classify_mongo(r#"db.orders.aggregate([{"$out": "archive"}]).explain("executionStats")"#)
                .kind,
            StatementKind::Write
        );
        assert_eq!(
            classify_mongo(
                r#"db.orders.aggregate([{"$merge": {"into": "summary"}}]).explain("allPlansExecution")"#
            )
            .kind,
            StatementKind::Write
        );
        assert_eq!(
            classify_mongo("db.users.find({}) // comment\n db.users.drop()").kind,
            StatementKind::Unknown
        );
        assert_eq!(
            classify_mongo("db.users.find({}); /* comment */ db.users.drop()").kind,
            StatementKind::Unknown
        );
        assert_eq!(
            classify_mongo("db.users.find({}) /* unclosed").kind,
            StatementKind::Unknown
        );
        // Smuggled extra arguments must never classify as Read
        assert_eq!(
            classify_mongo("db.users.aggregate([], db.users.drop())").kind,
            StatementKind::Unknown
        );
        assert_eq!(
            classify_mongo("db.users.find({}, {}, db.users.drop())").kind,
            StatementKind::Unknown
        );
        assert_eq!(
            classify_mongo("db.users.distinct('a', {}, db.users.drop())").kind,
            StatementKind::Unknown
        );
        assert_eq!(
            classify_mongo("db.runCommand({ ping: 1 }, db.users.drop())").kind,
            StatementKind::Unknown
        );
    }

    #[test]
    fn run_command_and_admin_command_enforce_strict_first_key_allowlists() {
        for read_cmd in [
            r#"db.runCommand({ ping: 1 })"#,
            r#"db.runCommand({ usersInfo: 1 })"#,
            r#"db.runCommand({ rolesInfo: 1 })"#,
            r#"db.runCommand({ validate: "users", full: false })"#,
            r#"db.runCommand({ listIndexes: "users" })"#,
            r#"db.runCommand({ collStats: "users", scale: 1024 })"#,
            r#"db.runCommand({ dbStats: 1 })"#,
            r#"db.runCommand({ explain: { find: "users", filter: { active: true } }, verbosity: "executionStats" })"#,
            r#"db.runCommand({ explain: { aggregate: "orders", pipeline: [{ $match: { paid: true } }], cursor: {} } })"#,
            r#"db.adminCommand({ currentOp: true, allUsers: false })"#,
            r#"db.adminCommand({ hostInfo: 1 })"#,
            r#"db.adminCommand({ serverStatus: 1 })"#,
            r#"db.adminCommand({ usersInfo: 1 })"#,
            r#"db.adminCommand({ rolesInfo: 1 })"#,
        ] {
            assert_eq!(
                classify_mongo(read_cmd).kind,
                StatementKind::Read,
                "expected Read for: {read_cmd}"
            );
        }

        for write_cmd in [
            // First key is mutating even though second key is alphabetically earlier and read-only!
            r#"db.runCommand({ drop: "users", buildInfo: 1 })"#,
            r#"db.runCommand({ compact: "users" })"#,
            r#"db.runCommand({ killOp: 1, op: 42 })"#,
            r#"db.runCommand({ grantRolesToUser: "alice", roles: ["readWrite"] })"#,
            r#"db.runCommand({ revokeRolesFromUser: "alice", roles: ["readWrite"] })"#,
            r#"db.runCommand({ explain: { aggregate: "orders", pipeline: [{ $out: "archive" }], cursor: {} }, verbosity: "executionStats" })"#,
            r#"db.runCommand({ explain: { delete: "users", deletes: [{ q: {}, limit: 0 }] }, verbosity: "executionStats" })"#,
            r#"db.adminCommand({ killOp: 1, op: 42 })"#,
            r#"db.adminCommand({ shutdown: 1 })"#,
            r#"db.adminCommand({ compact: "users" })"#,
            r#"db.adminCommand({ dropDatabase: 1, buildInfo: 1 })"#,
            // `collStats` is not in adminCommand allowlist
            r#"db.adminCommand({ collStats: "users" })"#,
        ] {
            assert_eq!(
                classify_mongo(write_cmd).kind,
                StatementKind::Write,
                "expected Write for: {write_cmd}"
            );
        }
    }

    #[test]
    fn parses_chains_comments_get_collection_and_ddl_writes() {
        let parsed = parse_mql_call_and_chains(
            r#"/* leading */ db.getCollection("app.users").find({ active: true }).projection({ name: 1 }).sort({ createdAt: -1 }).skip(5).limit(20).maxTimeMS(3000).explain("queryPlanner");"#,
        )
        .expect("should parse chained getCollection call");
        assert_eq!(
            parsed.target,
            MqlTarget::Collection {
                collection: "app.users".into(),
                op: "find",
            }
        );
        assert_eq!(parsed.chains.len(), 6);
        assert_eq!(
            classify_mongo(
                r#"/* leading */ db.getCollection("app.users").find({ active: true }).projection({ name: 1 }).sort({ createdAt: -1 }).skip(5).limit(20).maxTimeMS(3000).explain("queryPlanner");"#
            )
            .kind,
            StatementKind::Read
        );

        assert_eq!(
            classify_mongo(r#"db.orders.aggregate([{ $match: { paid: true } }]).explain("executionStats")"#).kind,
            StatementKind::Read
        );
        assert_eq!(
            classify_mongo(r#"db.orders.aggregate([{ $out: "archive" }]).explain(true)"#).kind,
            StatementKind::Write
        );
        assert_eq!(
            classify_mongo(r#"db.users.findOneAndUpdate({ _id: ObjectId("507f1f77bcf86cd799439011") }, { $set: { active: false } })"#).kind,
            StatementKind::Write
        );
        assert_eq!(
            classify_mongo(r#"db.users.drop()"#).kind,
            StatementKind::Ddl
        );
        assert_eq!(
            classify_mongo(r#"db.users.renameCollection("users_v2")"#).kind,
            StatementKind::Ddl
        );
        assert_eq!(
            classify_mongo(r#"db.users.dropIndex("email_1")"#).kind,
            StatementKind::Ddl
        );
        assert_eq!(
            classify_mongo(r#"use analytics"#).kind,
            StatementKind::SessionSwitch
        );
        // Invalid chain arguments must not classify as Read
        assert_eq!(
            classify_mongo(r#"db.users.find({}).limit(-5)"#).kind,
            StatementKind::Unknown
        );
        assert_eq!(
            classify_mongo(r#"db.users.find({}).sort("bad")"#).kind,
            StatementKind::Unknown
        );
        assert_eq!(
            classify_mongo(r#"db.users.find({}).explain(db.users.drop())"#).kind,
            StatementKind::Unknown
        );
        assert_eq!(
            classify_mongo(r#"db.runCommand({ ping: 1 }).limit(1)"#).kind,
            StatementKind::Unknown
        );
    }

    #[test]
    fn blocks_duplicate_explain_keys_unvalidated_distinct_and_validate_repair() {
        // 1. Duplicate "explain" key desynchronization must never classify as Read.
        let dup_explain = classify_mongo(
            r#"db.runCommand({ explain: { find: "users" }, explain: { aggregate: "orders", pipeline: [{ $out: "x" }], cursor: {} }, verbosity: "executionStats" })"#,
        );
        assert!(
            !dup_explain.is_read_only(),
            "duplicate explain key must not be Read: {dup_explain:?}"
        );
        let dup_pipeline = classify_mongo(
            r#"db.runCommand({ explain: { aggregate: "orders", pipeline: [{ $match: {} }], pipeline: [{ $out: "x" }], cursor: {} }, verbosity: "executionStats" })"#,
        );
        assert!(
            !dup_pipeline.is_read_only(),
            "duplicate inner pipeline key must not be Read: {dup_pipeline:?}"
        );
        let dup_admin = classify_mongo(
            r#"db.adminCommand({ ping: 1, ping: 1 })"#,
        );
        assert!(
            !dup_admin.is_read_only(),
            "duplicate top-level adminCommand key must not be Read: {dup_admin:?}"
        );

        // 2. Unvalidated first argument in distinct must never classify as Read.
        assert_eq!(
            classify_mongo("db.users.distinct(db.users.drop())").kind,
            StatementKind::Unknown
        );
        assert_eq!(
            classify_mongo(r#"db.users.distinct("")"#).kind,
            StatementKind::Unknown
        );
        assert_eq!(
            classify_mongo("db.users.distinct('status', { active: true })").kind,
            StatementKind::Read
        );

        // 3. validate with repair: true (or non-false truthy value) mutates data.
        assert_eq!(
            classify_mongo(r#"db.runCommand({ validate: "users", repair: true })"#).kind,
            StatementKind::Write
        );
        assert_eq!(
            classify_mongo(r#"db.runCommand({ validate: "users", repair: 1 })"#).kind,
            StatementKind::Write
        );
        assert_eq!(
            classify_mongo(r#"db.runCommand({ validate: "users", repair: false })"#).kind,
            StatementKind::Read
        );
    }

    #[test]
    fn classifies_collection_metadata_and_validate_methods() {
        assert_eq!(
            classify_mongo("db.users.getIndexes()").kind,
            StatementKind::Read
        );
        assert_eq!(
            classify_mongo("db.users.listIndexes()").kind,
            StatementKind::Read
        );
        assert_eq!(
            classify_mongo("db.users.stats()").kind,
            StatementKind::Read
        );
        assert_eq!(
            classify_mongo("db.users.validate()").kind,
            StatementKind::Read
        );
        assert_eq!(
            classify_mongo("db.users.validate({ full: true })").kind,
            StatementKind::Read
        );
        assert_eq!(
            classify_mongo("db.users.validate({ repair: true })").kind,
            StatementKind::Write
        );
        assert_eq!(
            classify_mongo("db.users.validate({ repair: 1 })").kind,
            StatementKind::Write
        );
        assert_eq!(
            classify_mongo("db.users.validate({ repair: false })").kind,
            StatementKind::Read
        );

        // Reject extra args, cursor chains, invalid options, and duplicate keys
        assert_eq!(
            classify_mongo("db.users.getIndexes({ foo: 1 })").kind,
            StatementKind::Unknown
        );
        assert_eq!(
            classify_mongo("db.users.listIndexes().limit(1)").kind,
            StatementKind::Unknown
        );
        assert_eq!(
            classify_mongo("db.users.stats(1)").kind,
            StatementKind::Unknown
        );
        assert_eq!(
            classify_mongo("db.users.validate({ repair: true, repair: false })").kind,
            StatementKind::Unknown
        );
        assert_eq!(
            classify_mongo("db.users.validate({ full: true }).limit(1)").kind,
            StatementKind::Unknown
        );
        assert_eq!(
            classify_mongo(r#"db.users.validate("bad")"#).kind,
            StatementKind::Unknown
        );
    }
}
