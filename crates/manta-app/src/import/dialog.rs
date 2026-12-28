//! GPUI-free models for the Import Data and Import SQL dialogs.

use crate::i18n::tr;
use crate::trf;
use std::collections::BTreeMap;

use manta_core::connection::{EngineKind, EnvTag};
use manta_core::driver::{ColumnInfo, DataModel, ObjectSchema, RowErrorPolicy};

use crate::grid::{object_ref, split_object_ref};

use super::infer::{build_create_table_sql, infer_columns, sanitize_table_name};
use super::run::{DataImportRequest, SqlImportRequest};
use super::{CsvImportOptions, DataFormat, FileProbe, ImportFileKind, InferredColumn, SampledData};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetMode {
    Existing,
    New,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColumnMapping {
    pub source_index: usize,
    pub source_name: String,
    pub sample: String,
    /// `None` means Skip.
    pub target_column: Option<String>,
}

fn normalize_name(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

fn sample_preview_for(sample: &SampledData, col_idx: usize, null_empty: bool) -> String {
    let vals: Vec<String> = sample
        .rows
        .iter()
        .take(3)
        .filter_map(|r| r.get(col_idx))
        .map(|c| {
            let t = c.display_preview(null_empty);
            if t.chars().count() > 24 {
                format!("{}…", t.chars().take(23).collect::<String>())
            } else {
                t
            }
        })
        .collect();
    if vals.is_empty() {
        "—".into()
    } else {
        vals.join(", ")
    }
}

fn auto_match_mappings(
    sample: &SampledData,
    target_cols: &[&ColumnInfo],
    null_empty: bool,
) -> Vec<ColumnMapping> {
    let mut used: Vec<String> = Vec::new();
    sample
        .columns
        .iter()
        .enumerate()
        .map(|(idx, src)| {
            let matched = target_cols
                .iter()
                .find(|c| {
                    c.name.eq_ignore_ascii_case(src)
                        && !used.iter().any(|u| u.eq_ignore_ascii_case(&c.name))
                })
                .or_else(|| {
                    let norm_src = normalize_name(src);
                    if norm_src.is_empty() {
                        return None;
                    }
                    target_cols.iter().find(|c| {
                        normalize_name(&c.name) == norm_src
                            && !used.iter().any(|u| u.eq_ignore_ascii_case(&c.name))
                    })
                })
                .map(|c| {
                    used.push(c.name.clone());
                    c.name.clone()
                });
            ColumnMapping {
                source_index: idx,
                source_name: src.clone(),
                sample: sample_preview_for(sample, idx, null_empty),
                target_column: matched,
            }
        })
        .collect()
}

/// State model for the Import Data dialog.
#[derive(Debug, Clone)]
pub struct ImportDataModel {
    pub engine: EngineKind,
    pub env_tag: EnvTag,
    pub database: String,
    pub probe: FileProbe,
    pub csv_opts: CsvImportOptions,
    pub sample: SampledData,
    pub tables: Vec<ObjectSchema>,
    pub target_mode: TargetMode,
    pub existing_table: Option<String>,
    pub new_schema: Option<String>,
    pub new_table_name: String,
    pub mappings: Vec<ColumnMapping>,
    pub inferred_cols: Vec<InferredColumn>,
    pub single_transaction: bool,
    pub on_error: RowErrorPolicy,
    pub prod_confirm: String,
}

impl ImportDataModel {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        engine: EngineKind,
        env_tag: EnvTag,
        database: String,
        probe: FileProbe,
        csv_opts: CsvImportOptions,
        sample: SampledData,
        tables: Vec<ObjectSchema>,
        initial_table: Option<String>,
    ) -> Self {
        let only_tables: Vec<ObjectSchema> = tables
            .into_iter()
            .filter(|o| !o.kind.to_ascii_lowercase().contains("view"))
            .collect();

        let spec = engine.spec();
        let default_schema = if spec.uses_schema_namespace {
            let fallback = spec.default_schema.unwrap_or("public");
            only_tables
                .iter()
                .filter_map(|o| o.schema.as_deref())
                .find(|&s| s == fallback)
                .or_else(|| only_tables.first().and_then(|o| o.schema.as_deref()))
                .unwrap_or(fallback)
                .to_string()
                .into()
        } else {
            None
        };

        let stem = probe
            .path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "imported_table".into());
        let new_table_name = sanitize_table_name(&stem);

        let (target_mode, existing_table) = match initial_table {
            Some(t) => (TargetMode::Existing, Some(t)),
            None => {
                let first = only_tables
                    .first()
                    .map(|o| object_ref(engine, o.schema.as_deref(), &o.name));
                (TargetMode::New, first)
            }
        };

        let inferred_cols = infer_columns(engine, &sample);
        // Standalone Document databases do not support multi-document transactions;
        // default to non-transactional StopKeep so imports work out of the box.
        let single_transaction = spec.data_model != DataModel::Document;
        let on_error = if single_transaction {
            RowErrorPolicy::Rollback
        } else {
            RowErrorPolicy::StopKeep
        };
        let mut model = Self {
            engine,
            env_tag,
            database,
            probe,
            csv_opts,
            sample,
            tables: only_tables,
            target_mode,
            existing_table,
            new_schema: default_schema,
            new_table_name,
            mappings: Vec::new(),
            inferred_cols,
            single_transaction,
            on_error,
            prod_confirm: String::new(),
        };
        model.rebuild_mappings();
        model
    }

    pub fn is_document_engine(&self) -> bool {
        self.engine.spec().data_model == DataModel::Document
    }

    /// True when importing JSON or NDJSON into a `DataModel::Document` engine:
    /// bypasses SQL DDL & column mapping and streams raw JSON objects directly.
    pub fn is_document_raw_mode(&self) -> bool {
        self.is_document_engine()
            && matches!(
                self.probe.kind,
                ImportFileKind::Data(DataFormat::JsonArray | DataFormat::JsonLines)
            )
    }

    /// True when importing tabular data (CSV/TSV/XLSX) into a `DataModel::Document` engine.
    pub fn is_document_tabular_mode(&self) -> bool {
        self.is_document_engine() && !self.is_document_raw_mode()
    }

    pub fn available_schemas(&self) -> Vec<String> {
        let spec = self.engine.spec();
        if !spec.uses_schema_namespace {
            return Vec::new();
        }
        let mut schemas: Vec<String> = self
            .tables
            .iter()
            .filter_map(|t| t.schema.clone())
            .collect();
        if let Some(default_schema) = spec.default_schema
            && !schemas.iter().any(|s| s == default_schema)
        {
            schemas.push(default_schema.into());
        }
        schemas.sort();
        schemas.dedup();
        schemas
    }

    pub fn set_single_transaction(&mut self, on: bool) {
        self.single_transaction = on;
        if on && self.on_error == RowErrorPolicy::StopKeep {
            self.on_error = RowErrorPolicy::Rollback;
        } else if !on && self.on_error == RowErrorPolicy::Rollback {
            self.on_error = RowErrorPolicy::StopKeep;
        }
    }

    pub fn select_existing_table(&mut self, obj_ref: String) {
        self.existing_table = Some(obj_ref);
        self.prod_confirm.clear();
        self.rebuild_mappings();
    }

    pub fn update_sample(&mut self, sample: SampledData) {
        self.inferred_cols = infer_columns(self.engine, &sample);
        self.sample = sample;
        self.rebuild_mappings();
    }

    pub fn reset_mappings_to_auto(&mut self) {
        self.rebuild_mappings();
    }

    /// Stable key for remembering column mappings per `(database, target_table)`.
    pub fn mapping_key(&self) -> Option<String> {
        if self.is_document_engine() || self.target_mode != TargetMode::Existing {
            return None;
        }
        let tbl = self.existing_table.as_deref()?;
        Some(format!("{}::{tbl}", self.database))
    }

    /// Snapshots the current source -> target column mapping for persistence in `ui.json`.
    pub fn saved_mapping_snapshot(&self) -> BTreeMap<String, Option<String>> {
        self.mappings
            .iter()
            .map(|m| (m.source_name.clone(), m.target_column.clone()))
            .collect()
    }

    /// Applies a previously saved source -> target mapping onto `self.mappings`, validating that
    /// every target column still exists in the current target table and avoiding duplicate target
    /// assignments. Returns how many columns matched a saved entry.
    pub fn apply_saved_mapping(&mut self, saved: &BTreeMap<String, Option<String>>) -> usize {
        let valid_targets: Vec<String> = self
            .writable_target_columns()
            .into_iter()
            .map(|c| c.name.clone())
            .collect();
        let mut applied = 0usize;
        let mut assigned: Vec<String> = Vec::new();

        for m in &mut self.mappings {
            if let Some(choice) = saved.get(&m.source_name) {
                match choice {
                    None => {
                        m.target_column = None;
                        applied += 1;
                    }
                    Some(wanted) => {
                        if let Some(actual) = valid_targets
                            .iter()
                            .find(|c| c.eq_ignore_ascii_case(wanted))
                            && !assigned.iter().any(|u| u.eq_ignore_ascii_case(actual))
                        {
                            m.target_column = Some(actual.clone());
                            assigned.push(actual.clone());
                            applied += 1;
                        }
                    }
                }
            }
        }
        for m in &mut self.mappings {
            if !saved.contains_key(&m.source_name)
                && let Some(t) = &m.target_column
                && assigned.iter().any(|u| u.eq_ignore_ascii_case(t))
            {
                m.target_column = None;
            }
        }
        applied
    }

    fn rebuild_mappings(&mut self) {
        let cols: Vec<ColumnInfo> = self
            .writable_target_columns()
            .into_iter()
            .cloned()
            .collect();
        let refs: Vec<&ColumnInfo> = cols.iter().collect();
        self.mappings = auto_match_mappings(&self.sample, &refs, self.csv_opts.null_empty);
    }

    pub fn selected_table_schema(&self) -> Option<&ObjectSchema> {
        let target = self.existing_table.as_deref()?;
        self.tables
            .iter()
            .find(|o| object_ref(self.engine, o.schema.as_deref(), &o.name) == target)
    }

    pub fn writable_target_columns(&self) -> Vec<&ColumnInfo> {
        let Some(schema) = self.selected_table_schema() else {
            return Vec::new();
        };
        schema
            .columns
            .iter()
            .filter(|c| !c.is_generated)
            .collect()
    }

    pub fn mapped_count(&self) -> usize {
        if self.is_document_raw_mode() {
            return 1;
        }
        if self.is_document_tabular_mode() {
            return self
                .inferred_cols
                .iter()
                .filter(|c| !c.name.trim().is_empty())
                .count();
        }
        match self.target_mode {
            TargetMode::Existing => self
                .mappings
                .iter()
                .filter(|m| m.target_column.is_some())
                .count(),
            TargetMode::New => self
                .inferred_cols
                .iter()
                .filter(|c| !c.name.trim().is_empty())
                .count(),
        }
    }

    pub fn unmapped_not_null_warnings(&self) -> Vec<String> {
        if self.is_document_engine() || self.target_mode != TargetMode::Existing {
            return Vec::new();
        }
        let Some(schema) = self.selected_table_schema() else {
            return Vec::new();
        };
        schema
            .columns
            .iter()
            .filter(|c| {
                !c.nullable
                    && !c.is_generated
                    && !c.is_auto_generated
                    && c.default_value.is_none()
                    && !self
                        .mappings
                        .iter()
                        .any(|m| m.target_column.as_deref() == Some(c.name.as_str()))
            })
            .map(|c| c.name.clone())
            .collect()
    }

    pub fn target_display_name(&self) -> String {
        match self.target_mode {
            TargetMode::Existing => self
                .existing_table
                .clone()
                .unwrap_or_else(|| "table".into()),
            TargetMode::New => {
                let name = self.new_table_name.trim();
                let schema = self.new_schema.as_deref().filter(|s| !s.is_empty());
                object_ref(self.engine, schema, name)
            }
        }
    }

    /// Plain table name (without schema prefix) required for Prod confirmation input.
    pub fn prod_confirm_target(&self) -> String {
        match self.target_mode {
            TargetMode::Existing => {
                let obj = self.existing_table.as_deref().unwrap_or("");
                split_object_ref(self.engine, obj).1.to_string()
            }
            TargetMode::New => self.new_table_name.trim().to_string(),
        }
    }

    pub fn ddl_preview(&self) -> String {
        build_create_table_sql(
            self.engine,
            self.new_schema.as_deref(),
            self.new_table_name.trim(),
            &self.inferred_cols,
        )
    }

    fn validate_inferred_cols(&self) -> Option<String> {
        if self.inferred_cols.is_empty() {
            return Some(tr("At least one column is required").into());
        }
        let mut seen: Vec<&str> = Vec::new();
        for c in &self.inferred_cols {
            let cn = c.name.trim();
            if cn.is_empty() {
                return Some(tr("Column names cannot be empty").into());
            }
            if c.data_type.trim().is_empty() {
                return Some(trf!("Column \"{name}\" needs a type", name = cn));
            }
            if seen.iter().any(|s| s.eq_ignore_ascii_case(cn)) {
                return Some(trf!("Duplicate column name \"{name}\"", name = cn));
            }
            seen.push(cn);
        }
        None
    }

    pub fn validation_error(&self) -> Option<String> {
        let is_document = self.is_document_engine();
        match self.target_mode {
            TargetMode::Existing => {
                if self.selected_table_schema().is_none() {
                    return Some(if is_document {
                        tr("Select a target collection").into()
                    } else {
                        tr("Select a target table").into()
                    });
                }
                if self.is_document_raw_mode() {
                    // Raw JSON/NDJSON documents require no column mapping.
                } else if self.is_document_tabular_mode() {
                    if let Some(err) = self.validate_inferred_cols() {
                        return Some(err);
                    }
                } else {
                    if self.mapped_count() == 0 {
                        return Some(tr("Map at least one source column").into());
                    }
                    let mut seen: Vec<&str> = Vec::new();
                    for m in &self.mappings {
                        if let Some(target) = m.target_column.as_deref() {
                            if seen.iter().any(|s| s.eq_ignore_ascii_case(target)) {
                                return Some(trf!("Column \"{name}\" is mapped more than once", name = target));
                            }
                            seen.push(target);
                        }
                    }
                }
            }
            TargetMode::New => {
                let name = self.new_table_name.trim();
                if name.is_empty() {
                    return Some(if is_document {
                        tr("Enter a collection name").into()
                    } else {
                        tr("Enter a table name").into()
                    });
                }
                let target_ref = object_ref(self.engine, self.new_schema.as_deref(), name);
                if self.tables.iter().any(|t| {
                    object_ref(self.engine, t.schema.as_deref(), &t.name)
                        .eq_ignore_ascii_case(&target_ref)
                }) {
                    return Some(if is_document {
                        trf!("Collection \"{name}\" already exists", name = target_ref)
                    } else {
                        trf!("Table \"{name}\" already exists", name = target_ref)
                    });
                }
                if !self.is_document_raw_mode()
                    && let Some(err) = self.validate_inferred_cols()
                {
                    return Some(err);
                }
            }
        }
        if self.env_tag == EnvTag::Prod {
            let expected = self.prod_confirm_target();
            if self.prod_confirm.trim() != expected {
                return Some(trf!("Type \"{name}\" to confirm Prod import", name = expected));
            }
        }
        None
    }

    pub fn can_submit(&self) -> bool {
        self.validation_error().is_none()
    }

    pub fn build_request(&self) -> Result<DataImportRequest, String> {
        if let Some(err) = self.validation_error() {
            return Err(err);
        }
        let format = match self.probe.kind {
            ImportFileKind::Data(fmt) => fmt,
            ImportFileKind::Sql { .. } => {
                return Err(tr("File is a SQL script, not a data file").into());
            }
        };

        if self.is_document_raw_mode() {
            let target_table = match self.target_mode {
                TargetMode::Existing => {
                    let schema = self
                        .selected_table_schema()
                        .ok_or_else(|| tr("Select a target collection").to_string())?;
                    object_ref(self.engine, schema.schema.as_deref(), &schema.name)
                }
                TargetMode::New => object_ref(
                    self.engine,
                    self.new_schema.as_deref(),
                    self.new_table_name.trim(),
                ),
            };
            let doc_col = ColumnInfo {
                name: "document".into(),
                data_type: "json".into(),
                nullable: false,
                is_primary_key: false,
                default_value: None,
                is_auto_generated: false,
                origin: None,
                is_generated: false,
                on_update_expr: None,
                enum_values: Vec::new(),
            };
            return Ok(DataImportRequest {
                path: self.probe.path.clone(),
                file_name: self.probe.file_name.clone(),
                format,
                csv_opts: self.csv_opts,
                source_columns: vec!["document".into()],
                create_table_sql: None,
                target_table,
                mapped_columns: vec![(0, doc_col)],
                document_raw_mode: true,
                single_transaction: self.single_transaction,
                on_error: self.on_error,
            });
        }

        if self.is_document_tabular_mode() {
            let target_table = match self.target_mode {
                TargetMode::Existing => {
                    let schema = self
                        .selected_table_schema()
                        .ok_or_else(|| tr("Select a target collection").to_string())?;
                    object_ref(self.engine, schema.schema.as_deref(), &schema.name)
                }
                TargetMode::New => object_ref(
                    self.engine,
                    self.new_schema.as_deref(),
                    self.new_table_name.trim(),
                ),
            };
            let mapped_columns: Vec<(usize, ColumnInfo)> = self
                .inferred_cols
                .iter()
                .enumerate()
                .map(|(i, c)| {
                    (
                        i,
                        ColumnInfo {
                            name: c.name.trim().to_string(),
                            data_type: c.data_type.trim().to_string(),
                            nullable: c.nullable,
                            is_primary_key: false,
                            default_value: None,
                            is_auto_generated: false,
                            origin: None,
                            is_generated: false,
                            on_update_expr: None,
                            enum_values: Vec::new(),
                        },
                    )
                })
                .collect();
            return Ok(DataImportRequest {
                path: self.probe.path.clone(),
                file_name: self.probe.file_name.clone(),
                format,
                csv_opts: self.csv_opts,
                source_columns: self.sample.columns.clone(),
                create_table_sql: None,
                target_table,
                mapped_columns,
                document_raw_mode: false,
                single_transaction: self.single_transaction,
                on_error: self.on_error,
            });
        }

        let (create_table_sql, target_table, mapped_columns) = match self.target_mode {
            TargetMode::Existing => {
                let schema = self
                    .selected_table_schema()
                    .ok_or_else(|| tr("Select a target table").to_string())?;
                let target = object_ref(self.engine, schema.schema.as_deref(), &schema.name);
                let mut mapped = Vec::new();
                for m in &self.mappings {
                    if let Some(col_name) = &m.target_column
                        && let Some(ci) = schema.columns.iter().find(|c| &c.name == col_name)
                    {
                        mapped.push((m.source_index, ci.clone()));
                    }
                }
                (None, target, mapped)
            }
            TargetMode::New => {
                let name = self.new_table_name.trim();
                let target = object_ref(self.engine, self.new_schema.as_deref(), name);
                let ddl = self.ddl_preview();
                let mapped: Vec<(usize, ColumnInfo)> = self
                    .inferred_cols
                    .iter()
                    .enumerate()
                    .map(|(i, c)| {
                        (
                            i,
                            ColumnInfo {
                                name: c.name.trim().to_string(),
                                data_type: c.data_type.trim().to_string(),
                                nullable: c.nullable,
                                is_primary_key: false,
                                default_value: None,
                                is_auto_generated: false,
                                origin: None,
                                is_generated: false,
                                on_update_expr: None,
                                enum_values: Vec::new(),
                            },
                        )
                    })
                    .collect();
                (Some(ddl), target, mapped)
            }
        };

        Ok(DataImportRequest {
            path: self.probe.path.clone(),
            file_name: self.probe.file_name.clone(),
            format,
            csv_opts: self.csv_opts,
            source_columns: self.sample.columns.clone(),
            create_table_sql,
            target_table,
            mapped_columns,
            document_raw_mode: false,
            single_transaction: self.single_transaction,
            on_error: self.on_error,
        })
    }
}

