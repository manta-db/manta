//! GPUI-free model and validation logic for table-level lifecycle operations
//! (`Rename`, `Truncate`, `Drop`).

use crate::i18n::tr;
use manta_core::connection::{EngineKind, EnvTag, WorktreeKey};
use manta_core::driver::DataModel;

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

    /// Returns `true` when this engine uses [`DataModel::Document`] (collections rather than SQL tables).
    pub fn is_document_model(&self) -> bool {
        self.engine.spec().data_model == DataModel::Document
    }

    /// Validates `input` (new table/collection name for `Rename`, or confirmation text for `Prod`
    /// `Drop`/`Truncate`) and returns an inline message if confirmation is blocked.
    pub fn validation_error(&self, input: &str) -> Option<&'static str> {
        let is_doc = self.is_document_model();
        match self.kind {
            TableOpKind::Rename => {
                let trimmed = input.trim();
                if trimmed.is_empty() {
                    return Some(if is_doc {
                        tr("Enter a collection name.")
                    } else {
                        tr("Enter a table name.")
                    });
                }
                if names_equal(self.engine, trimmed, self.bare_name()) {
                    return Some(if is_doc {
                        tr("Enter a different collection name.")
                    } else {
                        tr("Enter a different table name.")
                    });
                }
                if self.is_duplicate_name(trimmed) {
                    return Some(if is_doc {
                        tr("A collection with that name already exists.")
                    } else {
                        tr("A table with that name already exists.")
                    });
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
                    Some(if is_doc {
                        tr("Type the collection name to confirm.")
                    } else {
                        tr("Type the table name to confirm.")
                    })
                } else {
                    Some(if is_doc {
                        tr("Name does not match the collection name.")
                    } else {
                        tr("Name does not match the table name.")
                    })
                }
            }
        }
    }

    /// Returns `true` when the dialog's confirm action is allowed for `input`.
    pub fn can_confirm(&self, input: &str) -> bool {
        self.validation_error(input).is_none()
    }

    /// Returns the exact dialect SQL/MQL preview for `input`, or `None` when a `Rename`
    /// input is empty.
    pub fn preview_sql(&self, input: &str) -> Option<String> {
        if self.is_document_model() {
            let coll = serde_json::to_string(&self.object)
                .unwrap_or_else(|_| format!("\"{}\"", self.object));
            return match self.kind {
                TableOpKind::Rename => {
                    let trimmed = input.trim();
                    if trimmed.is_empty() {
                        None
                    } else {
                        let next = serde_json::to_string(trimmed)
                            .unwrap_or_else(|_| format!("\"{trimmed}\""));
                        Some(format!("db.getCollection({coll}).renameCollection({next})"))
                    }
                }
                TableOpKind::Truncate => {
                    Some(format!("db.getCollection({coll}).deleteMany({{}})"))
                }
                TableOpKind::Drop => Some(format!("db.getCollection({coll}).drop()")),
            };
        }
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
            let same_scope = match (
                self.engine.spec().uses_schema_namespace,
                my_schema,
                existing_schema,
            ) {
                (true, Some(mine), Some(theirs)) => names_equal(self.engine, mine, theirs),
                _ => true,
            };
            same_scope && names_equal(self.engine, existing_bare, candidate)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key() -> WorktreeKey {
        WorktreeKey::new("conn-1", "app_db")
    }

    #[test]
    fn preview_sql_supports_mssql_clickhouse_postgres_and_sqlite_via_spec() {
        // Bare MsSql (schema-qualified dbo.orders is tested in Task 5 after grid::split_object_ref migration).
        let ms_rename = TableOpState::new(
            TableOpKind::Rename,
            EngineKind::MsSql,
            EnvTag::Local,
            key(),
            "orders",
            vec!["orders".into()],
        );
        assert_eq!(
            ms_rename.preview_sql("invoices").as_deref(),
            Some("ALTER TABLE [orders] RENAME TO [invoices];")
        );
        let ms_drop = TableOpState::new(
            TableOpKind::Drop,
            EngineKind::MsSql,
            EnvTag::Local,
            key(),
            "orders",
            vec![],
        );
        assert_eq!(ms_drop.preview_sql("").as_deref(), Some("DROP TABLE [orders];"));
        let ms_truncate = TableOpState::new(
            TableOpKind::Truncate,
            EngineKind::MsSql,
            EnvTag::Local,
            key(),
            "orders",
            vec![],
        );
        assert_eq!(
            ms_truncate.preview_sql("").as_deref(),
            Some("TRUNCATE TABLE [orders];")
        );

        // ClickHouse backtick quoting.
        let ch_rename = TableOpState::new(
            TableOpKind::Rename,
            EngineKind::ClickHouse,
            EnvTag::Local,
            key(),
            "events",
            vec!["events".into()],
        );
        assert_eq!(
            ch_rename.preview_sql("logs").as_deref(),
            Some("ALTER TABLE `events` RENAME TO `logs`;")
        );
        let ch_drop = TableOpState::new(
            TableOpKind::Drop,
            EngineKind::ClickHouse,
            EnvTag::Local,
            key(),
            "events",
            vec![],
        );
        assert_eq!(ch_drop.preview_sql("").as_deref(), Some("DROP TABLE `events`;"));
        let ch_truncate = TableOpState::new(
            TableOpKind::Truncate,
            EngineKind::ClickHouse,
            EnvTag::Local,
            key(),
            "events",
            vec![],
        );
        assert_eq!(
            ch_truncate.preview_sql("").as_deref(),
            Some("TRUNCATE TABLE `events`;")
        );

        // Postgres qualified.
        let pg_rename = TableOpState::new(
            TableOpKind::Rename,
            EngineKind::Postgres,
            EnvTag::Local,
            key(),
            "public.users",
            vec!["public.users".into()],
        );
        assert_eq!(
            pg_rename.preview_sql("members").as_deref(),
            Some("ALTER TABLE \"public\".\"users\" RENAME TO \"members\";")
        );
        let pg_drop = TableOpState::new(
            TableOpKind::Drop,
            EngineKind::Postgres,
            EnvTag::Local,
            key(),
            "public.users",
            vec![],
        );
        assert_eq!(
            pg_drop.preview_sql("").as_deref(),
            Some("DROP TABLE \"public\".\"users\";")
        );
        let pg_truncate = TableOpState::new(
            TableOpKind::Truncate,
            EngineKind::Postgres,
            EnvTag::Local,
            key(),
            "public.users",
            vec![],
        );
        assert_eq!(
            pg_truncate.preview_sql("").as_deref(),
            Some("TRUNCATE TABLE \"public\".\"users\";")
        );

        // SQLite truncate falls back to DELETE FROM because supports_truncate == false.
        let sq_truncate = TableOpState::new(
            TableOpKind::Truncate,
            EngineKind::Sqlite,
            EnvTag::Local,
            key(),
            "orders",
            vec![],
        );
        assert_eq!(
            sq_truncate.preview_sql("").as_deref(),
            Some("DELETE FROM \"orders\";")
        );
    }

    #[test]
    fn mssql_schema_qualified_dbo_orders_rename_drop_truncate() {
        let ms_rename = TableOpState::new(
            TableOpKind::Rename,
            EngineKind::MsSql,
            EnvTag::Local,
            key(),
            "dbo.orders",
            vec!["dbo.orders".into(), "sales.orders_v2".into()],
        );
        assert_eq!(ms_rename.bare_name(), "orders");
        assert_eq!(ms_rename.renamed_object_ref("orders_v2"), "dbo.orders_v2");
        assert!(ms_rename.can_confirm("orders_v2"));
        assert_eq!(
            ms_rename.preview_sql("orders_v2").as_deref(),
            Some("ALTER TABLE [dbo].[orders] RENAME TO [orders_v2];")
        );

        let ms_drop = TableOpState::new(
            TableOpKind::Drop,
            EngineKind::MsSql,
            EnvTag::Prod,
            key(),
            "dbo.orders",
            vec![],
        );
        assert!(ms_drop.validation_error("dbo.orders").is_some());
        assert!(ms_drop.can_confirm("orders"));
        assert_eq!(
            ms_drop.preview_sql("").as_deref(),
            Some("DROP TABLE [dbo].[orders];")
        );

        let ms_truncate = TableOpState::new(
            TableOpKind::Truncate,
            EngineKind::MsSql,
            EnvTag::Local,
            key(),
            "dbo.orders",
            vec![],
        );
        assert_eq!(
            ms_truncate.preview_sql("").as_deref(),
            Some("TRUNCATE TABLE [dbo].[orders];")
        );
    }
}
