//! MySQL and MariaDB shared DDL dialect implementation.

use crate::i18n::{mark, tr};
use manta_core::connection::EngineKind;
use manta_core::engine_spec::DdlSyncGroup;
use manta_drivers::sql_util::quote_ident;

use super::{
    DdlDialect, SecondaryIndexPlacement, collapse_type_whitespace, compile_create_table_with,
    compile_dialect_schema_sync, fk_clause, format_on_update, join_idents, split_type_args,
    table_ident,
};
use crate::compare::schema_diff::SchemaDiff;
use crate::compare::schema_sql::CompiledSyncScript;
use crate::schema_edit::{
    ColumnDraft, SchemaCapabilities, SchemaEditorState, trimmed_non_empty,
};

const NOTE_MYSQL_EDIT: &str =
    mark("Combined into one ALTER TABLE statement (MySQL DDL commits implicitly)");
const NOTE_MYSQL_SYNC: &str = mark("MySQL/MariaDB DDL commits implicitly per statement");

pub struct MySqlDdl;

pub(crate) static MYSQL_DDL: MySqlDdl = MySqlDdl;

const TYPE_PRESETS: &[&str] = &[
    "bigint",
    "int",
    "smallint",
    "varchar(255)",
    "text",
    "tinyint(1)",
    "decimal(10,2)",
    "double",
    "datetime",
    "timestamp",
    "date",
    "json",
    "char(36)",
    "blob",
];

fn format_create_column_line(
    engine: EngineKind,
    col: &ColumnDraft,
    _inline_auto_pk: bool,
) -> String {
    let name_q = quote_ident(engine, col.name.trim());
    let dt = col.data_type.trim();
    let mut line = if dt.is_empty() {
        name_q
    } else {
        format!("{name_q} {dt}")
    };

    if !col.nullable {
        line.push_str(" NOT NULL");
    }

    if let Some(def) = trimmed_non_empty(col.default_value.as_deref()) {
        line.push_str(&format!(" DEFAULT {def}"));
    }
    if let Some(on_update) = format_on_update(col.on_update_expr.as_deref()) {
        line.push_str(&format!(" {on_update}"));
    }
    if col.is_auto_generated {
        line.push_str(" AUTO_INCREMENT");
    }

    line
}

fn mysql_full_col_def(col: &ColumnDraft) -> String {
    let mut def = col.data_type.trim().to_string();
    def.push_str(if col.nullable { " NULL" } else { " NOT NULL" });
    if let Some(default_expr) = trimmed_non_empty(col.default_value.as_deref()) {
        def.push_str(&format!(" DEFAULT {default_expr}"));
    }
    if let Some(on_update) = format_on_update(col.on_update_expr.as_deref()) {
        def.push_str(&format!(" {on_update}"));
    }
    if col.is_auto_generated {
        def.push_str(" AUTO_INCREMENT");
    }
    def
}

