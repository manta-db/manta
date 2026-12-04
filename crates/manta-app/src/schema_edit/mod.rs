//! GPUI-free schema editor state model, dialect capability rules, and validation.

pub mod ddl;
pub mod validate;

use std::fmt;

use manta_core::connection::{AccessMode, EngineKind};
use manta_core::driver::{ColumnInfo, ForeignKeyInfo, IndexInfo, ObjectSchema};

pub use ddl::{
    CompiledDdl, build_ddl, build_drop_table_sql, build_live_create_ddl, build_rename_table_sql,
    build_truncate_table_sql,
};
pub use validate::{ValidationIssue, ValidationTarget, validate};

/// Active mode of a schema editor session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EditorMode {
    Create {
        schema: Option<String>,
        table_name: String,
    },
    Alter {
        original: ObjectSchema,
    },
}

/// Sub-tab inside the Structure / New Table editor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum SubTab {
    #[default]
    Columns,
    Indexes,
    ForeignKeys,
    Ddl,
}

/// Foreign key referential action (`ON DELETE` / `ON UPDATE`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum FkAction {
    #[default]
    NoAction,
    Restrict,
    Cascade,
    SetNull,
    SetDefault,
}

impl FkAction {
    /// All standard SQL referential actions in display order.
    pub const ALL: [Self; 5] = [
        Self::NoAction,
        Self::Restrict,
        Self::Cascade,
        Self::SetNull,
        Self::SetDefault,
    ];

    /// SQL keyword representation for DDL generation and UI dropdowns.
    pub fn as_sql(&self) -> &'static str {
        match self {
            Self::NoAction => "NO ACTION",
            Self::Restrict => "RESTRICT",
            Self::Cascade => "CASCADE",
            Self::SetNull => "SET NULL",
            Self::SetDefault => "SET DEFAULT",
        }
    }

    /// Parses a driver-reported referential action string, defaulting to [`FkAction::NoAction`].
    pub fn from_sql(raw: Option<&str>) -> Self {
        let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
            return Self::NoAction;
        };
        if s.eq_ignore_ascii_case("RESTRICT") {
            Self::Restrict
        } else if s.eq_ignore_ascii_case("CASCADE") {
            Self::Cascade
        } else if s.eq_ignore_ascii_case("SET NULL") {
            Self::SetNull
        } else if s.eq_ignore_ascii_case("SET DEFAULT") {
            Self::SetDefault
        } else {
            Self::NoAction
        }
    }
}

impl fmt::Display for FkAction {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_sql())
    }
}

/// Overall diff state for a draft row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum RowState {
    #[default]
    Unchanged,
    Added,
    Modified,
    Dropped,
}

/// Per-cell diff breakdown for a [`ColumnDraft`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ColumnState {
    pub row: RowState,
    pub name_changed: bool,
    pub type_changed: bool,
    pub nullable_changed: bool,
    pub default_changed: bool,
    pub pk_changed: bool,
    pub auto_changed: bool,
}

impl ColumnState {
    /// Returns true if any editable column cell differs from its original snapshot.
    pub fn any_field_changed(&self) -> bool {
        self.name_changed
            || self.type_changed
            || self.nullable_changed
            || self.default_changed
            || self.pk_changed
            || self.auto_changed
    }
}

/// Editable column row in [`SchemaEditorState`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColumnDraft {
    pub id: u64,
    pub original: Option<ColumnInfo>,
    pub name: String,
    pub data_type: String,
    pub nullable: bool,
    pub default_value: Option<String>,
    pub is_primary_key: bool,
    pub is_auto_generated: bool,
    pub is_generated: bool,
    pub on_update_expr: Option<String>,
    pub dropped: bool,
}

impl ColumnDraft {
    fn from_original(id: u64, info: ColumnInfo) -> Self {
        Self {
            id,
            name: info.name.clone(),
            data_type: info.data_type.clone(),
            nullable: info.nullable,
            default_value: info.default_value.clone(),
            is_primary_key: info.is_primary_key,
            is_auto_generated: info.is_auto_generated,
            is_generated: info.is_generated,
            on_update_expr: info.on_update_expr.clone(),
            original: Some(info),
            dropped: false,
        }
    }

