//! Index draft model, validation, and WYSIWYG `createIndex`/`dropIndex` MQL builder.

use crate::i18n::tr;
use crate::trf;
use std::collections::HashSet;

use manta_core::classifier::mql_relax::normalize_relaxed_mql_json;
use manta_core::driver::IndexInfo;
use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;

use crate::document::format_mql_collection_ref;

/// Direction or index type for a single key in a MongoDB index specification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum IndexKeyDir {
    #[default]
    Asc,
    Desc,
    Text,
    Geo2dSphere,
    Hashed,
}

impl IndexKeyDir {
    pub fn label(self) -> &'static str {
        match self {
            Self::Asc => tr("1 (Asc)"),
            Self::Desc => tr("-1 (Desc)"),
            Self::Text => "text",
            Self::Geo2dSphere => "2dsphere",
            Self::Hashed => "hashed",
        }
    }

    pub fn to_mql_token(self) -> &'static str {
        match self {
            Self::Asc => "1",
            Self::Desc => "-1",
            Self::Text => "\"text\"",
            Self::Geo2dSphere => "\"2dsphere\"",
            Self::Hashed => "\"hashed\"",
        }
    }
}

/// Draft state for creating a new index on a collection.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct CreateIndexDraft {
    pub name: Option<String>,
    pub keys: Vec<(String, IndexKeyDir)>,
    pub unique: bool,
    pub sparse: bool,
    pub ttl_seconds: Option<i64>,
    pub partial_filter_json: Option<String>,
}

/// Validates a `CreateIndexDraft` against basic MongoDB constraints and existing indexes.
/// Returns a list of human-readable validation error messages (empty when valid).
pub fn validate_index_draft(draft: &CreateIndexDraft, existing: &[IndexInfo]) -> Vec<String> {
    let mut errors = Vec::new();

    if draft.keys.is_empty() {
        errors.push(tr("At least one index key field is required.").into());
    } else {
        let mut seen = HashSet::new();
        for (field, dir) in &draft.keys {
            let trimmed = field.trim();
            if trimmed.is_empty() {
                errors.push(tr("Index key field name cannot be empty.").into());
            } else if !seen.insert(trimmed.to_string()) {
                errors.push(trf!("Duplicate index key field `{field}`.", field = trimmed));
            }
            if *dir == IndexKeyDir::Hashed && draft.unique {
                errors.push(tr("Unique constraint cannot be combined with a `hashed` index.").into());
            }
        }
    }

    if let Some(raw_name) = draft.name.as_deref() {
        let name = raw_name.trim();
        if !name.is_empty() {
            if name == "_id_" {
                errors.push(tr("Index name `_id_` is reserved by MongoDB.").into());
            } else if existing.iter().any(|idx| idx.name == name) {
                errors.push(trf!("An index named `{name}` already exists.", name = name));
            }
        }
    }

    if let Some(ttl) = draft.ttl_seconds
        && ttl < 0
    {
        errors.push(tr("TTL `expireAfterSeconds` must be non-negative.").into());
    }

    if let Some(raw_filter) = draft.partial_filter_json.as_deref() {
        let trimmed = raw_filter.trim();
        if !trimmed.is_empty() {
            match parse_partial_filter(trimmed) {
                Ok(_) => {}
                Err(e) => errors.push(trf!("Invalid partialFilterExpression: {err}", err = e)),
            }
        }
    }

    errors
}

