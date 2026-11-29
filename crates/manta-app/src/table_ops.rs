//! GPUI-free model and validation logic for table-level lifecycle operations
//! (`Rename`, `Truncate`, `Drop`).

use manta_core::connection::{EngineKind, EnvTag, WorktreeKey};

use crate::grid::{object_ref, split_object_ref};
use crate::schema_edit::ddl::{
    build_drop_table_sql, build_rename_table_sql, build_truncate_table_sql,
};
use crate::schema_edit::names_equal;

/// Table-level lifecycle action presented in the table confirmation dialog.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TableOpKind {
    Rename,
    Truncate,
    Drop,
}

/// Pure-Rust state and validation rules for a table lifecycle dialog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TableOpState {
    pub kind: TableOpKind,
    pub engine: EngineKind,
    pub env_tag: EnvTag,
    pub key: WorktreeKey,
    pub object: String,
    pub existing_names: Vec<String>,
}

impl TableOpState {
    /// Creates a new table operation state for `object` in worktree `key`.
    pub fn new(
        kind: TableOpKind,
        engine: EngineKind,
        env_tag: EnvTag,
        key: WorktreeKey,
        object: impl Into<String>,
        existing_names: Vec<String>,
    ) -> Self {
        Self {
            kind,
            engine,
            env_tag,
            key,
            object: object.into(),
            existing_names,
        }
    }

    /// Returns the unqualified table name (stripping any PostgreSQL `schema.` prefix).
    pub fn bare_name(&self) -> &str {
        split_object_ref(self.engine, &self.object).1
    }

    /// Returns `true` when the user must type the exact bare table name to confirm
    /// (`Drop` and `Truncate` on [`EnvTag::Prod`]).
    pub fn requires_name_confirm(&self) -> bool {
        self.env_tag == EnvTag::Prod && self.kind != TableOpKind::Rename
    }

    /// Validates `input` (new table name for `Rename`, or confirmation text for `Prod`
    /// `Drop`/`Truncate`) and returns an inline message if confirmation is blocked.
    pub fn validation_error(&self, input: &str) -> Option<&'static str> {
        match self.kind {
            TableOpKind::Rename => {
                let trimmed = input.trim();
                if trimmed.is_empty() {
                    return Some("Enter a table name.");
                }
                if names_equal(self.engine, trimmed, self.bare_name()) {
                    return Some("Enter a different table name.");
                }
                if self.is_duplicate_name(trimmed) {
                    return Some("A table with that name already exists.");
                }
                None
            }
            TableOpKind::Truncate | TableOpKind::Drop => {
                if !self.requires_name_confirm() {
                    return None;
                }
                let trimmed = input.trim();
                if trimmed == self.bare_name() {
                    None
                } else if trimmed.is_empty() {
                    Some("Type the table name to confirm.")
                } else {
                    Some("Name does not match the table name.")
                }
            }
        }
    }

    /// Returns `true` when the dialog's confirm action is allowed for `input`.
    pub fn can_confirm(&self, input: &str) -> bool {
        self.validation_error(input).is_none()
    }

    /// Returns the exact dialect SQL preview for `input`, or `None` when a `Rename`
    /// input is empty.
    pub fn preview_sql(&self, input: &str) -> Option<String> {
        match self.kind {
            TableOpKind::Rename => {
                let trimmed = input.trim();
                if trimmed.is_empty() {
                    None
                } else {
                    Some(build_rename_table_sql(self.engine, &self.object, trimmed))
                }
            }
            TableOpKind::Truncate => Some(build_truncate_table_sql(self.engine, &self.object)),
            TableOpKind::Drop => Some(build_drop_table_sql(self.engine, &self.object)),
        }
    }

    /// Builds the new `object_ref` after renaming to `new_name`, preserving any PostgreSQL
    /// schema prefix.
    pub fn renamed_object_ref(&self, new_name: &str) -> String {
        let (schema, _) = split_object_ref(self.engine, &self.object);
        object_ref(self.engine, schema, new_name.trim())
    }

    fn is_duplicate_name(&self, candidate: &str) -> bool {
        let (my_schema, _) = split_object_ref(self.engine, &self.object);
        self.existing_names.iter().any(|existing| {
            let (existing_schema, existing_bare) =
                split_object_ref(self.engine, existing.trim());
            let same_scope = match (self.engine, my_schema, existing_schema) {
                (EngineKind::Postgres, Some(mine), Some(theirs)) => mine == theirs,
                _ => true,
            };
            same_scope && names_equal(self.engine, existing_bare, candidate)
        })
    }
}