    /// Computes per-cell diff flags and the overall row state.
    pub fn state(&self) -> ColumnState {
        if self.dropped {
            return ColumnState {
                row: RowState::Dropped,
                ..Default::default()
            };
        }
        let Some(orig) = &self.original else {
            return ColumnState {
                row: RowState::Added,
                ..Default::default()
            };
        };
        let name_changed = self.name.trim() != orig.name.trim();
        let type_changed = self.data_type.trim() != orig.data_type.trim();
        let nullable_changed = self.nullable != orig.nullable;
        let default_changed = trimmed_non_empty(self.default_value.as_deref())
            != trimmed_non_empty(orig.default_value.as_deref());
        let pk_changed = self.is_primary_key != orig.is_primary_key;
        let auto_changed = self.is_auto_generated != orig.is_auto_generated;
        let modified = name_changed
            || type_changed
            || nullable_changed
            || default_changed
            || pk_changed
            || auto_changed;
        ColumnState {
            row: if modified {
                RowState::Modified
            } else {
                RowState::Unchanged
            },
            name_changed,
            type_changed,
            nullable_changed,
            default_changed,
            pk_changed,
            auto_changed,
        }
    }

    /// Returns the row-level diff status.
    pub fn row_state(&self) -> RowState {
        self.state().row
    }
}

/// Editable index row in [`SchemaEditorState`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexDraft {
    pub id: u64,
    pub original: Option<IndexInfo>,
    pub name: String,
    pub name_custom: bool,
    pub columns: Vec<String>,
    pub is_unique: bool,
    pub is_primary: bool,
    pub constraint_name: Option<String>,
    pub is_immutable: bool,
    pub dropped: bool,
}

impl IndexDraft {
    fn from_original(id: u64, engine: EngineKind, info: IndexInfo) -> Self {
        let is_immutable = is_index_immutable(engine, &info);
        Self {
            id,
            name: info.name.clone(),
            name_custom: true,
            columns: info.columns.clone(),
            is_unique: info.is_unique,
            is_primary: info.is_primary,
            constraint_name: info.constraint_name.clone(),
            is_immutable,
            original: Some(info),
            dropped: false,
        }
    }

    /// Returns the row-level diff status.
    pub fn row_state(&self) -> RowState {
        if self.dropped {
            RowState::Dropped
        } else if self.original.is_none() {
            RowState::Added
        } else {
            RowState::Unchanged
        }
    }
}

/// Editable foreign key row in [`SchemaEditorState`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForeignKeyDraft {
    pub id: u64,
    pub original: Option<ForeignKeyInfo>,
    pub name: String,
    pub name_custom: bool,
    pub columns: Vec<String>,
    pub referenced_table: String,
    pub referenced_columns: Vec<String>,
    pub referenced_database: Option<String>,
    pub on_delete: FkAction,
    pub on_update: FkAction,
    pub dropped: bool,
}

impl ForeignKeyDraft {
    fn from_original(id: u64, info: ForeignKeyInfo) -> Self {
        let on_delete = FkAction::from_sql(info.on_delete.as_deref());
        let on_update = FkAction::from_sql(info.on_update.as_deref());
        Self {
            id,
            name: info.name.clone().unwrap_or_default(),
            name_custom: true,
            columns: info.columns.clone(),
            referenced_table: info.referenced_table.clone(),
            referenced_columns: info.referenced_columns.clone(),
            referenced_database: info.referenced_database.clone(),
            on_delete,
            on_update,
            original: Some(info),
            dropped: false,
        }
    }

    /// Returns the row-level diff status.
    pub fn row_state(&self) -> RowState {
        if self.dropped {
            RowState::Dropped
        } else if self.original.is_none() {
            RowState::Added
        } else {
            RowState::Unchanged
        }
    }
}

/// Engine- and mode-specific schema editing capabilities.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SchemaCapabilities {
    pub can_add_column: bool,
    pub can_rename_column: bool,
    pub can_drop_column: bool,
    pub can_alter_column_def: bool,
    pub can_edit_pk: bool,
    pub can_edit_auto: bool,
    pub can_alter_indexes: bool,
    pub can_alter_foreign_keys: bool,
}

