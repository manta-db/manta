//! SQLite DDL dialect implementation.

use crate::i18n::tr;
use manta_core::connection::EngineKind;
use manta_core::engine_spec::DdlSyncGroup;
use manta_drivers::sql_util::quote_ident;

use super::{
    DdlDialect, NOTE_TRANSACTIONAL, SecondaryIndexPlacement, compile_create_table_with,
    compile_dialect_schema_sync, create_index_stmt, format_add_column_clause,
    push_rename_column_stmts, table_ident,
};
use crate::compare::schema_diff::SchemaDiff;
use crate::compare::schema_sql::CompiledSyncScript;
use crate::schema_edit::{ColumnDraft, SchemaCapabilities, SchemaEditorState};

pub struct SqliteDdl;

pub(crate) static SQLITE_DDL: SqliteDdl = SqliteDdl;

fn format_create_column_line(
    engine: EngineKind,
    col: &ColumnDraft,
    inline_auto_pk: bool,
) -> String {
    let name_q = quote_ident(engine, col.name.trim());
    if inline_auto_pk {
        return format!("{name_q} INTEGER PRIMARY KEY AUTOINCREMENT");
    }
    super::format_default_create_column_line(engine, col)
}

const TYPE_PRESETS: &[&str] = &["INTEGER", "TEXT", "REAL", "BLOB", "NUMERIC"];

impl DdlDialect for SqliteDdl {
    fn sync_group(&self) -> Option<DdlSyncGroup> {
        Some(DdlSyncGroup::Sqlite)
    }

    fn schema_capabilities(&self, is_create: bool) -> SchemaCapabilities {
        if is_create {
            SchemaCapabilities {
                can_add_column: true,
                can_rename_column: true,
                can_drop_column: true,
                can_alter_column_def: true,
                can_edit_pk: true,
                can_edit_auto: true,
                can_alter_indexes: true,
                can_alter_foreign_keys: true,
            }
        } else {
            SchemaCapabilities {
                can_add_column: true,
                can_rename_column: true,
                can_drop_column: true,
                can_alter_column_def: false,
                can_edit_pk: false,
                can_edit_auto: false,
                can_alter_indexes: true,
                can_alter_foreign_keys: false,
            }
        }
    }

    fn type_presets(&self) -> &'static [&'static str] {
        TYPE_PRESETS
    }

    fn transactional_ddl(&self) -> bool {
        true
    }

    fn ddl_note(&self) -> &'static str {
        tr(NOTE_TRANSACTIONAL)
    }

    fn default_pk_type(&self) -> &'static str {
        "INTEGER"
    }

    fn is_integer_type(&self, data_type: &str) -> bool {
        data_type.trim().eq_ignore_ascii_case("integer")
    }

    fn clears_auto_when_pk_unchecked(&self) -> bool {
        true
    }

    fn auto_increment_lock_reason(
        &self,
        is_pk: bool,
        pk_count: usize,
        data_type: &str,
    ) -> Option<&'static str> {
        if is_pk && pk_count == 1 && self.is_integer_type(data_type) {
            None
        } else {
            Some(tr("SQLite AUTOINCREMENT requires a single INTEGER PRIMARY KEY column"))
        }
    }

    fn is_engine_managed_index(&self, name: &str) -> bool {
        name.trim()
            .as_bytes()
            .get(..17)
            .is_some_and(|b| b.eq_ignore_ascii_case(b"sqlite_autoindex_"))
    }

    fn add_not_null_without_default_reason(&self) -> Option<&'static str> {
        Some(tr("SQLite ADD COLUMN with NOT NULL requires a DEFAULT value."))
    }

    fn alter_limitation_banner(&self) -> Option<&'static str> {
        Some(tr("SQLite supports adding, renaming, and dropping columns & indexes natively."))
    }

    fn alter_column_def_locked_reason(&self) -> Option<&'static str> {
        Some(tr("SQLite cannot alter column definitions natively — use Open Query"))
    }

    fn alter_column_def_unsupported_reason(&self) -> Option<&'static str> {
        Some(tr("SQLite does not support ALTER COLUMN on existing tables"))
    }

    fn alter_fk_locked_reason(&self) -> Option<&'static str> {
        Some(tr("SQLite cannot alter foreign keys via ALTER TABLE"))
    }

    fn alter_fk_unsupported_reason(&self) -> Option<&'static str> {
        Some(tr("SQLite does not support adding or dropping foreign keys on existing tables"))
    }

    fn supports_create_or_replace_view(&self) -> bool {
        false
    }

    fn build_create_table(
        &self,
        state: &SchemaEditorState,
        fallback_name: Option<&str>,
    ) -> Vec<String> {
        compile_create_table_with(
            self,
            state,
            fallback_name,
            true,
            SecondaryIndexPlacement::SeparateStatements,
            format_create_column_line,
        )
    }

    fn build_alter_table(&self, state: &SchemaEditorState) -> Vec<String> {
        let engine = state.engine;
        let table_sql = table_ident(engine, state.schema_name(), state.table_name());
        let mut statements = Vec::new();

        // 1. DROP INDEX (before DROP COLUMN in case an index references a dropped column).
        for idx in state
            .indexes
            .iter()
            .filter(|i| i.dropped && i.original.is_some() && !i.is_primary && !i.is_immutable)
        {
            let name = idx
                .original
                .as_ref()
                .map(|o| o.name.trim())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| idx.name.trim());
            if !self.is_engine_managed_index(name) {
                statements.push(format!("DROP INDEX {};", quote_ident(engine, name)));
            }
        }

        // 2. RENAME COLUMN
        push_rename_column_stmts(engine, &table_sql, state, &mut statements);

        // 3. ADD COLUMN
        for col in state
            .columns
            .iter()
            .filter(|c| !c.dropped && c.original.is_none())
        {
            let clause = format_add_column_clause(engine, col);
            statements.push(format!("ALTER TABLE {table_sql} {clause};"));
        }

        // 4. DROP COLUMN
        for col in state.columns.iter().filter(|c| c.dropped) {
            if let Some(orig) = &col.original {
                statements.push(format!(
                    "ALTER TABLE {table_sql} DROP COLUMN {};",
                    quote_ident(engine, orig.name.trim())
                ));
            }
        }

        // 5. CREATE [UNIQUE] INDEX
        for idx in state
            .indexes
            .iter()
            .filter(|i| !i.dropped && i.original.is_none())
        {
            statements.push(create_index_stmt(engine, &table_sql, idx, &idx.columns));
        }

        statements
    }

    fn compile_schema_sync(
        &self,
        diff: &SchemaDiff,
        target_schema: Option<&str>,
    ) -> CompiledSyncScript {
        compile_dialect_schema_sync(self, diff, target_schema)
    }
}
