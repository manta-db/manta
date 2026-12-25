use manta_app::schema_edit::{
    build_ddl, build_live_create_ddl, type_presets, ColumnState, EditorMode, FkAction, RowState,
    SchemaEditorState, SubTab, ValidationTarget,
};
use manta_core::connection::{AccessMode, EngineKind};
use manta_core::driver::{ColumnInfo, ForeignKeyInfo, IndexInfo, ObjectSchema};

fn sample_column(name: &str, data_type: &str) -> ColumnInfo {
    ColumnInfo {
        name: name.to_string(),
        data_type: data_type.to_string(),
        nullable: true,
        is_primary_key: false,
        default_value: None,
        is_auto_generated: false,
        origin: None,
        is_generated: false,
        on_update_expr: None,
        enum_values: Vec::new(),
    }
}

fn sample_orders_schema() -> ObjectSchema {
    ObjectSchema {
        name: "orders".to_string(),
        schema: Some("public".to_string()),
        kind: "table".to_string(),
        columns: vec![
            ColumnInfo {
                is_primary_key: true,
                is_auto_generated: true,
                nullable: false,
                ..sample_column("id", "bigint")
            },
            ColumnInfo {
                nullable: false,
                default_value: Some("'pending'".to_string()),
                ..sample_column("status", "text")
            },
            sample_column("ref_id", "bigint"),
        ],
        indexes: vec![
            IndexInfo {
                name: "orders_pkey".to_string(),
                columns: vec!["id".to_string()],
                is_unique: true,
                is_primary: true,
                constraint_name: None,
                is_immutable: false,
                ..Default::default()
            },
            IndexInfo {
                name: "idx_orders_status".to_string(),
                columns: vec!["status".to_string()],
                is_unique: false,
                is_primary: false,
                constraint_name: None,
                is_immutable: false,
                ..Default::default()
            },
        ],
        foreign_keys: vec![ForeignKeyInfo {
            name: Some("fk_orders_ref".to_string()),
            columns: vec!["ref_id".to_string()],
            referenced_table: "customers".to_string(),
            referenced_columns: vec!["id".to_string()],
            referenced_database: None,
            on_delete: Some("CASCADE".to_string()),
            on_update: Some("NO ACTION".to_string()),
        }],
    }
}

