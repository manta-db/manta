//! Aggregation pipeline builder model, starter templates, preview synthesis, and safety gate.

use crate::i18n::tr;
use crate::trf;
use manta_core::classifier::mql_relax::normalize_relaxed_mql_json;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value as JsonValue};

use crate::document::format_mql_collection_ref;

/// One editable stage in an aggregation pipeline.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StageDraft {
    pub id: u64,
    pub operator: String,
    pub body_json: String,
    pub enabled: bool,
    pub comment: String,
}

/// Starter templates for the 14 common MongoDB aggregation stages.
pub const AGG_STAGE_TEMPLATES: &[(&str, &str)] = &[
    ("$match", "{\n  \"status\": \"active\"\n}"),
    ("$project", "{\n  \"_id\": 1\n}"),
    (
        "$group",
        "{\n  \"_id\": \"$category\",\n  \"count\": { \"$sum\": 1 }\n}",
    ),
    ("$sort", "{\n  \"_id\": -1\n}"),
    ("$limit", "20"),
    ("$skip", "0"),
    ("$unwind", "\"$items\""),
    (
        "$lookup",
        "{\n  \"from\": \"other_collection\",\n  \"localField\": \"_id\",\n  \"foreignField\": \"ref_id\",\n  \"as\": \"joined\"\n}",
    ),
    ("$addFields", "{\n  \"computed\": true\n}"),
    ("$count", "\"total\""),
    (
        "$facet",
        "{\n  \"byCategory\": [\n    { \"$group\": { \"_id\": \"$category\", \"count\": { \"$sum\": 1 } } }\n  ]\n}",
    ),
    ("$sample", "{\n  \"size\": 20\n}"),
    ("$out", "\"output_collection\""),
    ("$merge", "{\n  \"into\": \"target_collection\"\n}"),
];

/// Mutable state for the Aggregation Pipeline Builder.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PipelineState {
    pub stages: Vec<StageDraft>,
    next_id: u64,
}

impl PipelineState {
    pub fn new() -> Self {
        Self::default()
    }

    fn alloc_id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    /// Appends a new enabled stage initialized from [`AGG_STAGE_TEMPLATES`] (or `{}` for custom ops).
    pub fn add_stage(&mut self, operator: &str) -> u64 {
        let id = self.alloc_id();
        let body_json = AGG_STAGE_TEMPLATES
            .iter()
            .find(|(op, _)| *op == operator)
            .map(|(_, body)| (*body).to_string())
            .unwrap_or_else(|| "{}".to_string());
        self.stages.push(StageDraft {
            id,
            operator: operator.to_string(),
            body_json,
            enabled: true,
            comment: String::new(),
        });
        id
    }

    /// Duplicates the stage at `idx` immediately after it, returning the new stage id.
    pub fn duplicate_stage(&mut self, idx: usize) -> Option<u64> {
        let mut cloned = self.stages.get(idx)?.clone();
        let id = self.alloc_id();
        cloned.id = id;
        self.stages.insert(idx + 1, cloned);
        Some(id)
    }

    /// Removes and returns the stage at `idx`.
    pub fn remove_stage(&mut self, idx: usize) -> Option<StageDraft> {
        if idx < self.stages.len() {
            Some(self.stages.remove(idx))
        } else {
            None
        }
    }

    /// Moves a stage from `from` to `to`. Returns `true` if moved.
    pub fn move_stage(&mut self, from: usize, to: usize) -> bool {
        if from >= self.stages.len() || to >= self.stages.len() {
            return false;
        }
        if from != to {
            let stage = self.stages.remove(from);
            self.stages.insert(to, stage);
        }
        true
    }

    /// Toggles `enabled` on stage `idx` and returns the new value.
    pub fn toggle_stage(&mut self, idx: usize) -> Option<bool> {
        let stage = self.stages.get_mut(idx)?;
        stage.enabled = !stage.enabled;
        Some(stage.enabled)
    }

    /// Parses a JSON (or relaxed MQL JSON) pipeline array `[ { "$match": ... }, ... ]` into stages.
    pub fn import_json(&mut self, raw: &str) -> Result<usize, String> {
        let normalized = normalize_relaxed_mql_json(raw.trim())?;
        let parsed: JsonValue = serde_json::from_str(&normalized)
            .map_err(|e| trf!("invalid pipeline JSON: {err}", err = e))?;
        let arr = parsed
            .as_array()
            .ok_or_else(|| tr("aggregation pipeline must be a JSON array `[...]`").to_string())?;

        let mut new_stages = Vec::with_capacity(arr.len());
        for (idx, item) in arr.iter().enumerate() {
            let obj = item.as_object().ok_or_else(|| {
                trf!("stage #{n} must be a JSON object with a single `$operator` key", n = idx)
            })?;
            if obj.len() != 1 {
                return Err(trf!("stage #{n} must have exactly one operator key, found {count}", n = idx, count = obj.len()));
            }
            let (op, body) = obj.iter().next().expect("checked len == 1");
            if !op.starts_with('$') {
                return Err(trf!("stage #{n} operator `{op}` must start with `$`", n = idx, op = op));
            }
            let body_json = serde_json::to_string_pretty(body)
                .map_err(|e| trf!("failed to format stage #{n}: {err}", n = idx, err = e))?;
            let id = self.alloc_id();
            new_stages.push(StageDraft {
                id,
                operator: op.clone(),
                body_json,
                enabled: true,
                comment: String::new(),
            });
        }

        let count = new_stages.len();
        self.stages = new_stages;
        Ok(count)
    }

    /// Exports all enabled stages as a pretty-printed JSON pipeline array.
    pub fn export_json(&self) -> Result<String, String> {
        let arr = self.build_enabled_stage_values()?;
        serde_json::to_string_pretty(&JsonValue::Array(arr))
            .map_err(|e| trf!("failed to serialize pipeline: {err}", err = e))
    }

