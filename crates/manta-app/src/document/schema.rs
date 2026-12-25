//! Recursive `$sample` BSON schema analyzer and 1-click filter builder.

use std::collections::{BTreeMap, HashMap};

use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;

use crate::document::bson_view::{
    BsonDisplayKind, classify_extjson, extract_date_millis, format_bson_badge,
};

/// Maximum nesting depth inspected during schema sampling.
pub const MAX_SCHEMA_DEPTH: usize = 6;

const MAX_SAMPLE_VALUES: usize = 5;

/// Share of a single BSON type observed for a field path.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TypeShare {
    pub kind: BsonDisplayKind,
    pub count: usize,
    pub pct: f64,
}

/// Aggregated schema statistics for a single field path.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FieldSchemaStat {
    pub path: String,
    pub depth: usize,
    pub present_count: usize,
    pub coverage_pct: f64,
    pub types: Vec<TypeShare>,
    pub mixed_types: bool,
    pub sample_values: Vec<String>,
    pub min_value: Option<String>,
    pub max_value: Option<String>,
}

/// Complete schema sampling summary for a collection.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct SchemaAnalysis {
    pub sample_size: usize,
    pub fields: Vec<FieldSchemaStat>,
    pub field_names: Vec<String>,
}

#[derive(Default)]
struct FieldAcc {
    depth: usize,
    present_count: usize,
    last_doc_idx: Option<usize>,
    type_counts: BTreeMap<BsonDisplayKind, usize>,
    sample_values: Vec<String>,
    min_ord: Option<(f64, String)>,
    max_ord: Option<(f64, String)>,
}

impl FieldAcc {
    fn record(&mut self, doc_idx: usize, depth: usize, val: &JsonValue) -> BsonDisplayKind {
        self.depth = depth;
        if self.last_doc_idx != Some(doc_idx) {
            self.last_doc_idx = Some(doc_idx);
            self.present_count += 1;
        }
        let (kind, display) = format_bson_badge(val);
        *self.type_counts.entry(kind).or_insert(0) += 1;

        if self.sample_values.len() < MAX_SAMPLE_VALUES
            && !self.sample_values.iter().any(|s| s == &display)
        {
            self.sample_values.push(display.clone());
        }

        if let Some(ord) = extract_comparable_key(kind, val) {
            match &self.min_ord {
                None => self.min_ord = Some((ord, display.clone())),
                Some((cur, _)) if ord < *cur => self.min_ord = Some((ord, display.clone())),
                _ => {}
            }
            match &self.max_ord {
                None => self.max_ord = Some((ord, display)),
                Some((cur, _)) if ord > *cur => self.max_ord = Some((ord, display)),
                _ => {}
            }
        }

        kind
    }
}

fn extract_comparable_key(kind: BsonDisplayKind, val: &JsonValue) -> Option<f64> {
    match kind {
        BsonDisplayKind::Int32 => val
            .get("$numberInt")
            .and_then(JsonValue::as_str)
            .and_then(|s| s.parse::<f64>().ok())
            .or_else(|| val.as_f64()),
        BsonDisplayKind::Int64 => val
            .get("$numberLong")
            .and_then(JsonValue::as_str)
            .and_then(|s| s.parse::<f64>().ok())
            .or_else(|| val.as_f64()),
        BsonDisplayKind::Double => val
            .get("$numberDouble")
            .and_then(JsonValue::as_str)
            .and_then(|s| s.parse::<f64>().ok())
            .or_else(|| val.as_f64())
            .filter(|f| f.is_finite()),
        BsonDisplayKind::Decimal128 => val
            .get("$numberDecimal")
            .and_then(JsonValue::as_str)
            .and_then(|s| s.parse::<f64>().ok())
            .filter(|f| f.is_finite()),
        BsonDisplayKind::Date => extract_date_millis(val).map(|ms| ms as f64),
        _ => None,
    }
}

/// Recursively analyzes sampled BSON Extended JSON documents up to [`MAX_SCHEMA_DEPTH`].
pub fn analyze_documents(docs: &[JsonValue]) -> SchemaAnalysis {
    if docs.is_empty() {
        return SchemaAnalysis::default();
    }

    let mut accs: HashMap<String, FieldAcc> = HashMap::new();
    for (doc_idx, doc) in docs.iter().enumerate() {
        if let Some(obj) = doc.as_object() {
            walk_object(doc_idx, "", 1, obj, &mut accs);
        }
    }

    let sample_size = docs.len();
    let mut fields: Vec<FieldSchemaStat> = accs
        .into_iter()
        .map(|(path, acc)| {
            let total_obs: usize = acc.type_counts.values().sum();
            let mut types: Vec<TypeShare> = acc
                .type_counts
                .into_iter()
                .map(|(kind, count)| TypeShare {
                    kind,
                    count,
                    pct: if total_obs > 0 {
                        (count as f64 / total_obs as f64) * 100.0
                    } else {
                        0.0
                    },
                })
                .collect();
            types.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.kind.cmp(&b.kind)));

            let mixed_types = types.len() > 1;
            FieldSchemaStat {
                path,
                depth: acc.depth,
                present_count: acc.present_count,
                coverage_pct: (acc.present_count as f64 / sample_size as f64) * 100.0,
                types,
                mixed_types,
                sample_values: acc.sample_values,
                min_value: acc.min_ord.map(|(_, s)| s),
                max_value: acc.max_ord.map(|(_, s)| s),
            }
        })
        .collect();

    fields.sort_by(|a, b| {
        let a_is_id = a.path == "_id";
        let b_is_id = b.path == "_id";
        b_is_id.cmp(&a_is_id).then_with(|| a.path.cmp(&b.path))
    });

    let field_names = fields.iter().map(|f| f.path.clone()).collect();
    SchemaAnalysis {
        sample_size,
        fields,
        field_names,
    }
}