#[test]
fn new_create_preseeds_id_and_enforces_pk_and_auto_rules() {
    let pg = SchemaEditorState::new_create(EngineKind::Postgres, Some("public".into()));
    assert!(matches!(
        pg.mode,
        EditorMode::Create {
            schema: Some(ref s),
            ref table_name
        } if s == "public" && table_name.is_empty()
    ));
    assert_eq!(pg.active_tab, SubTab::Columns);
    assert_eq!(pg.columns.len(), 1);
    assert_eq!(pg.columns[0].name, "id");
    assert_eq!(pg.columns[0].data_type, "bigint");
    assert!(!pg.columns[0].nullable);
    assert!(pg.columns[0].is_primary_key);
    assert!(pg.columns[0].is_auto_generated);

    let mysql = SchemaEditorState::new_create(EngineKind::MySql, None);
    assert_eq!(mysql.columns[0].data_type, "bigint");
    assert!(mysql.columns[0].is_primary_key);
    assert!(mysql.columns[0].is_auto_generated);

    let sqlite = SchemaEditorState::new_create(EngineKind::Sqlite, None);
    assert_eq!(sqlite.columns[0].data_type, "INTEGER");
    assert!(sqlite.columns[0].is_primary_key);
    assert!(sqlite.columns[0].is_auto_generated);

    // DuckDB has no auto-increment clause: a plain BIGINT key, and the toggle is off.
    let mut duck = SchemaEditorState::new_create(EngineKind::DuckDb, Some("main".into()));
    duck.mode = EditorMode::Create {
        schema: Some("main".into()),
        table_name: "t".into(),
    };
    assert!(duck.columns[0].is_primary_key);
    assert!(!duck.columns[0].is_auto_generated);
    assert!(!duck.capabilities().can_edit_auto);
    let ddl = build_live_create_ddl(&duck);
    assert!(ddl.contains("CREATE TABLE \"t\""), "{ddl}");
    assert!(ddl.contains("\"id\" bigint"), "{ddl}");
    assert!(!ddl.contains("AUTO"), "{ddl}");

    // Toggling PK forces nullable = false and prevents toggling nullable true while PK is true.
    let mut state = SchemaEditorState::new_create(EngineKind::Postgres, None);
    let text_col = state.add_column();
    state.update_column_name(text_col, "email");
    state.update_column_type(text_col, "text");
    assert!(state.columns[1].nullable);
    state.toggle_column_pk(text_col);
    assert!(state.columns[1].is_primary_key);
    assert!(!state.columns[1].nullable);
    state.toggle_column_nullable(text_col);
    assert!(!state.columns[1].nullable);

    // Auto-increment refuses non-integer types.
    state.toggle_column_auto(text_col);
    assert!(!state.columns[1].is_auto_generated);
    assert!(state.columns[0].is_auto_generated);

    // On PG, enabling auto on a second integer column transfers the single auto flag.
    let seq_col = state.add_column();
    state.update_column_name(seq_col, "seq");
    state.update_column_type(seq_col, "integer");
    state.toggle_column_auto(seq_col);
    assert!(!state.columns[0].is_auto_generated);
    assert!(state.columns[2].is_auto_generated);

    // On SQLite, auto-increment requires sole INTEGER PRIMARY KEY.
    let mut sq = SchemaEditorState::new_create(EngineKind::Sqlite, None);
    let extra = sq.add_column();
    sq.update_column_name(extra, "seq");
    sq.update_column_type(extra, "INTEGER");
    // Not a PK -> auto stays false.
    sq.toggle_column_auto(extra);
    assert!(!sq.columns[1].is_auto_generated);
    assert!(sq.columns[0].is_auto_generated);
    // Make extra a second PK -> composite PK means neither can enable auto.
    sq.toggle_column_pk(extra);
    sq.toggle_column_auto(extra);
    assert!(!sq.columns[1].is_auto_generated);
    // Remove PK from id so extra is the sole INTEGER PK -> auto now succeeds.
    sq.toggle_column_pk(sq.columns[0].id);
    assert!(!sq.columns[0].is_auto_generated);
    sq.toggle_column_auto(extra);
    assert!(sq.columns[1].is_auto_generated);
}

#[test]
fn new_alter_tracks_edits_reverts_drops_and_discards() {
    let mut state = SchemaEditorState::new_alter(EngineKind::Postgres, sample_orders_schema());
    assert!(!state.has_changes());
    assert_eq!(state.columns.len(), 3);
    assert_eq!(state.indexes.len(), 2);
    assert_eq!(state.foreign_keys.len(), 1);
    assert_eq!(state.foreign_keys[0].on_delete, FkAction::Cascade);
    assert_eq!(state.foreign_keys[0].on_update, FkAction::NoAction);

    let status_id = state.columns[1].id;
    state.update_column_type(status_id, "varchar(64)");
    state.toggle_column_nullable(status_id);
    state.update_column_default(status_id, Some("'active'".into()));

    let col_state = state.columns[1].state();
    assert_eq!(
        col_state,
        ColumnState {
            row: RowState::Modified,
            name_changed: false,
            type_changed: true,
            nullable_changed: true,
            default_changed: true,
            pk_changed: false,
            auto_changed: false,
        }
    );
    assert!(state.has_changes());
    assert!(state.dirty_tabs().columns);
    assert!(!state.dirty_tabs().indexes);
    assert_eq!(state.summary().columns_modified, 1);

    // Revert restores original values.
    state.revert_column(status_id);
    assert!(!state.has_changes());
    assert_eq!(state.columns[1].data_type, "text");
    assert!(!state.columns[1].nullable);
    assert_eq!(state.columns[1].default_value.as_deref(), Some("'pending'"));
    assert_eq!(state.columns[1].row_state(), RowState::Unchanged);

    // Newly added column is deleted immediately when toggle_drop_column is called.
    let added_id = state.add_column();
    assert_eq!(state.columns.len(), 4);
    assert_eq!(state.columns[3].row_state(), RowState::Added);
    state.toggle_drop_column(added_id);
    assert_eq!(state.columns.len(), 3);
    assert!(!state.has_changes());

    // Existing column is marked/unmarked dropped.
    let ref_id = state.columns[2].id;
    state.toggle_drop_column(ref_id);
    assert!(state.columns[2].dropped);
    assert_eq!(state.columns[2].row_state(), RowState::Dropped);
    assert_eq!(state.summary().columns_dropped, 1);
    state.toggle_drop_column(ref_id);
    assert!(!state.columns[2].dropped);
    assert!(!state.has_changes());

    // discard_all clears mixed changes.
    state.update_column_name(status_id, "state");
    state.add_column();
    let idx_id = state.indexes[1].id;
    state.toggle_drop_index(idx_id);
    assert!(state.has_changes());
    state.discard_all();
    assert!(!state.has_changes());
    assert_eq!(state.columns.len(), 3);
    assert_eq!(state.columns[1].name, "status");
    assert!(!state.indexes[1].dropped);
}

