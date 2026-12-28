//! Validation rules for staged schema changes (Create and Alter modes).

use crate::i18n::tr;
use crate::trf;
use manta_core::connection::EngineKind;

use crate::ddl::ddl_dialect;
use crate::schema_edit::{ColumnDraft, EditorMode, SchemaEditorState, names_equal};

/// UI target associated with a [`ValidationIssue`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ValidationTarget {
    Header,
    Column(u64),
    Index(u64),
    ForeignKey(u64),
}

/// Single synchronous validation error blocking DDL generation and commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidationIssue {
    pub target: ValidationTarget,
    pub message: String,
}

impl ValidationIssue {
    fn new(target: ValidationTarget, message: impl Into<String>) -> Self {
        Self {
            target,
            message: message.into(),
        }
    }
}

/// Validates all pending table, column, index, and foreign key definitions.
pub fn validate(state: &SchemaEditorState) -> Vec<ValidationIssue> {
    let mut issues = Vec::new();
    let is_create = matches!(state.mode, EditorMode::Create { .. });

    if let EditorMode::Create { table_name, .. } = &state.mode
        && table_name.trim().is_empty()
    {
        issues.push(ValidationIssue::new(
            ValidationTarget::Header,
            tr("Table name cannot be empty."),
        ));
    }

    let active_cols: Vec<&ColumnDraft> = state.columns.iter().filter(|c| !c.dropped).collect();

    if active_cols.is_empty() {
        let target = state
            .columns
            .last()
            .map(|c| ValidationTarget::Column(c.id))
            .unwrap_or(ValidationTarget::Header);
        issues.push(ValidationIssue::new(
            target,
            tr("Table must have at least one non-dropped column."),
        ));
    }

    validate_columns(state, is_create, &active_cols, &mut issues);

    let effective_names = state.effective_column_names();
    let dropped_orig_names: Vec<&str> = state
        .columns
        .iter()
        .filter(|c| c.dropped)
        .filter_map(|c| c.original.as_ref().map(|o| o.name.as_str()))
        .collect();

    validate_indexes(state, &effective_names, &dropped_orig_names, &mut issues);
    validate_foreign_keys(state, &effective_names, &dropped_orig_names, &mut issues);

    issues
}

fn validate_columns(
    state: &SchemaEditorState,
    is_create: bool,
    active_cols: &[&ColumnDraft],
    issues: &mut Vec<ValidationIssue>,
) {
    let pk_count = active_cols.iter().filter(|c| c.is_primary_key).count();
    let mut auto_count = 0usize;

    for (idx, col) in active_cols.iter().enumerate() {
        let name = col.name.trim();
        if name.is_empty() {
            issues.push(ValidationIssue::new(
                ValidationTarget::Column(col.id),
                tr("Column name cannot be empty."),
            ));
        } else if active_cols[..idx].iter().any(|prev| {
            let prev_name = prev.name.trim();
            !prev_name.is_empty() && names_equal(state.engine, prev_name, name)
        }) {
            issues.push(ValidationIssue::new(
                ValidationTarget::Column(col.id),
                trf!("Duplicate column name \"{name}\".", name = name),
            ));
        }

        if (col.original.is_none() || state.capabilities().can_alter_column_def)
            && col.data_type.trim().is_empty()
        {
            issues.push(ValidationIssue::new(
                ValidationTarget::Column(col.id),
                tr("Column data type cannot be empty."),
            ));
        }

        if !is_create
            && col.original.is_none()
            && !col.nullable
            && col
                .default_value
                .as_deref()
                .is_none_or(|d| d.trim().is_empty())
            && let Some(reason) = ddl_dialect(state.engine)
                .as_supported()
                .and_then(|d| d.add_not_null_without_default_reason())
        {
            issues.push(ValidationIssue::new(
                ValidationTarget::Column(col.id),
                reason,
            ));
        }

        if is_create {
            if col.is_primary_key && col.nullable {
                issues.push(ValidationIssue::new(
                    ValidationTarget::Column(col.id),
                    tr("Primary key column cannot be nullable."),
                ));
            }

            if col.is_auto_generated {
                auto_count += 1;
                if auto_count > 1 {
                    issues.push(ValidationIssue::new(
                        ValidationTarget::Column(col.id),
                        tr("Only one auto-increment column is allowed per table."),
                    ));
                } else {
                    let reason = ddl_dialect(state.engine).as_supported().map_or(
                        Some(tr("Auto-increment is not supported for this engine")),
                        |d| {
                            d.auto_increment_lock_reason(
                                col.is_primary_key,
                                pk_count,
                                &col.data_type,
                            )
                        },
                    );
                    if let Some(reason) = reason {
                        issues.push(ValidationIssue::new(
                            ValidationTarget::Column(col.id),
                            format!("{reason}."),
                        ));
                    }
                }
            }
        }
    }
}