    /// Returns `true` if any **enabled** stage writes to a collection (`$out` or `$merge`).
    pub fn has_write_stage(&self) -> bool {
        self.stages
            .iter()
            .any(|s| s.enabled && is_write_stage_op(&s.operator))
    }

    /// Synthesizes a safe read-only preview pipeline array up to stage `idx` (inclusive),
    /// stopping before any `$out` / `$merge` write stage and appending `{"$limit": preview_cap}`.
    ///
    /// Returns `Ok(None)` when no enabled non-write stages precede `idx`.
    pub fn preview_pipeline_up_to(
        &self,
        idx: usize,
        preview_cap: usize,
    ) -> Result<Option<String>, String> {
        let limit_count = idx.saturating_add(1).min(self.stages.len());
        let mut preview_stages = Vec::new();

        for (i, stage) in self.stages.iter().take(limit_count).enumerate() {
            if !stage.enabled {
                continue;
            }
            if is_write_stage_op(&stage.operator) {
                break;
            }
            preview_stages.push(parse_stage_value(i, stage)?);
        }

        if preview_stages.is_empty() {
            return Ok(None);
        }

        preview_stages.push(serde_json::json!({ "$limit": preview_cap.max(1) }));
        let json = serde_json::to_string(&JsonValue::Array(preview_stages))
            .map_err(|e| trf!("failed to serialize preview pipeline: {err}", err = e))?;
        Ok(Some(json))
    }

    /// Builds the full `db.<coll>.aggregate([...])` MQL statement for all enabled stages.
    pub fn full_pipeline_mql(&self, coll: &str) -> Result<String, String> {
        let arr = self.build_enabled_stage_values()?;
        let arr_json = serde_json::to_string(&JsonValue::Array(arr))
            .map_err(|e| trf!("failed to serialize pipeline: {err}", err = e))?;
        Ok(format!(
            "{}.aggregate({arr_json})",
            format_mql_collection_ref(coll)
        ))
    }

    fn build_enabled_stage_values(&self) -> Result<Vec<JsonValue>, String> {
        let mut out = Vec::new();
        for (i, stage) in self.stages.iter().enumerate() {
            if !stage.enabled {
                continue;
            }
            out.push(parse_stage_value(i, stage)?);
        }
        Ok(out)
    }
}

fn is_write_stage_op(op: &str) -> bool {
    matches!(op.trim(), "$out" | "$merge")
}

fn parse_stage_value(idx: usize, stage: &StageDraft) -> Result<JsonValue, String> {
    let op = stage.operator.trim();
    if !op.starts_with('$') {
        return Err(trf!("stage #{n} operator `{op}` must start with `$`", n = idx + 1, op = op));
    }
    let normalized = normalize_relaxed_mql_json(stage.body_json.trim())
        .map_err(|e| trf!("stage #{n} (`{op}`): {err}", n = idx + 1, op = op, err = e))?;
    let body: JsonValue = serde_json::from_str(&normalized)
        .map_err(|e| trf!("stage #{n} (`{op}`): invalid JSON: {err}", n = idx + 1, op = op, err = e))?;
    let mut obj = Map::new();
    obj.insert(op.to_string(), body);
    Ok(JsonValue::Object(obj))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_stops_before_write_stages_and_appends_limit() {
        let mut pipe = PipelineState::new();
        pipe.import_json(
            r#"[
                { "$match": { "active": true } },
                { "$sort": { "createdAt": -1 } },
                { "$out": "active_users" }
            ]"#,
        )
        .unwrap();

        assert!(pipe.has_write_stage());

        let preview = pipe
            .preview_pipeline_up_to(2, 20)
            .unwrap()
            .expect("preview should include stages before $out");
        let parsed: serde_json::Value = serde_json::from_str(&preview).unwrap();
        let arr = parsed.as_array().unwrap();
        assert_eq!(arr.len(), 3);
        assert!(arr[0].get("$match").is_some());
        assert!(arr[1].get("$sort").is_some());
        assert_eq!(arr[2], serde_json::json!({"$limit": 20}));
        assert!(!preview.contains("$out"));

        // When a write stage is disabled, has_write_stage() is false
        pipe.toggle_stage(2);
        assert!(!pipe.has_write_stage());
    }

    #[test]
    fn preview_returns_none_when_first_stage_is_merge() {
        let mut pipe = PipelineState::new();
        pipe.add_stage("$merge");
        assert!(pipe.has_write_stage());
        assert_eq!(pipe.preview_pipeline_up_to(0, 10).unwrap(), None);
    }

    #[test]
    fn import_export_reorder_toggle_and_full_mql() {
        assert_eq!(AGG_STAGE_TEMPLATES.len(), 14);

        let mut pipe = PipelineState::new();
        let count = pipe
            .import_json(r#"[{ $match: { status: 'open' } }, { $limit: 10 }]"#)
            .unwrap();
        assert_eq!(count, 2);
        assert!(!pipe.has_write_stage());

        pipe.duplicate_stage(0);
        assert_eq!(pipe.stages.len(), 3);
        pipe.toggle_stage(1);
        assert!(!pipe.stages[1].enabled);
        assert!(pipe.move_stage(2, 0));
        assert_eq!(pipe.stages[0].operator, "$limit");

        let mql = pipe.full_pipeline_mql("orders").unwrap();
        assert!(mql.starts_with("db.orders.aggregate(["));
        assert!(pipe.export_json().is_ok());

        let removed = pipe.remove_stage(1).unwrap();
        assert_eq!(removed.operator, "$match");
        assert_eq!(pipe.stages.len(), 2);
    }
}