#[test]
fn capabilities_and_read_only_rules() {
    let sqlite_alter = SchemaEditorState::new_alter(EngineKind::Sqlite, sample_orders_schema());
    let sq_caps = sqlite_alter.capabilities();
    assert!(sq_caps.can_add_column);
    assert!(sq_caps.can_rename_column);
    assert!(sq_caps.can_drop_column);
    assert!(sq_caps.can_alter_indexes);
    assert!(!sq_caps.can_alter_column_def);
    assert!(!sq_caps.can_alter_foreign_keys);
    assert!(!sq_caps.can_edit_pk);
    assert!(!sq_caps.can_edit_auto);

    for engine in [EngineKind::Postgres, EngineKind::MySql, EngineKind::MariaDb] {
        let alter = SchemaEditorState::new_alter(engine, sample_orders_schema());
        let caps = alter.capabilities();
        assert!(caps.can_alter_column_def);
        assert!(caps.can_alter_foreign_keys);
        assert!(!caps.can_edit_pk);
        assert!(!caps.can_edit_auto);
    }

    for engine in [
        EngineKind::Postgres,
        EngineKind::MySql,
        EngineKind::MariaDb,
        EngineKind::Sqlite,
    ] {
        let create = SchemaEditorState::new_create(engine, None);
        let caps = create.capabilities();
        assert!(caps.can_alter_column_def);
        assert!(caps.can_alter_foreign_keys);
        assert!(caps.can_edit_pk);
        assert!(caps.can_edit_auto);
        assert!(!create.is_read_only(AccessMode::ApprovalRequired));
        assert!(create.is_read_only(AccessMode::ReadOnly));
    }

    let mut view_schema = sample_orders_schema();
    view_schema.kind = "view".to_string();
    let mut view_state = SchemaEditorState::new_alter(EngineKind::Postgres, view_schema);
    assert!(view_state.is_read_only(AccessMode::AutoApprove));
    assert!(view_state.is_read_only(AccessMode::ReadOnly));
    view_state.add_column();
    assert_eq!(view_state.columns.len(), 3);
}