impl SchemaCapabilities {
    /// Computes pure capability flags for `engine` in Create or Alter mode.
    pub fn for_engine(engine: EngineKind, is_create: bool) -> Self {
        if !matches!(
            engine,
            EngineKind::Postgres
                | EngineKind::MySql
                | EngineKind::MariaDb
                | EngineKind::Sqlite
                | EngineKind::DuckDb
        ) {
            return Self::default();
        }
        if is_create {
            return Self {
                can_add_column: true,
                can_rename_column: true,
                can_drop_column: true,
                can_alter_column_def: true,
                can_edit_pk: true,
                // DuckDB has no auto-increment column clause (it needs a sequence).
                can_edit_auto: engine != EngineKind::DuckDb,
                can_alter_indexes: true,
                can_alter_foreign_keys: true,
            };
        }
        match engine {
            EngineKind::Sqlite => Self {
                can_add_column: true,
                can_rename_column: true,
                can_drop_column: true,
                can_alter_column_def: false,
                can_edit_pk: false,
                can_edit_auto: false,
                can_alter_indexes: true,
                can_alter_foreign_keys: false,
            },
            EngineKind::Postgres | EngineKind::MySql | EngineKind::MariaDb => Self {
                can_add_column: true,
                can_rename_column: true,
                can_drop_column: true,
                can_alter_column_def: true,
                can_edit_pk: false,
                can_edit_auto: false,
                can_alter_indexes: true,
                can_alter_foreign_keys: true,
            },
            _ => Self::default(),
        }
    }
}

/// Count breakdown of staged schema changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ChangeSummary {
    pub columns_added: usize,
    pub columns_modified: usize,
    pub columns_dropped: usize,
    pub indexes_added: usize,
    pub indexes_dropped: usize,
    pub fks_added: usize,
    pub fks_dropped: usize,
}

impl ChangeSummary {
    /// Total number of added items across columns, indexes, and foreign keys.
    pub fn added(&self) -> usize {
        self.columns_added + self.indexes_added + self.fks_added
    }

    /// Total number of modified existing items.
    pub fn modified(&self) -> usize {
        self.columns_modified
    }

    /// Total number of dropped existing items across columns, indexes, and foreign keys.
    pub fn dropped(&self) -> usize {
        self.columns_dropped + self.indexes_dropped + self.fks_dropped
    }

    /// Total staged changes across all categories.
    pub fn total(&self) -> usize {
        self.added() + self.modified() + self.dropped()
    }

    /// True if any destructive `DROP` change is staged.
    pub fn has_drops(&self) -> bool {
        self.dropped() > 0
    }

    /// True if no changes are staged.
    pub fn is_empty(&self) -> bool {
        self.total() == 0
    }
}

/// Dirty indicator flags for the sub-tab bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DirtySubTabs {
    pub columns: bool,
    pub indexes: bool,
    pub foreign_keys: bool,
}

impl DirtySubTabs {
    /// True if any sub-tab has staged edits.
    pub fn any(&self) -> bool {
        self.columns || self.indexes || self.foreign_keys
    }
}

/// Unified pure-Rust state model backing Create Table and Alter Table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SchemaEditorState {
    pub engine: EngineKind,
    pub mode: EditorMode,
    pub active_tab: SubTab,
    pub columns: Vec<ColumnDraft>,
    pub indexes: Vec<IndexDraft>,
    pub foreign_keys: Vec<ForeignKeyDraft>,
    next_id: u64,
}

impl SchemaEditorState {
    /// Starts a new Create Table draft pre-seeded with an auto-increment `id` primary key.
    pub fn new_create(engine: EngineKind, schema: Option<String>) -> Self {
        let mut state = Self {
            engine,
            mode: EditorMode::Create {
                schema,
                table_name: String::new(),
            },
            active_tab: SubTab::Columns,
            columns: Vec::new(),
            indexes: Vec::new(),
            foreign_keys: Vec::new(),
            next_id: 1,
        };
        state.seed_create_id_column();
        state
    }

