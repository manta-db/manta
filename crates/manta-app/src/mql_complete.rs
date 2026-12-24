//! GPUI-free context-aware MongoDB MQL autocomplete engine.

use std::collections::{HashMap, HashSet};

use crate::sql_complete::{CompletionSchema, SqlSuggestion, SuggestionKind};
use crate::sql_spans::{clamp_char_boundary, statement_at_cursor};

const MAX_SUGGESTIONS: usize = 50;

const DB_METHODS: &[(&str, &str)] = &[
    ("runCommand", "run database command"),
    ("adminCommand", "run admin database command"),
    ("createCollection", "create collection"),
    ("getCollection", "get collection by name"),
];

const COLLECTION_OPS: &[(&str, &str)] = &[
    ("find", "query documents"),
    ("findOne", "query single document"),
    ("aggregate", "run aggregation pipeline"),
    ("countDocuments", "count matching documents"),
    ("estimatedDocumentCount", "fast collection document count"),
    ("distinct", "distinct values for field"),
    ("insertOne", "insert one document"),
    ("insertMany", "insert multiple documents"),
    ("updateOne", "update first matching document"),
    ("updateMany", "update all matching documents"),
    ("replaceOne", "replace first matching document"),
    ("deleteOne", "delete first matching document"),
    ("deleteMany", "delete all matching documents"),
    ("findOneAndUpdate", "atomically find and update"),
    ("findOneAndReplace", "atomically find and replace"),
    ("findOneAndDelete", "atomically find and delete"),
    ("bulkWrite", "execute bulk write operations"),
    ("createIndex", "create index"),
    ("createIndexes", "create multiple indexes"),
    ("dropIndex", "drop index"),
    ("dropIndexes", "drop all non-_id indexes"),
    ("drop", "drop collection"),
    ("renameCollection", "rename collection"),
    ("count", "count documents (legacy)"),
];

const CURSOR_CHAINS: &[(&str, &str)] = &[
    ("sort", "sort cursor results"),
    ("limit", "limit result count"),
    ("skip", "skip leading documents"),
    ("projection", "project output fields"),
    ("maxTimeMS", "set server execution timeout"),
    ("explain", "explain query plan"),
];

const QUERY_OPERATORS: &[(&str, &str)] = &[
    ("$eq", "equals"),
    ("$ne", "not equal"),
    ("$gt", "greater than"),
    ("$gte", "greater than or equal"),
    ("$lt", "less than"),
    ("$lte", "less than or equal"),
    ("$in", "matches any value in array"),
    ("$nin", "matches none in array"),
    ("$and", "logical AND"),
    ("$or", "logical OR"),
    ("$nor", "logical NOR"),
    ("$not", "logical NOT"),
    ("$exists", "field existence check"),
    ("$type", "BSON type check"),
    ("$regex", "regular expression match"),
    ("$options", "regex options"),
    ("$mod", "modulo remainder"),
    ("$elemMatch", "array element match"),
    ("$size", "array length"),
    ("$all", "array contains all elements"),
    ("$text", "full-text search"),
    ("$expr", "aggregation expression in query"),
];

const UPDATE_OPERATORS: &[(&str, &str)] = &[
    ("$set", "set field values"),
    ("$unset", "remove fields"),
    ("$inc", "increment numeric field"),
    ("$push", "append to array"),
    ("$pull", "remove matching array elements"),
    ("$addToSet", "add unique value to array"),
    ("$pop", "remove first/last array element"),
    ("$rename", "rename field"),
    ("$min", "update if less than current"),
    ("$max", "update if greater than current"),
    ("$mul", "multiply numeric field"),
    ("$currentDate", "set to current date/timestamp"),
    ("$setOnInsert", "set field only on upsert insert"),
];

const AGG_STAGES: &[(&str, &str)] = &[
    ("$match", "filter documents"),
    ("$project", "reshape documents"),
    ("$group", "group and aggregate documents"),
    ("$sort", "sort documents"),
    ("$limit", "limit document count"),
    ("$skip", "skip documents"),
    ("$unwind", "deconstruct array field"),
    ("$lookup", "left outer join collection"),
    ("$addFields", "add computed fields"),
    ("$set", "add or overwrite fields"),
    ("$unset", "remove fields"),
    ("$count", "count pipeline documents"),
    ("$facet", "multi-branch pipeline"),
    ("$bucket", "categorize into buckets"),
    ("$sample", "randomly sample documents"),
    ("$sortByCount", "group and sort by count"),
    ("$replaceRoot", "replace root document"),
    ("$out", "write pipeline output to collection"),
    ("$merge", "merge pipeline output into collection"),
];