#[test]
fn locked_fields_and_immutable_indexes_ignore_mutations() {
    // SQLite Alter locks existing column type/null/default and all FK operations,
    // while allowing definition edits on newly added columns.
    let mut sq = SchemaEditorState::new_alter(EngineKind::Sqlite, sample_orders_schema());
    let existing_id = sq.columns[1].id;
    sq.update_column_type(existing_id, "varchar(10)");
    sq.toggle_column_nullable(existing_id);
    sq.update_column_default(existing_id, Some("'x'".into()));
    assert_eq!(sq.columns[1].data_type, "text");
    assert!(!sq.columns[1].nullable);
    assert_eq!(sq.columns[1].default_value.as_deref(), Some("'pending'"));

    let fk_id = sq.foreign_keys[0].id;
    sq.toggle_drop_fk(fk_id);
    assert!(!sq.foreign_keys[0].dropped);
    sq.add_foreign_key();
    assert_eq!(sq.foreign_keys.len(), 1);

    // Newly added column in SQLite Alter CAN set type/null/default.
    let new_col = sq.add_column();
    sq.update_column_name(new_col, "note");
    sq.update_column_type(new_col, "TEXT");
    sq.toggle_column_nullable(new_col);
    sq.update_column_default(new_col, Some("''".into()));
    assert_eq!(sq.columns[3].data_type, "TEXT");
    assert!(!sq.columns[3].nullable);
    assert_eq!(sq.columns[3].default_value.as_deref(), Some("''"));

    // Generated column on PG ignores type/null/default edits, allows rename/drop.
    let mut pg_schema = sample_orders_schema();
    pg_schema.columns.push(ColumnInfo {
        is_generated: true,
        ..sample_column("full_label", "text")
    });
    pg_schema.indexes.push(IndexInfo {
        name: "excl_orders".to_string(),
        columns: vec!["status".to_string()],
        is_unique: false,
        is_primary: false,
        constraint_name: None,
        is_immutable: true,
        ..Default::default()
    });
    let mut pg = SchemaEditorState::new_alter(EngineKind::Postgres, pg_schema);
    let gen_id = pg.columns[3].id;
    pg.update_column_type(gen_id, "varchar(50)");
    pg.toggle_column_nullable(gen_id);
    pg.update_column_default(gen_id, Some("'nope'".into()));
    assert_eq!(pg.columns[3].data_type, "text");
    assert!(pg.columns[3].nullable);
    assert_eq!(pg.columns[3].default_value, None);
    pg.update_column_name(gen_id, "display_label");
    assert_eq!(pg.columns[3].name, "display_label");

    // Primary and is_immutable PG indexes cannot be dropped.
    let pkey_id = pg.indexes[0].id;
    let excl_id = pg.indexes[2].id;
    pg.toggle_drop_index(pkey_id);
    pg.toggle_drop_index(excl_id);
    assert!(!pg.indexes[0].dropped);
    assert!(!pg.indexes[2].dropped);

    // SQLite sqlite_autoindex_* cannot be dropped.
    let mut sq_auto = sample_orders_schema();
    sq_auto.indexes.push(IndexInfo {
        name: "sqlite_autoindex_orders_1".to_string(),
        columns: vec!["status".to_string()],
        is_unique: true,
        is_primary: false,
        constraint_name: None,
        is_immutable: false,
        ..Default::default()
    });
    let mut sq_state = SchemaEditorState::new_alter(EngineKind::Sqlite, sq_auto);
    let auto_idx_id = sq_state.indexes[2].id;
    sq_state.toggle_drop_index(auto_idx_id);
    assert!(!sq_state.indexes[2].dropped);

    // Multi-byte UTF-8 index name spanning byte 17 must not panic and remains droppable.
    let mut sq_utf8 = sample_orders_schema();
    sq_utf8.indexes.push(IndexInfo {
        name: "ααααααααα".to_string(),
        columns: vec!["status".to_string()],
        is_unique: false,
        is_primary: false,
        constraint_name: None,
        is_immutable: false,
        ..Default::default()
    });
    let mut sq_utf8_state = SchemaEditorState::new_alter(EngineKind::Sqlite, sq_utf8);
    let utf8_idx_id = sq_utf8_state.indexes[2].id;
    assert!(!sq_utf8_state.indexes[2].is_immutable);
    sq_utf8_state.toggle_drop_index(utf8_idx_id);
    assert!(sq_utf8_state.indexes[2].dropped);
}