    /// Starts an Alter Table draft mirroring an introspected [`ObjectSchema`].
    pub fn new_alter(engine: EngineKind, original: ObjectSchema) -> Self {
        let mut next_id = 1u64;
        let mut alloc = || {
            let id = next_id;
            next_id += 1;
            id
        };
        let columns = original
            .columns
            .iter()
            .cloned()
            .map(|c| ColumnDraft::from_original(alloc(), c))
            .collect();
        let indexes = original
            .indexes
            .iter()
            .cloned()
            .map(|i| IndexDraft::from_original(alloc(), engine, i))
            .collect();
        let foreign_keys = original
            .foreign_keys
            .iter()
            .cloned()
            .map(|f| ForeignKeyDraft::from_original(alloc(), f))
            .collect();
        Self {
            engine,
            mode: EditorMode::Alter { original },
            active_tab: SubTab::Columns,
            columns,
            indexes,
            foreign_keys,
            next_id,
        }
    }

    fn alloc_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    fn seed_create_id_column(&mut self) {
        let id = self.alloc_id();
        let data_type = match self.engine {
            EngineKind::Sqlite => "INTEGER",
            _ => "bigint",
        };
        self.columns.push(ColumnDraft {
            id,
            original: None,
            name: "id".to_string(),
            data_type: data_type.to_string(),
            nullable: false,
            default_value: None,
            is_primary_key: true,
            is_auto_generated: self.engine != EngineKind::DuckDb,
            is_generated: false,
            on_update_expr: None,
            dropped: false,
        });
    }

    /// Returns true if the editor is in Create Table mode.
    pub fn is_create(&self) -> bool {
        matches!(self.mode, EditorMode::Create { .. })
    }

    /// Returns true if the inspected object in Alter mode is a view or materialized view.
    pub fn is_view(&self) -> bool {
        match &self.mode {
            EditorMode::Create { .. } => false,
            EditorMode::Alter { original } => original.kind.to_ascii_lowercase().contains("view"),
        }
    }

    /// Returns the bare table name in either Create or Alter mode.
    pub fn table_name(&self) -> &str {
        match &self.mode {
            EditorMode::Create { table_name, .. } => table_name.as_str(),
            EditorMode::Alter { original } => original.name.as_str(),
        }
    }

    /// Returns the optional schema name in either Create or Alter mode.
    pub fn schema_name(&self) -> Option<&str> {
        match &self.mode {
            EditorMode::Create { schema, .. } => schema.as_deref(),
            EditorMode::Alter { original } => original.schema.as_deref(),
        }
    }

    /// Updates the target table name in Create mode and refreshes auto-generated index/FK names.
    pub fn set_table_name(&mut self, name: impl Into<String>) {
        if let EditorMode::Create { table_name, .. } = &mut self.mode {
            *table_name = name.into();
            self.refresh_auto_names();
        }
    }

    /// Updates the target schema in Create mode.
    pub fn set_schema(&mut self, new_schema: Option<String>) {
        if let EditorMode::Create { schema, .. } = &mut self.mode {
            *schema = new_schema;
        }
    }

    /// Returns editing capabilities for the current engine, mode, and object kind.
    pub fn capabilities(&self) -> SchemaCapabilities {
        if self.is_view() {
            return SchemaCapabilities::default();
        }
        SchemaCapabilities::for_engine(self.engine, self.is_create())
    }

    /// Returns true when editing is blocked by connection access policy or object kind.
    pub fn is_read_only(&self, access: AccessMode) -> bool {
        access == AccessMode::ReadOnly || self.is_view()
    }

    /// Returns true if this column's type, nullability, and default can currently be edited.
    pub fn can_edit_column_def(&self, id: u64) -> bool {
        if self.is_view() {
            return false;
        }
        let caps = self.capabilities();
        self.columns.iter().find(|c| c.id == id).is_some_and(|c| {
            !c.dropped && !c.is_generated && (c.original.is_none() || caps.can_alter_column_def)
        })
    }