const AGG_ACCUMULATORS: &[(&str, &str)] = &[
    ("$sum", "sum numeric values"),
    ("$avg", "average numeric values"),
    ("$min", "minimum value"),
    ("$max", "maximum value"),
    ("$first", "first value in group"),
    ("$last", "last value in group"),
    ("$push", "array of all values"),
    ("$addToSet", "array of unique values"),
    ("$cond", "ternary conditional"),
    ("$ifNull", "coalesce null/missing"),
    ("$concat", "concatenate strings"),
    ("$dateToString", "format date as string"),
];

const COMMAND_NAMES: &[(&str, &str)] = &[
    ("ping", "server connectivity check"),
    ("serverStatus", "server metrics and state"),
    ("dbStats", "database storage statistics"),
    ("collStats", "collection storage statistics"),
    ("listCollections", "list collections in database"),
    ("listDatabases", "list databases on server"),
    ("buildInfo", "MongoDB server build info"),
    ("currentOp", "in-progress server operations"),
    ("explain", "explain command execution"),
    ("listIndexes", "list collection indexes"),
    ("hostInfo", "host hardware and OS info"),
    ("connectionStatus", "authenticated user and roles"),
    ("usersInfo", "database users info"),
    ("rolesInfo", "database roles info"),
    ("validate", "validate collection structure"),
    ("compact", "reclaim collection disk space"),
];

const BSON_HELPERS: &[(&str, &str)] = &[
    ("ObjectId", "BSON ObjectId constructor"),
    ("ISODate", "BSON Date constructor"),
    ("NumberLong", "64-bit integer constructor"),
    ("NumberInt", "32-bit integer constructor"),
    ("NumberDecimal", "Decimal128 constructor"),
    ("UUID", "BSON UUID constructor"),
    ("Timestamp", "BSON Timestamp constructor"),
    ("BinData", "BSON Binary constructor"),
];

fn is_mql_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'$'
}