#[test]
fn index_and_fk_auto_naming_stops_after_custom_edit() {
    let mut state = SchemaEditorState::new_create(EngineKind::Postgres, None);
    state.set_table_name("orders");
    let c1 = state.add_column();
    state.update_column_name(c1, "status");
    let c2 = state.add_column();
    state.update_column_name(c2, "customer_id");

    let idx_id = state.add_index();
    state.set_index_columns(idx_id, vec!["status".into(), "customer_id".into()]);
    assert_eq!(state.indexes[0].name, "idx_orders_status_customer_id");
    assert!(!state.indexes[0].name_custom);

    state.update_index_name(idx_id, "my_custom_idx");
    assert!(state.indexes[0].name_custom);
    state.set_index_columns(idx_id, vec!["status".into()]);
    assert_eq!(state.indexes[0].name, "my_custom_idx");

    let fk_id = state.add_foreign_key();
    state.set_fk_columns(fk_id, vec!["customer_id".into()]);
    assert_eq!(state.foreign_keys[0].name, "fk_orders_customer_id");
    assert!(!state.foreign_keys[0].name_custom);
    state.update_fk_name(fk_id, "fk_custom");
    assert!(state.foreign_keys[0].name_custom);
    state.set_fk_columns(fk_id, vec!["status".into(), "customer_id".into()]);
    assert_eq!(state.foreign_keys[0].name, "fk_custom");
}

#[test]
fn validation_rules_catch_all_invalid_states() {
    // 1. Blank table name in Create mode -> ValidationTarget::Header.
    let mut create = SchemaEditorState::new_create(EngineKind::Postgres, None);
    let issues = create.validate();
    assert!(issues
        .iter()
        .any(|i| i.target == ValidationTarget::Header));
    create.set_table_name("users");
    assert!(create.validate().is_empty());

    // 2. Dropping the last remaining column -> error.
    let id_col = create.columns[0].id;
    let mut single_alter = SchemaEditorState::new_alter(
        EngineKind::Postgres,
        ObjectSchema {
            name: "solo".into(),
            schema: None,
            kind: "table".into(),
            columns: vec![sample_column("only_col", "text")],
            indexes: vec![],
            foreign_keys: vec![],
        },
    );
    single_alter.toggle_drop_column(single_alter.columns[0].id);
    assert!(!single_alter.validate().is_empty());
    // Also removing the pre-seeded id column in Create leaves 0 columns -> error.
    create.toggle_drop_column(id_col);
    assert!(!create.validate().is_empty());

    // 3. Duplicate column names: case-sensitive on PG, case-insensitive on MySQL/SQLite.
    let mut pg_dup = SchemaEditorState::new_create(EngineKind::Postgres, None);
    pg_dup.set_table_name("items");
    let c_id = pg_dup.add_column();
    pg_dup.update_column_name(c_id, "ID");
    pg_dup.update_column_type(c_id, "text");
    assert!(pg_dup.validate().is_empty());
    pg_dup.update_column_name(c_id, "id");
    assert!(pg_dup
        .validate()
        .iter()
        .any(|i| i.target == ValidationTarget::Column(c_id)));

    for engine in [EngineKind::MySql, EngineKind::MariaDb, EngineKind::Sqlite] {
        let mut dup = SchemaEditorState::new_create(engine, None);
        dup.set_table_name("items");
        let cid = dup.add_column();
        dup.update_column_name(cid, "ID");
        dup.update_column_type(cid, "TEXT");
        assert!(dup
            .validate()
            .iter()
            .any(|i| i.target == ValidationTarget::Column(cid)));
    }

    // 4. SQLite Alter ADD COLUMN with nullable == false and default_value == None -> error mentioning DEFAULT.
    let mut sq_alter = SchemaEditorState::new_alter(EngineKind::Sqlite, sample_orders_schema());
    let new_col = sq_alter.add_column();
    sq_alter.update_column_name(new_col, "required_note");
    sq_alter.update_column_type(new_col, "TEXT");
    sq_alter.toggle_column_nullable(new_col); // now nullable = false, default = None
    let issues = sq_alter.validate();
    let default_issue = issues
        .iter()
        .find(|i| i.target == ValidationTarget::Column(new_col))
        .expect("expected validation error for NOT NULL without DEFAULT");
    assert!(
        default_issue.message.contains("DEFAULT"),
        "expected error mentioning DEFAULT, got: {}",
        default_issue.message
    );
    sq_alter.update_column_default(new_col, Some("''".into()));
    assert!(sq_alter.validate().is_empty());

    // 5. Index or FK referencing a dropped column -> error, plus duplicate index & FK mismatches.
    let mut pg_drop = SchemaEditorState::new_alter(EngineKind::Postgres, sample_orders_schema());
    let new_idx = pg_drop.add_index();
    pg_drop.set_index_columns(new_idx, vec!["status".into()]);
    // Auto-name collides with existing idx_orders_status -> duplicate index name error.
    assert!(pg_drop
        .validate()
        .iter()
        .any(|i| i.target == ValidationTarget::Index(new_idx)));
    pg_drop.update_index_name(new_idx, "idx_orders_status_2");

    let new_fk = pg_drop.add_foreign_key();
    pg_drop.set_fk_columns(new_fk, vec!["status".into()]);
    pg_drop.set_fk_target(new_fk, "statuses", vec!["code".into()]);
    assert!(pg_drop.validate().is_empty());

    // Dropping `status` breaks existing idx_orders_status, new_idx, and new_fk.
    let existing_status_idx = pg_drop.indexes[1].id;
    let status_col = pg_drop.columns[1].id;
    pg_drop.toggle_drop_column(status_col);
    let issues = pg_drop.validate();
    assert!(issues
        .iter()
        .any(|i| i.target == ValidationTarget::Index(existing_status_idx)));
    assert!(issues
        .iter()
        .any(|i| i.target == ValidationTarget::Index(new_idx)));
    assert!(issues
        .iter()
        .any(|i| i.target == ValidationTarget::ForeignKey(new_fk)));

    // Dropping `ref_id` breaks existing fk_orders_ref unless fk_orders_ref is also dropped.
    let mut fk_drop_check =
        SchemaEditorState::new_alter(EngineKind::Postgres, sample_orders_schema());
    let existing_fk_id = fk_drop_check.foreign_keys[0].id;
    fk_drop_check.toggle_drop_column(fk_drop_check.columns[2].id);
    assert!(fk_drop_check
        .validate()
        .iter()
        .any(|i| i.target == ValidationTarget::ForeignKey(existing_fk_id)));
    fk_drop_check.toggle_drop_fk(existing_fk_id);
    assert!(fk_drop_check.validate().is_empty());

    // FK mismatched columns and missing referenced_table.
    let mut fk_invalid = SchemaEditorState::new_create(EngineKind::Postgres, None);
    fk_invalid.set_table_name("orders");
    let bad_fk = fk_invalid.add_foreign_key();
    fk_invalid.set_fk_columns(bad_fk, vec!["id".into()]);
    fk_invalid.set_fk_target(bad_fk, "", vec![]);
    let fk_issues: Vec<_> = fk_invalid
        .validate()
        .into_iter()
        .filter(|i| i.target == ValidationTarget::ForeignKey(bad_fk))
        .collect();
    assert!(fk_issues.len() >= 2);
}