fn validate_indexes(
    state: &SchemaEditorState,
    effective_names: &[String],
    dropped_orig_names: &[&str],
    issues: &mut Vec<ValidationIssue>,
) {
    let active_indexes: Vec<_> = state.indexes.iter().filter(|i| !i.dropped).collect();

    for (pos, idx) in active_indexes.iter().enumerate() {
        if idx.original.is_none() {
            let name = idx.name.trim();
            if name.is_empty() {
                issues.push(ValidationIssue::new(
                    ValidationTarget::Index(idx.id),
                    tr("Index name cannot be empty."),
                ));
            } else if active_indexes[..pos].iter().any(|prev| {
                let prev_name = prev.name.trim();
                !prev_name.is_empty() && names_equal(state.engine, prev_name, name)
            }) {
                issues.push(ValidationIssue::new(
                    ValidationTarget::Index(idx.id),
                    trf!("Duplicate index name \"{name}\".", name = name),
                ));
            }

            if idx.columns.is_empty() {
                issues.push(ValidationIssue::new(
                    ValidationTarget::Index(idx.id),
                    tr("Index must include at least one column."),
                ));
            } else if let Some(missing) = idx
                .columns
                .iter()
                .find(|c| !has_column(state.engine, effective_names, c))
            {
                issues.push(ValidationIssue::new(
                    ValidationTarget::Index(idx.id),
                    trf!("Index references unknown or dropped column \"{column}\".", column = missing),
                ));
            }
        } else if let Some(dropped) = idx
            .columns
            .iter()
            .find(|c| is_dropped_column(state.engine, dropped_orig_names, c))
        {
            issues.push(ValidationIssue::new(
                ValidationTarget::Index(idx.id),
                trf!("Index references dropped column \"{column}\".", column = dropped),
            ));
        }
    }
}

fn validate_foreign_keys(
    state: &SchemaEditorState,
    effective_names: &[String],
    dropped_orig_names: &[&str],
    issues: &mut Vec<ValidationIssue>,
) {
    let active_fks: Vec<_> = state.foreign_keys.iter().filter(|f| !f.dropped).collect();

    for (pos, fk) in active_fks.iter().enumerate() {
        if fk.original.is_none() {
            let name = fk.name.trim();
            if !name.is_empty()
                && active_fks[..pos].iter().any(|prev| {
                    let prev_name = prev.name.trim();
                    !prev_name.is_empty() && names_equal(state.engine, prev_name, name)
                })
            {
                issues.push(ValidationIssue::new(
                    ValidationTarget::ForeignKey(fk.id),
                    trf!("Duplicate foreign key name \"{name}\".", name = name),
                ));
            }

            if fk.referenced_table.trim().is_empty() {
                issues.push(ValidationIssue::new(
                    ValidationTarget::ForeignKey(fk.id),
                    tr("Referenced table cannot be empty."),
                ));
            }

            if fk.columns.is_empty() {
                issues.push(ValidationIssue::new(
                    ValidationTarget::ForeignKey(fk.id),
                    tr("Foreign key must include at least one local column."),
                ));
            } else {
                if fk.columns.len() != fk.referenced_columns.len()
                    || fk.referenced_columns.iter().any(|c| c.trim().is_empty())
                {
                    issues.push(ValidationIssue::new(
                        ValidationTarget::ForeignKey(fk.id),
                        tr("Foreign key local and referenced columns must match."),
                    ));
                }
                if let Some(missing) = fk
                    .columns
                    .iter()
                    .find(|c| !has_column(state.engine, effective_names, c))
                {
                    issues.push(ValidationIssue::new(
                        ValidationTarget::ForeignKey(fk.id),
                        trf!("Foreign key references unknown or dropped column \"{column}\".", column = missing),
                    ));
                }
            }
        } else if let Some(dropped) = fk
            .columns
            .iter()
            .find(|c| is_dropped_column(state.engine, dropped_orig_names, c))
        {
            issues.push(ValidationIssue::new(
                ValidationTarget::ForeignKey(fk.id),
                trf!("Foreign key references dropped column \"{column}\".", column = dropped),
            ));
        }
    }
}

fn has_column(engine: EngineKind, effective_names: &[String], col: &str) -> bool {
    let target = col.trim();
    !target.is_empty()
        && effective_names
            .iter()
            .any(|name| names_equal(engine, name.trim(), target))
}

fn is_dropped_column(engine: EngineKind, dropped_orig_names: &[&str], col: &str) -> bool {
    let target = col.trim();
    dropped_orig_names
        .iter()
        .any(|name| names_equal(engine, name.trim(), target))
}