    /// Appends a new column draft and returns its stable row id (or `0` if disallowed).
    pub fn add_column(&mut self) -> u64 {
        if !self.capabilities().can_add_column {
            return 0;
        }
        let id = self.alloc_id();
        self.columns.push(ColumnDraft {
            id,
            original: None,
            name: String::new(),
            data_type: String::new(),
            nullable: true,
            default_value: None,
            is_primary_key: false,
            is_auto_generated: false,
            is_generated: false,
            on_update_expr: None,
            dropped: false,
        });
        id
    }

    /// Updates the name of column `id` when renaming is permitted.
    pub fn update_column_name(&mut self, id: u64, name: impl Into<String>) {
        let caps = self.capabilities();
        let Some(col) = self.columns.iter_mut().find(|c| c.id == id) else {
            return;
        };
        if col.dropped || (col.original.is_some() && !caps.can_rename_column) {
            return;
        }
        col.name = name.into();
    }

    /// Updates the SQL data type of column `id` when definition editing is permitted.
    pub fn update_column_type(&mut self, id: u64, data_type: impl Into<String>) {
        if !self.can_edit_column_def(id) {
            return;
        }
        if let Some(col) = self.columns.iter_mut().find(|c| c.id == id) {
            col.data_type = data_type.into();
        }
    }

    /// Toggles `nullable` on column `id`, keeping primary-key columns `NOT NULL` in Create mode.
    pub fn toggle_column_nullable(&mut self, id: u64) {
        if !self.can_edit_column_def(id) {
            return;
        }
        let is_create = self.is_create();
        if let Some(col) = self.columns.iter_mut().find(|c| c.id == id) {
            if is_create && col.is_primary_key {
                col.nullable = false;
                return;
            }
            col.nullable = !col.nullable;
        }
    }

    /// Updates the default expression of column `id`, normalizing whitespace-only strings to `None`.
    pub fn update_column_default(&mut self, id: u64, default_value: Option<String>) {
        if !self.can_edit_column_def(id) {
            return;
        }
        if let Some(col) = self.columns.iter_mut().find(|c| c.id == id) {
            col.default_value = default_value.filter(|s| !s.trim().is_empty());
        }
    }

    /// Toggles primary-key membership on column `id` in Create mode, forcing `nullable = false`.
    pub fn toggle_column_pk(&mut self, id: u64) {
        if !self.capabilities().can_edit_pk {
            return;
        }
        let engine = self.engine;
        let Some(col) = self.columns.iter_mut().find(|c| c.id == id) else {
            return;
        };
        if col.dropped {
            return;
        }
        col.is_primary_key = !col.is_primary_key;
        if col.is_primary_key {
            col.nullable = false;
        } else if engine == EngineKind::Sqlite {
            col.is_auto_generated = false;
        }
    }

    /// Toggles auto-increment on column `id` in Create mode, enforcing single integer column
    /// (and sole `INTEGER PRIMARY KEY` on SQLite).
    pub fn toggle_column_auto(&mut self, id: u64) {
        if !self.capabilities().can_edit_auto {
            return;
        }
        let pk_count = self
            .columns
            .iter()
            .filter(|c| !c.dropped && c.is_primary_key)
            .count();
        let Some(target) = self.columns.iter().find(|c| c.id == id) else {
            return;
        };
        if target.dropped {
            return;
        }
        if target.is_auto_generated {
            if let Some(col) = self.columns.iter_mut().find(|c| c.id == id) {
                col.is_auto_generated = false;
            }
            return;
        }

        let eligible = if self.engine == EngineKind::Sqlite {
            target.is_primary_key
                && pk_count == 1
                && target.data_type.trim().eq_ignore_ascii_case("integer")
        } else {
            is_integer_type(self.engine, &target.data_type)
        };
        if !eligible {
            return;
        }

        for col in &mut self.columns {
            col.is_auto_generated = col.id == id;
        }
    }

    /// Restores an existing column to its original snapshot and clears its `dropped` flag.
    pub fn revert_column(&mut self, id: u64) {
        if self.is_view() {
            return;
        }
        if let Some(col) = self.columns.iter_mut().find(|c| c.id == id)
            && let Some(orig) = col.original.clone()
        {
            *col = ColumnDraft::from_original(id, orig);
        }
    }