#[test]
fn review_focus_rename_column_then_add_index_and_fk_passes_validation() {
    let mut state = SchemaEditorState::new_alter(EngineKind::Postgres, sample_orders_schema());
    let ref_col_id = state.columns[2].id;
    assert_eq!(state.columns[2].name, "ref_id");

    state.update_column_name(ref_col_id, "customer_id");
    assert_eq!(
        state.effective_column_names(),
        vec!["id", "status", "customer_id"]
    );

    let idx_id = state.add_index();
    state.set_index_columns(idx_id, vec!["customer_id".into()]);
    assert_eq!(state.indexes.last().unwrap().name, "idx_orders_customer_id");

    let fk_id = state.add_foreign_key();
    state.set_fk_columns(fk_id, vec!["customer_id".into()]);
    state.set_fk_target(fk_id, "customers", vec!["id".into()]);
    state.set_fk_on_delete(fk_id, FkAction::SetNull);

    let issues = state.validate();
    assert!(issues.is_empty(), "expected no issues, got {issues:?}");
}

#[test]
fn type_presets_match_dialect_specs() {
    assert!(type_presets(EngineKind::Postgres).contains(&"timestamptz"));
    assert!(type_presets(EngineKind::Postgres).contains(&"jsonb"));
    assert!(type_presets(EngineKind::MySql).contains(&"tinyint(1)"));
    assert!(type_presets(EngineKind::MariaDb).contains(&"varchar(255)"));
    assert_eq!(
        type_presets(EngineKind::Sqlite),
        &["INTEGER", "TEXT", "REAL", "BLOB", "NUMERIC"]
    );
}

