//! DuckDB create-only DDL dialect implementation.

use manta_core::engine_spec::DdlSyncGroup;

use super::{
    DdlDialect, SecondaryIndexPlacement, compile_create_table_with,
    format_default_create_column_line,
};
use crate::compare::schema_diff::SchemaDiff;
use crate::compare::schema_sql::{CompiledSyncScript, cross_engine_readonly_script};
use crate::schema_edit::{SchemaCapabilities, SchemaEditorState};

pub struct DuckDbDdl;

pub(crate) static DUCKDB_DDL: DuckDbDdl = DuckDbDdl;

const TYPE_PRESETS: &[&str] = &[
    "INTEGER",
    "BIGINT",
    "DOUBLE",
    "DECIMAL(10,2)",
    "VARCHAR",
    "BOOLEAN",
    "DATE",
    "TIMESTAMP",
    "UUID",
    "BLOB",
];

impl DdlDialect for DuckDbDdl {
    fn sync_group(&self) -> Option<DdlSyncGroup> {
        None
    }

    fn schema_capabilities(&self, is_create: bool) -> SchemaCapabilities {
        if is_create {
            SchemaCapabilities {
                can_add_column: true,
                can_rename_column: true,
                can_drop_column: true,
                can_alter_column_def: true,
                can_edit_pk: true,
                // DuckDB has no auto-increment column clause (it needs a sequence).
                can_edit_auto: false,
                can_alter_indexes: true,
                can_alter_foreign_keys: true,
            }
        } else {
            SchemaCapabilities::default()
        }
    }

    fn type_presets(&self) -> &'static [&'static str] {
        TYPE_PRESETS
    }

    fn transactional_ddl(&self) -> bool {
        false
    }

    fn ddl_note(&self) -> &'static str {
        ""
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
            false,
            SecondaryIndexPlacement::Omit,
            |engine, col, _| format_default_create_column_line(engine, col),
        )
    }

    fn build_alter_table(&self, _state: &SchemaEditorState) -> Vec<String> {
        Vec::new()
    }

    fn compile_schema_sync(
        &self,
        _diff: &SchemaDiff,
        _target_schema: Option<&str>,
    ) -> CompiledSyncScript {
        cross_engine_readonly_script()
    }
}