/// State model for the Import SQL dialog.
#[derive(Debug, Clone)]
pub struct ImportSqlModel {
    pub engine: EngineKind,
    pub env_tag: EnvTag,
    pub database: String,
    pub probe: FileProbe,
    pub preview_text: String,
    pub single_transaction: bool,
    pub continue_on_error: bool,
    pub prod_confirm: String,
}

impl ImportSqlModel {
    pub fn new(
        engine: EngineKind,
        env_tag: EnvTag,
        database: String,
        probe: FileProbe,
        preview_text: String,
    ) -> Self {
        Self {
            engine,
            env_tag,
            database,
            probe,
            preview_text,
            single_transaction: false,
            continue_on_error: false,
            prod_confirm: String::new(),
        }
    }

    pub fn set_single_transaction(&mut self, on: bool) {
        self.single_transaction = on;
        if on {
            self.continue_on_error = false;
        }
    }

    pub fn can_submit(&self) -> bool {
        if self.env_tag == EnvTag::Prod {
            self.prod_confirm.trim() == self.database
        } else {
            true
        }
    }

    pub fn build_request(&self) -> Result<SqlImportRequest, String> {
        if !self.can_submit() {
            return Err(trf!("Type \"{database}\" to confirm Prod SQL import", database = self.database));
        }
        let gzip = match self.probe.kind {
            super::ImportFileKind::Sql { gzip } => gzip,
            _ => return Err(tr("Selected file is not a SQL script").into()),
        };
        Ok(SqlImportRequest {
            path: self.probe.path.clone(),
            file_name: self.probe.file_name.clone(),
            gzip,
            engine: self.engine,
            single_transaction: self.single_transaction,
            continue_on_error: self.continue_on_error,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::export::Delimiter;
    use crate::import::{DataFormat, ImportFileKind, RawCell};

    fn col(
        name: &str,
        ty: &str,
        nullable: bool,
        default: Option<&str>,
        generated: bool,
    ) -> ColumnInfo {
        ColumnInfo {
            name: name.into(),
            data_type: ty.into(),
            nullable,
            is_primary_key: false,
            default_value: default.map(str::to_string),
            is_auto_generated: false,
            origin: None,
            is_generated: generated,
            on_update_expr: None,
            enum_values: Vec::new(),
        }
    }

    #[test]
    fn auto_matches_columns_warns_not_null_and_enforces_prod_guard() {
        let table = ObjectSchema {
            schema: Some("public".into()),
            name: "orders".into(),
            kind: "table".into(),
            columns: vec![
                col("id", "bigint", false, Some("nextval('seq')"), false),
                col("customer_id", "bigint", false, None, false),
                col("status", "text", false, None, false),
                col("computed_col", "text", true, None, true),
            ],
            indexes: vec![],
            foreign_keys: vec![],
        };
        let probe = FileProbe {
            path: PathBuf::from("/tmp/orders_batch.csv"),
            file_name: "orders_batch.csv".into(),
            file_size: 120,
            kind: ImportFileKind::Data(DataFormat::Csv),
            detected_delimiter: Delimiter::Comma,
        };
        let sample = SampledData {
            columns: vec!["Customer-ID".into(), "extra".into()],
            rows: vec![vec![RawCell::Text("42".into()), RawCell::Text("x".into())]],
            malformed_in_sample: vec![],
        };

        let mut model = ImportDataModel::new(
            EngineKind::Postgres,
            EnvTag::Prod,
            "app_db".into(),
            probe,
            CsvImportOptions::default(),
            sample,
            vec![table],
            Some("public.orders".into()),
        );
        assert_eq!(
            model.mappings[0].target_column.as_deref(),
            Some("customer_id")
        );
        assert_eq!(model.mappings[1].target_column, None);
        assert_eq!(model.unmapped_not_null_warnings(), vec!["status"]);
        assert!(
            !model
                .writable_target_columns()
                .iter()
                .any(|c| c.name == "computed_col")
        );
        assert!(!model.can_submit());
        model.prod_confirm = "orders".into();
        assert!(model.can_submit());

        model.set_single_transaction(false);
        assert_eq!(model.on_error, RowErrorPolicy::StopKeep);
        model.set_single_transaction(true);
        assert_eq!(model.on_error, RowErrorPolicy::Rollback);

        assert_eq!(model.mapping_key().as_deref(), Some("app_db::public.orders"));
        let mut saved = BTreeMap::new();
        saved.insert("extra".into(), Some("status".into()));
        saved.insert("Customer-ID".into(), None);
        assert_eq!(model.apply_saved_mapping(&saved), 2);
        assert_eq!(model.mappings[0].target_column, None);
        assert_eq!(model.mappings[1].target_column.as_deref(), Some("status"));
        let snap = model.saved_mapping_snapshot();
        assert_eq!(snap.get("extra").and_then(|o| o.as_deref()), Some("status"));
        assert_eq!(snap.get("Customer-ID"), Some(&None));
    }

    #[test]
    fn mssql_import_model_defaults_to_dbo_schema() {
        let table = ObjectSchema {
            name: "orders".into(),
            schema: Some("sales".into()),
            kind: "table".into(),
            columns: vec![ColumnInfo {
                name: "id".into(),
                data_type: "int".into(),
                nullable: false,
                is_primary_key: true,
                default_value: None,
                is_auto_generated: false,
                origin: None,
                is_generated: false,
                on_update_expr: None,
                enum_values: Vec::new(),
            }],
            indexes: vec![],
            foreign_keys: vec![],
        };
        let probe = FileProbe {
            path: std::path::PathBuf::from("new_orders.csv"),
            file_name: "new_orders.csv".into(),
            file_size: 32,
            kind: ImportFileKind::Data(DataFormat::Csv),
            detected_delimiter: Delimiter::Comma,
        };
        let sample = SampledData {
            columns: vec!["id".into()],
            rows: vec![vec![RawCell::Text("1".into())]],
            malformed_in_sample: vec![],
        };

        let model = ImportDataModel::new(
            EngineKind::MsSql,
            EnvTag::Local,
            "app_db".into(),
            probe,
            CsvImportOptions::default(),
            sample,
            vec![table],
            None,
        );
        assert_eq!(model.existing_table.as_deref(), Some("sales.orders"));
        assert_eq!(model.new_schema.as_deref(), Some("sales"));
        assert_eq!(model.available_schemas(), vec!["dbo", "sales"]);
        assert_eq!(model.target_display_name(), "sales.new_orders");
    }

    fn mock_import_model(engine: EngineKind, fmt: DataFormat) -> ImportDataModel {
        let coll = ObjectSchema {
            name: "users".into(),
            schema: None,
            kind: "collection".into(),
            columns: vec![
                col("_id", "bson", false, None, false),
                col("document", "json", false, None, false),
            ],
            indexes: vec![],
            foreign_keys: vec![],
        };
        let ext = match fmt {
            DataFormat::JsonLines => "ndjson",
            DataFormat::JsonArray => "json",
            DataFormat::Csv => "csv",
            DataFormat::Tsv => "tsv",
            DataFormat::Xlsx => "xlsx",
        };
        let probe = FileProbe {
            path: PathBuf::from(format!("/tmp/users.{ext}")),
            file_name: format!("users.{ext}"),
            file_size: 128,
            kind: ImportFileKind::Data(fmt),
            detected_delimiter: Delimiter::Comma,
        };
        let sample = SampledData {
            columns: vec!["name".into(), "age".into()],
            rows: vec![vec![
                RawCell::Text("Alice".into()),
                RawCell::Text("30".into()),
            ]],
            malformed_in_sample: vec![],
        };
        ImportDataModel::new(
            engine,
            EnvTag::Local,
            "app".into(),
            probe,
            CsvImportOptions::default(),
            sample,
            vec![coll],
            Some("users".into()),
        )
    }

    #[test]
    fn import_model_supports_raw_json_and_tabular_csv_for_document_engines() {
        let json_model = mock_import_model(EngineKind::MongoDb, DataFormat::JsonLines);
        assert!(json_model.is_document_raw_mode());
        assert!(json_model.can_submit());
        let json_req = json_model.build_request().unwrap();
        assert!(json_req.create_table_sql.is_none());
        assert!(json_req.document_raw_mode);
        assert_eq!(json_req.mapped_columns.len(), 1);
        assert_eq!(json_req.mapped_columns[0].1.name, "document");

        let csv_model = mock_import_model(EngineKind::MongoDb, DataFormat::Csv);
        assert!(!csv_model.is_document_raw_mode());
        assert!(csv_model.can_submit());
        let csv_req = csv_model.build_request().unwrap();
        assert!(csv_req.create_table_sql.is_none());
        assert!(!csv_req.document_raw_mode);
        assert_eq!(csv_req.mapped_columns.len(), 2);
        assert_eq!(csv_req.mapped_columns[0].1.name, "name");
        assert_eq!(csv_req.mapped_columns[0].1.data_type, "String");
        assert_eq!(csv_req.mapped_columns[1].1.name, "age");
        assert_eq!(csv_req.mapped_columns[1].1.data_type, "Int");

        // New collection mode on Document engine also skips SQL DDL.
        let mut new_csv = mock_import_model(EngineKind::MongoDb, DataFormat::Csv);
        new_csv.target_mode = TargetMode::New;
        new_csv.new_table_name = "imported_users".into();
        assert!(new_csv.can_submit());
        let new_req = new_csv.build_request().unwrap();
        assert!(new_req.create_table_sql.is_none());
        assert_eq!(new_req.target_table, "imported_users");
    }
}