impl DdlDialect for MySqlDdl {
    fn sync_group(&self) -> Option<DdlSyncGroup> {
        Some(DdlSyncGroup::MySql)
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
                can_alter_column_def: true,
                can_edit_pk: false,
                can_edit_auto: false,
                can_alter_indexes: true,
                can_alter_foreign_keys: true,
            }
        }
    }

    fn type_presets(&self) -> &'static [&'static str] {
        TYPE_PRESETS
    }

    fn transactional_ddl(&self) -> bool {
        false
    }

    fn ddl_note(&self) -> &'static str {
        tr(NOTE_MYSQL_EDIT)
    }

    fn sync_note(&self) -> &'static str {
        tr(NOTE_MYSQL_SYNC)
    }

    fn normalize_type(&self, raw: &str) -> String {
        let cleaned = collapse_type_whitespace(raw);
        if cleaned.is_empty() {
            return cleaned;
        }
        normalize_mysql_type(&cleaned)
    }

    fn is_integer_type(&self, data_type: &str) -> bool {
        let trimmed = data_type.trim();
        if trimmed.is_empty() {
            return false;
        }
        let lower = trimmed.to_ascii_lowercase();
        if lower.starts_with("tinyint(1)") {
            return false;
        }
        let base = lower.split(['(', ' ']).next().unwrap_or("");
        matches!(
            base,
            "tinyint" | "smallint" | "mediumint" | "int" | "integer" | "bigint"
        )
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
            SecondaryIndexPlacement::InlineInCreate,
            format_create_column_line,
        )
    }

    fn build_alter_table(&self, state: &SchemaEditorState) -> Vec<String> {
        let engine = state.engine;
        let table_sql = table_ident(engine, state.schema_name(), state.table_name());
        let mut clauses: Vec<String> = Vec::new();

        // 1. DROP FOREIGN KEY
        for fk in state
            .foreign_keys
            .iter()
            .filter(|f| f.dropped && f.original.is_some())
        {
            let name = fk
                .original
                .as_ref()
                .and_then(|o| trimmed_non_empty(o.name.as_deref()))
                .or_else(|| trimmed_non_empty(Some(&fk.name)));
            if let Some(name) = name {
                clauses.push(format!("DROP FOREIGN KEY {}", quote_ident(engine, name)));
            }
        }

        // 2. DROP INDEX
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
            clauses.push(format!("DROP INDEX {}", quote_ident(engine, name)));
        }

        // 3. Column edits (RENAME COLUMN / CHANGE COLUMN / MODIFY COLUMN)
        for col in state.columns.iter().filter(|c| !c.dropped) {
            let Some(orig) = &col.original else {
                continue;
            };
            let old_name = orig.name.trim();
            let new_name = col.name.trim();
            let name_changed = old_name != new_name;
            let def_changed = !col.is_generated
                && (col.data_type.trim() != orig.data_type.trim()
                    || col.nullable != orig.nullable
                    || trimmed_non_empty(col.default_value.as_deref())
                        != trimmed_non_empty(orig.default_value.as_deref()));

            match (name_changed, def_changed) {
                (true, false) => {
                    clauses.push(format!(
                        "RENAME COLUMN {} TO {}",
                        quote_ident(engine, old_name),
                        quote_ident(engine, new_name)
                    ));
                }
                (true, true) => {
                    clauses.push(format!(
                        "CHANGE COLUMN {} {} {}",
                        quote_ident(engine, old_name),
                        quote_ident(engine, new_name),
                        mysql_full_col_def(col)
                    ));
                }
                (false, true) => {
                    clauses.push(format!(
                        "MODIFY COLUMN {} {}",
                        quote_ident(engine, new_name),
                        mysql_full_col_def(col)
                    ));
                }
                (false, false) => {}
            }
        }

        // 4. ADD COLUMN
        for col in state
            .columns
            .iter()
            .filter(|c| !c.dropped && c.original.is_none())
        {
            clauses.push(format!(
                "ADD COLUMN {} {}",
                quote_ident(engine, col.name.trim()),
                mysql_full_col_def(col)
            ));
        }

        // 5. DROP COLUMN
        for col in state.columns.iter().filter(|c| c.dropped) {
            if let Some(orig) = &col.original {
                clauses.push(format!(
                    "DROP COLUMN {}",
                    quote_ident(engine, orig.name.trim())
                ));
            }
        }

        // 6. ADD [UNIQUE] INDEX
        for idx in state
            .indexes
            .iter()
            .filter(|i| !i.dropped && i.original.is_none())
        {
            clauses.push(format!(
                "ADD {}INDEX {} ({})",
                if idx.is_unique { "UNIQUE " } else { "" },
                quote_ident(engine, idx.name.trim()),
                join_idents(engine, &idx.columns)
            ));
        }

        // 7. ADD [CONSTRAINT] FOREIGN KEY
        for fk in state
            .foreign_keys
            .iter()
            .filter(|f| !f.dropped && f.original.is_none())
        {
            clauses.push(format!("ADD {}", fk_clause(engine, fk, &fk.columns)));
        }

        if clauses.is_empty() {
            Vec::new()
        } else {
            vec![format!(
                "ALTER TABLE {table_sql}\n  {};",
                clauses.join(",\n  ")
            )]
        }
    }

    fn compile_schema_sync(
        &self,
        diff: &SchemaDiff,
        target_schema: Option<&str>,
    ) -> CompiledSyncScript {
        compile_dialect_schema_sync(self, diff, target_schema)
    }

    fn build_drop_fk_sql(
        &self,
        engine: EngineKind,
        table_sql: &str,
        _table_name: &str,
        fk_name: &str,
    ) -> Result<String, String> {
        Ok(format!(
            "ALTER TABLE {table_sql} DROP FOREIGN KEY {};",
            quote_ident(engine, fk_name)
        ))
    }
}

fn normalize_mysql_type(cleaned: &str) -> String {
    let mut parts: Vec<&str> = cleaned.split(' ').collect();
    let mut modifiers: Vec<&str> = Vec::new();
    while let Some(&last) = parts.last() {
        if matches!(last, "unsigned" | "zerofill" | "signed") && parts.len() > 1 {
            modifiers.push(parts.pop().expect("checked non-empty"));
        } else {
            break;
        }
    }
    modifiers.reverse();

    let base_joined = parts.join(" ");
    let normalized_base = if base_joined == "tinyint(1)" && modifiers.is_empty() {
        "boolean".to_string()
    } else if base_joined == "double precision" || base_joined == "real" {
        "double".to_string()
    } else {
        let (head, args) = split_type_args(&base_joined);
        match head {
            "bool" | "boolean" => "boolean".to_string(),
            "tinyint" if args != Some("(1)") => "tinyint".to_string(),
            "smallint" | "mediumint" | "bigint" => head.to_string(),
            "int" | "integer" => "int".to_string(),
            "dec" | "numeric" | "fixed" => match args {
                Some(a) => format!("decimal{a}"),
                None => "decimal".to_string(),
            },
            "character varying" => match args {
                Some(a) => format!("varchar{a}"),
                None => "varchar".to_string(),
            },
            "character" => match args {
                Some(a) => format!("char{a}"),
                None => "char".to_string(),
            },
            _ => base_joined,
        }
    };

    if modifiers.is_empty() {
        normalized_base
    } else {
        format!("{normalized_base} {}", modifiers.join(" "))
    }
}