/// Returns `true` if `cursor` lies inside a `// ...` or `/* ... */` comment in `src`.
fn cursor_in_mql_comment(src: &str, cursor: usize) -> bool {
    let bytes = src.as_bytes();
    let mut i = 0usize;
    while i < cursor && i < bytes.len() {
        if bytes[i..].starts_with(b"//") {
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
        if bytes[i..].starts_with(b"/*") {
            let start = i;
            let closed = src[i + 2..].find("*/");
            let end = closed.map_or(bytes.len(), |off| i + 2 + off + 2);
            if cursor > start && (closed.is_none() || cursor < end) {
                return true;
            }
            i = end;
            continue;
        }
        if matches!(bytes[i], b'\'' | b'"' | b'`') {
            let q = bytes[i];
            i += 1;
            while i < bytes.len() {
                if bytes[i] == b'\\' && i + 1 < bytes.len() {
                    let ch = src[i + 1..].chars().next().unwrap();
                    i += 1 + ch.len_utf8();
                } else if bytes[i] == q {
                    i += 1;
                    break;
                } else {
                    let ch = src[i..].chars().next().unwrap();
                    i += ch.len_utf8();
                }
            }
            continue;
        }
        let ch = src[i..].chars().next().unwrap();
        i += ch.len_utf8();
    }
    false
}

/// Extracts `(collection_name, op_name)` if `stmt` starts with `db.<coll>.<op>` or
/// `db.getCollection("<coll>").<op>`, or `(None, Some("runCommand"|"adminCommand"))`.
fn extract_stmt_target(stmt: &str) -> (Option<String>, Option<String>) {
    let s = stmt.trim_start();
    let Some(rest) = s.strip_prefix("db.") else {
        return (None, None);
    };
    if let Some(after_gc) = rest.strip_prefix("getCollection(") {
        let trimmed = after_gc.trim_start();
        if let Some(q) = trimmed.bytes().next().filter(|&b| b == b'"' || b == b'\'') {
            let inner = &trimmed[1..];
            if let Some(close_q) = inner.find(q as char) {
                let coll = inner[..close_q].to_string();
                let after = inner[close_q + 1..].trim_start();
                if let Some(after_paren) = after.strip_prefix(')') {
                    let after_dot = after_paren.trim_start().strip_prefix('.');
                    let op = after_dot.map(|d| {
                        d.trim_start()
                            .chars()
                            .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                            .collect::<String>()
                    });
                    return (Some(coll), op.filter(|o| !o.is_empty()));
                }
                return (Some(coll), None);
            }
        }
        return (None, None);
    }

    let first: String = rest
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .collect();
    if first.is_empty() {
        return (None, None);
    }
    let after_first = rest[first.len()..].trim_start();
    if after_first.starts_with('(') {
        return (None, Some(first));
    }
    if let Some(after_dot) = after_first.strip_prefix('.') {
        let op: String = after_dot
            .trim_start()
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
            .collect();
        return (Some(first), (!op.is_empty()).then_some(op));
    }
    (Some(first), None)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BracketContext {
    TopLevel,
    InParens,
    InObjectKey,
    InObjectValue,
    InArray,
}

/// Scans `before_cursor` (ignoring strings/comments) to determine nesting context and whether
/// the cursor is inside a string literal.
fn analyze_context(before_cursor: &str) -> (BracketContext, bool) {
    let bytes = before_cursor.as_bytes();
    let mut stack: Vec<u8> = Vec::new();
    let mut in_string = false;
    let mut last_punct_per_obj: Vec<u8> = Vec::new();
    let mut i = 0usize;

    while i < bytes.len() {
        if bytes[i..].starts_with(b"//") {
            i = bytes[i..]
                .iter()
                .position(|&b| b == b'\n')
                .map_or(bytes.len(), |off| i + off + 1);
            continue;
        }
        if bytes[i..].starts_with(b"/*") {
            i = before_cursor[i + 2..]
                .find("*/")
                .map_or(bytes.len(), |off| i + 2 + off + 2);
            continue;
        }
        if matches!(bytes[i], b'\'' | b'"' | b'`') {
            let q = bytes[i];
            i += 1;
            let mut closed = false;
            while i < bytes.len() {
                if bytes[i] == b'\\' && i + 1 < bytes.len() {
                    let ch = before_cursor[i + 1..].chars().next().unwrap();
                    i += 1 + ch.len_utf8();
                } else if bytes[i] == q {
                    i += 1;
                    closed = true;
                    break;
                } else {
                    let ch = before_cursor[i..].chars().next().unwrap();
                    i += ch.len_utf8();
                }
            }
            if !closed {
                in_string = true;
                break;
            }
            continue;
        }
        match bytes[i] {
            b'{' => {
                stack.push(b'{');
                last_punct_per_obj.push(b'{');
            }
            b'}' => {
                if stack.last() == Some(&b'{') {
                    stack.pop();
                    last_punct_per_obj.pop();
                }
            }
            b'[' => stack.push(b'['),
            b']' => {
                if stack.last() == Some(&b'[') {
                    stack.pop();
                }
            }
            b'(' => stack.push(b'('),
            b')' => {
                if stack.last() == Some(&b'(') {
                    stack.pop();
                }
            }
            b':' if stack.last() == Some(&b'{') => {
                if let Some(last) = last_punct_per_obj.last_mut() {
                    *last = b':';
                }
            }
            b',' if stack.last() == Some(&b'{') => {
                if let Some(last) = last_punct_per_obj.last_mut() {
                    *last = b',';
                }
            }
            _ => {}
        }
        i += 1;
    }

    let ctx = match stack.last() {
        None => BracketContext::TopLevel,
        Some(b'(') => BracketContext::InParens,
        Some(b'[') => BracketContext::InArray,
        Some(b'{') => {
            if last_punct_per_obj.last() == Some(&b':') {
                BracketContext::InObjectValue
            } else {
                BracketContext::InObjectKey
            }
        }
        _ => BracketContext::TopLevel,
    };
    (ctx, in_string)
}

fn push_matching(
    out: &mut Vec<SqlSuggestion>,
    seen: &mut HashSet<String>,
    label: &str,
    kind: SuggestionKind,
    detail: Option<String>,
    prefix_lower: &str,
) {
    if out.len() >= MAX_SUGGESTIONS {
        return;
    }
    let label_lower = label.to_ascii_lowercase();
    if !prefix_lower.is_empty() && !label_lower.starts_with(prefix_lower) {
        return;
    }
    if seen.insert(label.to_string()) {
        out.push(SqlSuggestion {
            label: label.to_string(),
            kind,
            detail,
        });
    }
}

/// Produces context-aware MQL completion suggestions for `full_text` at `cursor_byte`.
pub fn complete_mql(
    schema: &CompletionSchema,
    sampled_fields: &HashMap<String, Vec<String>>,
    full_text: &str,
    cursor_byte: usize,
) -> Vec<SqlSuggestion> {
    let cursor = clamp_char_boundary(full_text, cursor_byte);
    let (stmt, rel_cursor) = match statement_at_cursor(schema.engine, full_text, cursor) {
        Some(span) if cursor >= span.start && cursor <= span.end => {
            (span.sql, cursor.saturating_sub(span.start))
        }
        _ => (full_text.to_string(), cursor),
    };
    let rel_cursor = clamp_char_boundary(&stmt, rel_cursor);
    if cursor_in_mql_comment(&stmt, rel_cursor) {
        return Vec::new();
    }

    let before = &stmt[..rel_cursor];
    let bytes = before.as_bytes();
    let mut prefix_start = rel_cursor;
    while prefix_start > 0 && is_mql_word_byte(bytes[prefix_start - 1]) {
        prefix_start -= 1;
    }
    let prefix = &before[prefix_start..rel_cursor];
    let prefix_lower = prefix.to_ascii_lowercase();
    let before_prefix = before[..prefix_start].trim_end();

    let mut out = Vec::new();
    let mut seen = HashSet::new();

    // Case 1: Inside `db.getCollection("<prefix>` -> suggest collection names.
    if let Some(stripped) = before_prefix.strip_suffix('"').or_else(|| before_prefix.strip_suffix('\''))
        && stripped.trim_end().ends_with("getCollection(")
    {
        for obj in &schema.objects {
            push_matching(
                &mut out,
                &mut seen,
                &obj.name,
                SuggestionKind::Table,
                Some(obj.kind.clone()),
                &prefix_lower,
            );
        }
        return out;
    }

    let (ctx, in_string) = analyze_context(before);

    // Case 2: Top-level dot-qualified expression (`db.<coll>`, `db.<coll>.<op>`, `...find({}).<chain>`).
    if ctx == BracketContext::TopLevel && !in_string {
        if let Some(before_dot) = before_prefix.strip_suffix('.') {
            let before_dot = before_dot.trim_end();
            // After `).` -> cursor chain methods (unless `db.getCollection("...").` which is collection ops!).
            if before_dot.ends_with(')') {
                let is_get_collection = before_dot.contains("getCollection(")
                    && before_dot.matches('(').count() == 1;
                if is_get_collection {
                    for &(op, detail) in COLLECTION_OPS {
                        push_matching(
                            &mut out,
                            &mut seen,
                            op,
                            SuggestionKind::Function,
                            Some(detail.to_string()),
                            &prefix_lower,
                        );
                    }
                } else {
                    for &(chain, detail) in CURSOR_CHAINS {
                        push_matching(
                            &mut out,
                            &mut seen,
                            chain,
                            SuggestionKind::Function,
                            Some(detail.to_string()),
                            &prefix_lower,
                        );
                    }
                }
                return out;
            }

            // Immediately after `db.` -> collections + db helper methods.
            if before_dot == "db"
                || before_dot
                    .strip_suffix("db")
                    .is_some_and(|b| b.is_empty() || b.ends_with(char::is_whitespace))
            {
                for obj in &schema.objects {
                    push_matching(
                        &mut out,
                        &mut seen,
                        &obj.name,
                        SuggestionKind::Table,
                        Some(obj.kind.clone()),
                        &prefix_lower,
                    );
                }
                for &(method, detail) in DB_METHODS {
                    push_matching(
                        &mut out,
                        &mut seen,
                        method,
                        SuggestionKind::Function,
                        Some(detail.to_string()),
                        &prefix_lower,
                    );
                }
                return out;
            }

            // After `db.<collection>.` -> collection operations.
            if before_dot.contains("db.") {
                for &(op, detail) in COLLECTION_OPS {
                    push_matching(
                        &mut out,
                        &mut seen,
                        op,
                        SuggestionKind::Function,
                        Some(detail.to_string()),
                        &prefix_lower,
                    );
                }
                return out;
            }
        }

        // Start of statement (`db`, `use`).
        if before_prefix.is_empty() && !prefix.is_empty() {
            push_matching(
                &mut out,
                &mut seen,
                "db",
                SuggestionKind::Keyword,
                Some("active database".to_string()),
                &prefix_lower,
            );
            push_matching(
                &mut out,
                &mut seen,
                "use",
                SuggestionKind::Keyword,
                Some("switch database".to_string()),
                &prefix_lower,
            );
        }
        return out;
    }

    let (active_coll, active_op) = extract_stmt_target(&stmt);

    // Case 3: Inside `{ ... }` key position (unquoted or quoted key).
    if ctx == BracketContext::InObjectKey {
        if matches!(
            active_op.as_deref(),
            Some("runCommand" | "adminCommand")
        ) && !prefix.starts_with('$')
        {
            for &(cmd, detail) in COMMAND_NAMES {
                push_matching(
                    &mut out,
                    &mut seen,
                    cmd,
                    SuggestionKind::Function,
                    Some(detail.to_string()),
                    &prefix_lower,
                );
            }
        }

        // Suggest `$` operators when prefix starts with `$` (or always after fields).
        let is_agg = active_op.as_deref() == Some("aggregate");
        let is_update = matches!(
            active_op.as_deref(),
            Some("updateOne" | "updateMany" | "update" | "findOneAndUpdate")
        );

        let push_operators = |out: &mut Vec<SqlSuggestion>, seen: &mut HashSet<String>| {
            if is_agg {
                for &(op, detail) in AGG_STAGES {
                    push_matching(out, seen, op, SuggestionKind::Keyword, Some(detail.into()), &prefix_lower);
                }
                for &(op, detail) in AGG_ACCUMULATORS {
                    push_matching(out, seen, op, SuggestionKind::Keyword, Some(detail.into()), &prefix_lower);
                }
            }
            if is_update {
                for &(op, detail) in UPDATE_OPERATORS {
                    push_matching(out, seen, op, SuggestionKind::Keyword, Some(detail.into()), &prefix_lower);
                }
            }
            for &(op, detail) in QUERY_OPERATORS {
                push_matching(out, seen, op, SuggestionKind::Keyword, Some(detail.into()), &prefix_lower);
            }
            if !is_agg {
                for &(op, detail) in AGG_STAGES {
                    push_matching(out, seen, op, SuggestionKind::Keyword, Some(detail.into()), &prefix_lower);
                }
            }
            if !is_update {
                for &(op, detail) in UPDATE_OPERATORS {
                    push_matching(out, seen, op, SuggestionKind::Keyword, Some(detail.into()), &prefix_lower);
                }
            }
        };

        if prefix.starts_with('$') {
            push_operators(&mut out, &mut seen);
            return out;
        }

        // Sampled fields + schema columns for the active collection.
        if let Some(coll) = active_coll.as_deref() {
            if let Some(fields) = sampled_fields.get(coll) {
                for field in fields {
                    push_matching(
                        &mut out,
                        &mut seen,
                        field,
                        SuggestionKind::Column,
                        Some(coll.to_string()),
                        &prefix_lower,
                    );
                }
            }
            if let Some(obj) = schema.objects.iter().find(|o| o.name == coll) {
                for col in &obj.columns {
                    push_matching(
                        &mut out,
                        &mut seen,
                        &col.name,
                        SuggestionKind::Column,
                        Some(col.data_type.clone()),
                        &prefix_lower,
                    );
                }
            }
            push_matching(
                &mut out,
                &mut seen,
                "_id",
                SuggestionKind::Column,
                Some("ObjectId".to_string()),
                &prefix_lower,
            );
        }

        if prefix.is_empty() {
            push_operators(&mut out, &mut seen);
        }
        return out;
    }

    // Case 4: Object value position or array/parens (BSON helpers, or `$field` refs in strings).
    if matches!(
        ctx,
        BracketContext::InObjectValue | BracketContext::InArray | BracketContext::InParens
    ) {
        if in_string {
            // Inside `"$field` (e.g. `{ $sum: "$am` in aggregation) -> suggest `$<field>`.
            if let Some(field_prefix) = prefix.strip_prefix('$') {
                let fp_lower = field_prefix.to_ascii_lowercase();
                if let Some(coll) = active_coll.as_deref()
                    && let Some(fields) = sampled_fields.get(coll)
                {
                    for field in fields {
                        if fp_lower.is_empty() || field.to_ascii_lowercase().starts_with(&fp_lower)
                        {
                            let ref_label = format!("${field}");
                            if seen.insert(ref_label.clone()) && out.len() < MAX_SUGGESTIONS {
                                out.push(SqlSuggestion {
                                    label: ref_label,
                                    kind: SuggestionKind::Column,
                                    detail: Some(coll.to_string()),
                                });
                            }
                        }
                    }
                }
            } else if active_op.as_deref() == Some("distinct")
                && ctx == BracketContext::InParens
                && let Some(coll) = active_coll.as_deref()
                && let Some(fields) = sampled_fields.get(coll)
            {
                for field in fields {
                    push_matching(
                        &mut out,
                        &mut seen,
                        field,
                        SuggestionKind::Column,
                        Some(coll.to_string()),
                        &prefix_lower,
                    );
                }
            }
            return out;
        }

        if !prefix.is_empty() {
            for &(helper, detail) in BSON_HELPERS {
                push_matching(
                    &mut out,
                    &mut seen,
                    helper,
                    SuggestionKind::Function,
                    Some(detail.to_string()),
                    &prefix_lower,
                );
            }
        }
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use manta_core::connection::EngineKind;
    use manta_core::driver::ObjectSchema;

    fn mock_collection(name: &str) -> ObjectSchema {
        ObjectSchema {
            schema: None,
            name: name.to_string(),
            kind: "collection".to_string(),
            columns: Vec::new(),
            indexes: Vec::new(),
            foreign_keys: Vec::new(),
        }
    }

    #[test]
    fn completes_collections_ops_operators_and_chains() {
        let schema =
            CompletionSchema::from_objects(EngineKind::MongoDb, &[mock_collection("users")]);
        let fields = HashMap::from([(
            "users".to_string(),
            vec!["email".to_string(), "status".to_string()],
        )]);
        assert!(
            complete_mql(&schema, &fields, "db.us", 5)
                .iter()
                .any(|s| s.label == "users")
        );
        assert!(
            complete_mql(&schema, &fields, "db.users.fi", 11)
                .iter()
                .any(|s| s.label == "find")
        );
        assert!(
            complete_mql(&schema, &fields, "db.users.find({ $m", 18)
                .iter()
                .any(|s| s.label == "$match" || s.label == "$mod")
        );
        assert!(
            complete_mql(&schema, &fields, "db.users.find({ em", 18)
                .iter()
                .any(|s| s.label == "email")
        );
        assert!(
            complete_mql(&schema, &fields, "db.users.find({}).so", 20)
                .iter()
                .any(|s| s.label == "sort")
        );
    }

    #[test]
    fn completes_db_helpers_aggregate_stages_and_skips_comments() {
        let schema = CompletionSchema::from_objects(
            EngineKind::MongoDb,
            &[mock_collection("orders"), mock_collection("users")],
        );
        let fields = HashMap::from([("orders".to_string(), vec!["amount".to_string()])]);

        assert!(
            complete_mql(&schema, &fields, "db.run", 6)
                .iter()
                .any(|s| s.label == "runCommand")
        );
        assert!(
            complete_mql(&schema, &fields, "db.orders.aggregate([{ $gr", 26)
                .iter()
                .any(|s| s.label == "$group")
        );
        assert!(
            complete_mql(&schema, &fields, "db.getCollection(\"us", 20)
                .iter()
                .any(|s| s.label == "users")
        );
        assert!(complete_mql(&schema, &fields, "// db.us", 8).is_empty());
    }
}
