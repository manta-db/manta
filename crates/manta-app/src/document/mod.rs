//! GPUI-free domain models for Document databases (`DataModel::Document`).

pub mod agg;
pub mod bson_view;
pub mod indexes;
pub mod schema;
pub mod table;

use serde::{Deserialize, Serialize};

/// Active sub-tab inside `DocumentView`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DocumentSubTab {
    #[default]
    Documents,
    Indexes,
    Schema,
    Aggregations,
}

/// Display mode for the Documents sub-tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DocumentViewMode {
    #[default]
    Table,
    Tree,
    Json,
}

/// Formats a collection reference for MQL (`db.users` or `db.getCollection("my-coll")`).
pub fn format_mql_collection_ref(coll: &str) -> String {
    let is_simple_ident = !coll.is_empty()
        && !matches!(
            coll,
            "runCommand" | "adminCommand" | "createCollection" | "getCollection" | "getSiblingDB"
        )
        && coll
            .as_bytes()
            .first()
            .is_some_and(|b| b.is_ascii_alphabetic() || *b == b'_' || *b == b'$')
        && coll
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'$');

    if is_simple_ident {
        format!("db.{coll}")
    } else {
        let escaped = serde_json::to_string(coll).unwrap_or_else(|_| format!("\"{coll}\""));
        format!("db.getCollection({escaped})")
    }
}