/// Builds the exact WYSIWYG `db.<coll>.createIndex(...)` MQL statement for `draft`.
pub fn build_create_index_mql(
    coll: &str,
    draft: &CreateIndexDraft,
) -> Result<String, Vec<String>> {
    let errors = validate_index_draft(draft, &[]);
    if !errors.is_empty() {
        return Err(errors);
    }

    let mut keys_parts = Vec::with_capacity(draft.keys.len());
    for (field, dir) in &draft.keys {
        let key_json =
            serde_json::to_string(field.trim()).unwrap_or_else(|_| format!("\"{}\"", field.trim()));
        keys_parts.push(format!("{key_json}:{}", dir.to_mql_token()));
    }
    let keys_json = format!("{{{}}}", keys_parts.join(","));

    let mut opt_parts: Vec<String> = Vec::new();
    if let Some(name) = draft
        .name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let name_json = serde_json::to_string(name).unwrap_or_else(|_| format!("\"{name}\""));
        opt_parts.push(format!("\"name\":{name_json}"));
    }
    if draft.unique {
        opt_parts.push("\"unique\":true".into());
    }
    if draft.sparse {
        opt_parts.push("\"sparse\":true".into());
    }
    if let Some(ttl) = draft.ttl_seconds {
        opt_parts.push(format!("\"expireAfterSeconds\":{ttl}"));
    }
    if let Some(raw_filter) = draft
        .partial_filter_json
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        && let Ok(parsed) = parse_partial_filter(raw_filter)
        && let Ok(compact) = serde_json::to_string(&parsed)
    {
        opt_parts.push(format!("\"partialFilterExpression\":{compact}"));
    }

    let coll_ref = format_mql_collection_ref(coll);
    if opt_parts.is_empty() {
        Ok(format!("{coll_ref}.createIndex({keys_json})"))
    } else {
        Ok(format!(
            "{coll_ref}.createIndex({keys_json},{{{}}})",
            opt_parts.join(",")
        ))
    }
}

/// Builds the exact `db.<coll>.dropIndex("<name>")` MQL statement.
pub fn build_drop_index_mql(coll: &str, name: &str) -> String {
    let name_json = serde_json::to_string(name).unwrap_or_else(|_| format!("\"{name}\""));
    format!("{}.dropIndex({name_json})", format_mql_collection_ref(coll))
}

fn parse_partial_filter(raw: &str) -> Result<JsonValue, String> {
    let normalized = normalize_relaxed_mql_json(raw)?;
    let parsed: JsonValue =
        serde_json::from_str(&normalized).map_err(|e| trf!("JSON parse error: {err}", err = e))?;
    if !parsed.is_object() {
        return Err(tr("must be a JSON object").into());
    }
    Ok(parsed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_empty_keys_duplicate_name_and_negative_ttl() {
        let existing = vec![IndexInfo {
            name: "email_1".into(),
            columns: vec!["email".into()],
            is_unique: true,
            ..Default::default()
        }];

        let bad = CreateIndexDraft {
            name: Some("email_1".into()),
            keys: vec![],
            unique: false,
            sparse: false,
            ttl_seconds: Some(-10),
            partial_filter_json: Some("not-an-object".into()),
        };

        let errs = validate_index_draft(&bad, &existing);
        assert!(errs.len() >= 4, "expected >=4 errors, got: {errs:?}");
    }

    #[test]
    fn builds_exact_create_and_drop_index_mql() {
        let draft = CreateIndexDraft {
            name: None,
            keys: vec![
                ("email".into(), IndexKeyDir::Asc),
                ("createdAt".into(), IndexKeyDir::Desc),
            ],
            unique: true,
            sparse: false,
            ttl_seconds: Some(3600),
            partial_filter_json: None,
        };

        let mql = build_create_index_mql("users", &draft).unwrap();
        assert_eq!(
            mql,
            r#"db.users.createIndex({"email":1,"createdAt":-1},{"unique":true,"expireAfterSeconds":3600})"#
        );

        let drop_mql = build_drop_index_mql("users", "email_1_createdAt_-1");
        assert_eq!(drop_mql, r#"db.users.dropIndex("email_1_createdAt_-1")"#);
    }

    #[test]
    fn escapes_non_identifier_collection_names_and_partial_filter() {
        let draft = CreateIndexDraft {
            name: Some("active_bio".into()),
            keys: vec![("bio".into(), IndexKeyDir::Text)],
            unique: false,
            sparse: true,
            ttl_seconds: None,
            partial_filter_json: Some("{ active: true }".into()),
        };
        let mql = build_create_index_mql("user-profiles", &draft).unwrap();
        assert_eq!(
            mql,
            r#"db.getCollection("user-profiles").createIndex({"bio":"text"},{"name":"active_bio","sparse":true,"partialFilterExpression":{"active":true}})"#
        );
    }
}