fn walk_object(
    doc_idx: usize,
    prefix: &str,
    depth: usize,
    obj: &serde_json::Map<String, JsonValue>,
    accs: &mut HashMap<String, FieldAcc>,
) {
    if depth > MAX_SCHEMA_DEPTH {
        return;
    }

    for (key, val) in obj {
        let path = if prefix.is_empty() {
            key.clone()
        } else {
            format!("{prefix}.{key}")
        };
        let kind = accs
            .entry(path.clone())
            .or_default()
            .record(doc_idx, depth, val);

        if depth < MAX_SCHEMA_DEPTH {
            match kind {
                BsonDisplayKind::Object => {
                    if let Some(child_obj) = val.as_object() {
                        walk_object(doc_idx, &path, depth + 1, child_obj, accs);
                    }
                }
                BsonDisplayKind::Array => {
                    if let Some(items) = val.as_array() {
                        for item in items {
                            if classify_extjson(item) == BsonDisplayKind::Object
                                && let Some(item_obj) = item.as_object()
                            {
                                walk_object(doc_idx, &path, depth + 1, item_obj, accs);
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }
}

/// Builds a 1-click MongoDB filter JSON string for `path` (exact match when `sample_value` is
/// provided, or `{"<path>":{"$exists":true}}` when `None`).
pub fn build_field_filter_json(path: &str, sample_value: Option<&JsonValue>) -> String {
    let key = serde_json::to_string(path).unwrap_or_else(|_| format!("\"{path}\""));
    match sample_value {
        Some(val) => {
            let val_json = serde_json::to_string(val).unwrap_or_else(|_| "null".into());
            format!("{{{key}:{val_json}}}")
        }
        None => format!("{{{key}:{{\"$exists\":true}}}}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn empty_collection_returns_empty_analysis() {
        let res = analyze_documents(&[]);
        assert_eq!(res.sample_size, 0);
        assert!(res.fields.is_empty());
        assert!(res.field_names.is_empty());
    }

    #[test]
    fn deep_10_level_doc_is_capped_at_max_schema_depth() {
        let mut doc = json!({"leaf": "deep"});
        for level in (1..=10).rev() {
            doc = json!({ format!("l{level}"): doc });
        }

        let res = analyze_documents(&[doc]);
        assert_eq!(res.sample_size, 1);
        assert!(
            res.fields.iter().all(|f| f.depth <= MAX_SCHEMA_DEPTH),
            "found field exceeding MAX_SCHEMA_DEPTH: {:?}",
            res.fields
        );
        assert!(res.fields.iter().any(|f| f.path == "l1.l2.l3.l4.l5.l6"));
        assert!(!res.fields.iter().any(|f| f.path.contains("l7")));
    }

    #[test]
    fn detects_mixed_types_percentages_and_mixed_arrays() {
        let docs = vec![
            json!({"_id": {"$oid": "507f1f77bcf86cd799439011"}, "code": "A1", "tags": ["x", 1, null], "score": {"$numberInt": "10"}}),
            json!({"_id": {"$oid": "507f1f77bcf86cd799439012"}, "code": {"$numberInt": "42"}, "tags": [{"k": "v"}], "score": {"$numberInt": "99"}}),
            json!({"_id": {"$oid": "507f1f77bcf86cd799439013"}, "code": "B2", "score": {"$numberInt": "50"}}),
            json!({"_id": {"$oid": "507f1f77bcf86cd799439014"}}),
        ];

        let res = analyze_documents(&docs);
        assert_eq!(res.sample_size, 4);
        assert_eq!(res.fields[0].path, "_id");

        let code = res.fields.iter().find(|f| f.path == "code").unwrap();
        assert_eq!(code.present_count, 3);
        assert!((code.coverage_pct - 75.0).abs() < 0.01);
        assert!(code.mixed_types);
        let str_share = code
            .types
            .iter()
            .find(|t| t.kind == BsonDisplayKind::String)
            .unwrap();
        assert_eq!(str_share.count, 2);
        assert!((str_share.pct - (200.0 / 3.0)).abs() < 0.1);
        let i32_share = code
            .types
            .iter()
            .find(|t| t.kind == BsonDisplayKind::Int32)
            .unwrap();
        assert_eq!(i32_share.count, 1);

        let score = res.fields.iter().find(|f| f.path == "score").unwrap();
        assert_eq!(score.min_value.as_deref(), Some("10"));
        assert_eq!(score.max_value.as_deref(), Some("99"));

        // Subdocument inside array of mixed elements is traversed safely
        assert!(res.fields.iter().any(|f| f.path == "tags.k"));
    }

    #[test]
    fn builds_field_filter_json_for_value_and_exists() {
        assert_eq!(
            build_field_filter_json("status", Some(&json!("active"))),
            r#"{"status":"active"}"#
        );
        assert_eq!(
            build_field_filter_json("profile.email", None),
            r#"{"profile.email":{"$exists":true}}"#
        );
    }
}