    /// Marks/unmarks an existing column for drop, or deletes a newly added column immediately.
    pub fn toggle_drop_column(&mut self, id: u64) {
        if !self.capabilities().can_drop_column {
            return;
        }
        let Some(pos) = self.columns.iter().position(|c| c.id == id) else {
            return;
        };
        if self.columns[pos].original.is_none() {
            self.columns.remove(pos);
        } else {
            self.columns[pos].dropped = !self.columns[pos].dropped;
        }
    }

    /// Appends a new index draft and returns its stable row id (or `0` if disallowed).
    pub fn add_index(&mut self) -> u64 {
        if !self.capabilities().can_alter_indexes {
            return 0;
        }
        let id = self.alloc_id();
        self.indexes.push(IndexDraft {
            id,
            original: None,
            name: String::new(),
            name_custom: false,
            columns: Vec::new(),
            is_unique: false,
            is_primary: false,
            constraint_name: None,
            is_immutable: false,
            dropped: false,
        });
        id
    }

    /// Sets a custom name for a newly added index `id` and disables auto-naming for it.
    pub fn update_index_name(&mut self, id: u64, name: impl Into<String>) {
        if !self.capabilities().can_alter_indexes {
            return;
        }
        let Some(idx) = self.indexes.iter_mut().find(|i| i.id == id) else {
            return;
        };
        if idx.original.is_some() || idx.dropped {
            return;
        }
        idx.name = name.into();
        idx.name_custom = true;
    }

    /// Sets the column list on a newly added index `id` and refreshes its auto-generated name
    /// unless the user edited the name manually.
    pub fn set_index_columns(&mut self, id: u64, columns: Vec<String>) {
        if !self.capabilities().can_alter_indexes {
            return;
        }
        let table = self.table_name().to_string();
        let Some(idx) = self.indexes.iter_mut().find(|i| i.id == id) else {
            return;
        };
        if idx.original.is_some() || idx.dropped {
            return;
        }
        idx.columns = columns;
        if !idx.name_custom {
            idx.name = auto_name("idx", &table, &idx.columns);
        }
    }

    /// Toggles `UNIQUE` on a newly added index `id`.
    pub fn toggle_index_unique(&mut self, id: u64) {
        if !self.capabilities().can_alter_indexes {
            return;
        }
        let Some(idx) = self.indexes.iter_mut().find(|i| i.id == id) else {
            return;
        };
        if idx.original.is_some() || idx.dropped {
            return;
        }
        idx.is_unique = !idx.is_unique;
    }

    /// Marks/unmarks a droppable existing index for drop, or removes a newly added index.
    pub fn toggle_drop_index(&mut self, id: u64) {
        if !self.capabilities().can_alter_indexes {
            return;
        }
        let Some(pos) = self.indexes.iter().position(|i| i.id == id) else {
            return;
        };
        if self.indexes[pos].original.is_none() {
            self.indexes.remove(pos);
        } else if !self.indexes[pos].is_immutable && !self.indexes[pos].is_primary {
            self.indexes[pos].dropped = !self.indexes[pos].dropped;
        }
    }

    /// Appends a new foreign key draft and returns its stable row id (or `0` if disallowed).
    pub fn add_foreign_key(&mut self) -> u64 {
        if !self.capabilities().can_alter_foreign_keys {
            return 0;
        }
        let id = self.alloc_id();
        self.foreign_keys.push(ForeignKeyDraft {
            id,
            original: None,
            name: String::new(),
            name_custom: false,
            columns: Vec::new(),
            referenced_table: String::new(),
            referenced_columns: Vec::new(),
            referenced_database: None,
            on_delete: FkAction::NoAction,
            on_update: FkAction::NoAction,
            dropped: false,
        });
        id
    }

    /// Sets a custom constraint name for a newly added foreign key `id`.
    pub fn update_fk_name(&mut self, id: u64, name: impl Into<String>) {
        if !self.capabilities().can_alter_foreign_keys {
            return;
        }
        let Some(fk) = self.foreign_keys.iter_mut().find(|f| f.id == id) else {
            return;
        };
        if fk.original.is_some() || fk.dropped {
            return;
        }
        fk.name = name.into();
        fk.name_custom = true;
    }