#[test]
fn sqlite_alter_with_existing_typeless_column_passes_validation() {
    let notes_schema = ObjectSchema {
        name: "notes".to_string(),
        schema: Some("main".to_string()),
        kind: "table".to_string(),
        columns: vec![
            ColumnInfo {
                is_primary_key: true,
                is_auto_generated: true,
                nullable: false,
                ..sample_column("id", "INTEGER")
            },
            sample_column("body", ""),
            sample_column("legacy", "TEXT"),
        ],
        indexes: vec![],
        foreign_keys: vec![],
    };

    let mut state = SchemaEditorState::new_alter(EngineKind::Sqlite, notes_schema.clone());
    assert!(
        state.validate().is_empty(),
        "existing typeless SQLite column should pass initial validation"
    );

    // Newly added column with empty data_type still fails validation.
    let new_col = state.add_column();
    state.update_column_name(new_col, "title");
    let issues = state.validate();
    assert!(
        issues.iter().any(|i| {
            i.target == ValidationTarget::Column(new_col)
                && i.message == "Column data type cannot be empty."
        }),
        "expected empty data_type error on newly added column, got {issues:?}"
    );

    // Completing the new column plus renaming/dropping other columns succeeds despite typeless `body`.
    state.update_column_type(new_col, "TEXT");
    let body_id = state.columns[1].id;
    let legacy_id = state.columns[2].id;
    state.update_column_name(body_id, "content");
    state.toggle_drop_column(legacy_id);

    let issues = state.validate();
    assert!(
        issues.is_empty(),
        "SQLite ALTER with typeless existing column should validate cleanly, got {issues:?}"
    );
    let ddl = build_ddl(&state).expect("valid SQLite ALTER DDL");
    assert_eq!(ddl.statements.len(), 3);

    // Engines where column definitions are editable (e.g. Postgres) still reject empty types.
    let pg = SchemaEditorState::new_alter(EngineKind::Postgres, notes_schema);
    let pg_issues = pg.validate();
    assert!(
        pg_issues
            .iter()
            .any(|i| i.message == "Column data type cannot be empty."),
        "expected Postgres to reject empty existing column data_type, got {pg_issues:?}"
    );
}

#[test]
fn whitespace_only_column_edits_report_unchanged_and_clean() {
    let mut state = SchemaEditorState::new_alter(EngineKind::Postgres, sample_orders_schema());
    let status_id = state.columns[1].id;
    let ref_id = state.columns[2].id;

    state.update_column_name(status_id, "  status  ");
    state.update_column_type(status_id, "\ttext\n");
    state.update_column_default(status_id, Some("  'pending'  ".into()));
    state.update_column_default(ref_id, Some("   ".into()));

    assert_eq!(
        state.columns[1].state(),
        ColumnState {
            row: RowState::Unchanged,
            ..Default::default()
        }
    );
    assert_eq!(
        state.columns[2].state(),
        ColumnState {
            row: RowState::Unchanged,
            ..Default::default()
        }
    );
    assert!(!state.has_changes());
    assert!(state.summary().is_empty());
    assert!(!state.dirty_tabs().any());
    assert!(
        build_ddl(&state)
            .expect("valid unchanged state")
            .statements
            .is_empty()
    );

    // A non-trivial default change surrounded by whitespace still stages as Modified.
    state.update_column_default(status_id, Some("  'active'  ".into()));
    assert_eq!(state.columns[1].row_state(), RowState::Modified);
    assert!(state.columns[1].state().default_changed);
    assert!(state.has_changes());
    let ddl = build_ddl(&state).expect("valid modified state");
    assert_eq!(ddl.statements.len(), 1);
    assert!(ddl.sql.contains("SET DEFAULT 'active'"), "{}", ddl.sql);
}