    /// Sets the local columns for a newly added foreign key `id` and refreshes its auto-name
    /// unless manually edited.
    pub fn set_fk_columns(&mut self, id: u64, columns: Vec<String>) {
        if !self.capabilities().can_alter_foreign_keys {
            return;
        }
        let table = self.table_name().to_string();
        let Some(fk) = self.foreign_keys.iter_mut().find(|f| f.id == id) else {
            return;
        };
        if fk.original.is_some() || fk.dropped {
            return;
        }
        fk.columns = columns;
        if !fk.name_custom {
            fk.name = auto_name("fk", &table, &fk.columns);
        }
    }

    /// Sets the target table and referenced columns for a newly added foreign key `id`.
    pub fn set_fk_target(&mut self, id: u64, table: impl Into<String>, columns: Vec<String>) {
        if !self.capabilities().can_alter_foreign_keys {
            return;
        }
        let Some(fk) = self.foreign_keys.iter_mut().find(|f| f.id == id) else {
            return;
        };
        if fk.original.is_some() || fk.dropped {
            return;
        }
        fk.referenced_table = table.into();
        fk.referenced_columns = columns;
    }

    /// Sets `ON DELETE` action for a newly added foreign key `id`.
    pub fn set_fk_on_delete(&mut self, id: u64, action: FkAction) {
        if !self.capabilities().can_alter_foreign_keys {
            return;
        }
        let Some(fk) = self.foreign_keys.iter_mut().find(|f| f.id == id) else {
            return;
        };
        if fk.original.is_some() || fk.dropped {
            return;
        }
        fk.on_delete = action;
    }

    /// Sets `ON UPDATE` action for a newly added foreign key `id`.
    pub fn set_fk_on_update(&mut self, id: u64, action: FkAction) {
        if !self.capabilities().can_alter_foreign_keys {
            return;
        }
        let Some(fk) = self.foreign_keys.iter_mut().find(|f| f.id == id) else {
            return;
        };
        if fk.original.is_some() || fk.dropped {
            return;
        }
        fk.on_update = action;
    }

    /// Marks/unmarks an existing foreign key for drop, or deletes a newly added one immediately.
    pub fn toggle_drop_fk(&mut self, id: u64) {
        if !self.capabilities().can_alter_foreign_keys {
            return;
        }
        let Some(pos) = self.foreign_keys.iter().position(|f| f.id == id) else {
            return;
        };
        if self.foreign_keys[pos].original.is_none() {
            self.foreign_keys.remove(pos);
        } else {
            self.foreign_keys[pos].dropped = !self.foreign_keys[pos].dropped;
        }
    }

    /// Discards all staged edits, restoring the initial Create or Alter snapshot.
    pub fn discard_all(&mut self) {
        let active_tab = self.active_tab;
        match &self.mode {
            EditorMode::Create { schema, .. } => {
                *self = Self::new_create(self.engine, schema.clone());
            }
            EditorMode::Alter { original } => {
                *self = Self::new_alter(self.engine, original.clone());
            }
        }
        self.active_tab = active_tab;
    }

    /// Returns a breakdown of all staged additions, modifications, and drops.
    pub fn summary(&self) -> ChangeSummary {
        let mut s = ChangeSummary::default();
        for col in &self.columns {
            match col.row_state() {
                RowState::Added => s.columns_added += 1,
                RowState::Modified => s.columns_modified += 1,
                RowState::Dropped => s.columns_dropped += 1,
                RowState::Unchanged => {}
            }
        }
        for idx in &self.indexes {
            match idx.row_state() {
                RowState::Added => s.indexes_added += 1,
                RowState::Dropped => s.indexes_dropped += 1,
                RowState::Modified | RowState::Unchanged => {}
            }
        }
        for fk in &self.foreign_keys {
            match fk.row_state() {
                RowState::Added => s.fks_added += 1,
                RowState::Dropped => s.fks_dropped += 1,
                RowState::Modified | RowState::Unchanged => {}
            }
        }
        s
    }

    /// Returns true if any staged schema edit (or non-empty Create table name) is present.
    pub fn has_changes(&self) -> bool {
        !self.summary().is_empty()
            || matches!(&self.mode, EditorMode::Create { table_name, .. } if !table_name.trim().is_empty())
    }

    /// Returns which sub-tabs currently contain staged changes.
    pub fn dirty_tabs(&self) -> DirtySubTabs {
        let s = self.summary();
        DirtySubTabs {
            columns: s.columns_added + s.columns_modified + s.columns_dropped > 0,
            indexes: s.indexes_added + s.indexes_dropped > 0,
            foreign_keys: s.fks_added + s.fks_dropped > 0,
        }
    }

    /// Returns current non-dropped column names in table order, reflecting renames and additions.
    pub fn effective_column_names(&self) -> Vec<String> {
        self.columns
            .iter()
            .filter(|c| !c.dropped)
            .map(|c| c.name.clone())
            .collect()
    }

    /// Validates the current draft state and returns any blocking issues.
    pub fn validate(&self) -> Vec<ValidationIssue> {
        validate(self)
    }

    fn refresh_auto_names(&mut self) {
        let table = self.table_name().to_string();
        for idx in &mut self.indexes {
            if idx.original.is_none() && !idx.name_custom {
                idx.name = auto_name("idx", &table, &idx.columns);
            }
        }
        for fk in &mut self.foreign_keys {
            if fk.original.is_none() && !fk.name_custom {
                fk.name = auto_name("fk", &table, &fk.columns);
            }
        }
    }
}

/// Curated common SQL column types for the type-picker popover per engine.
pub fn type_presets(engine: EngineKind) -> &'static [&'static str] {
    match engine {
        EngineKind::Postgres => &[
            "bigint",
            "integer",
            "smallint",
            "text",
            "varchar(255)",
            "boolean",
            "numeric(10,2)",
            "double precision",
            "timestamptz",
            "timestamp",
            "date",
            "uuid",
            "jsonb",
            "json",
            "bytea",
        ],
        EngineKind::MySql | EngineKind::MariaDb => &[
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
        ],
        EngineKind::Sqlite => &["INTEGER", "TEXT", "REAL", "BLOB", "NUMERIC"],
        EngineKind::DuckDb => &[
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
        ],
        _ => &[],
    }
}

pub(crate) fn trimmed_non_empty(s: Option<&str>) -> Option<&str> {
    s.map(str::trim).filter(|v| !v.is_empty())
}

pub(crate) fn names_equal(engine: EngineKind, a: &str, b: &str) -> bool {
    if engine == EngineKind::Postgres {
        a == b
    } else {
        a.eq_ignore_ascii_case(b)
    }
}

pub(crate) fn is_integer_type(engine: EngineKind, data_type: &str) -> bool {
    let trimmed = data_type.trim();
    if trimmed.is_empty() {
        return false;
    }
    match engine {
        EngineKind::Sqlite => trimmed.eq_ignore_ascii_case("integer"),
        EngineKind::Postgres => {
            let base = trimmed
                .split(['(', ' '])
                .next()
                .unwrap_or("")
                .to_ascii_lowercase();
            matches!(
                base.as_str(),
                "smallint"
                    | "integer"
                    | "int"
                    | "int2"
                    | "int4"
                    | "int8"
                    | "bigint"
                    | "smallserial"
                    | "serial"
                    | "serial2"
                    | "serial4"
                    | "serial8"
                    | "bigserial"
            )
        }
        EngineKind::MySql | EngineKind::MariaDb => {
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
        _ => false,
    }
}

fn is_index_immutable(engine: EngineKind, idx: &IndexInfo) -> bool {
    idx.is_primary
        || idx.is_immutable
        || (engine == EngineKind::Sqlite
            && idx
                .name
                .as_bytes()
                .get(..17)
                .is_some_and(|b| b.eq_ignore_ascii_case(b"sqlite_autoindex_")))
}

fn auto_name(prefix: &str, table: &str, columns: &[String]) -> String {
    if columns.is_empty() {
        return String::new();
    }
    let cols = columns.join("_");
    let tbl = table.trim();
    if tbl.is_empty() {
        format!("{prefix}_{cols}")
    } else {
        format!("{prefix}_{tbl}_{cols}")
    }
}
