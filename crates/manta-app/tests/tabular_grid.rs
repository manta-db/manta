use std::collections::HashMap;

use manta_app::grid::{
    CellKind, GRID_CELL_PADDING_PX, GRID_CHAR_PX, GRID_GAP_PX, GRID_KEY_ICON_PX, GRID_MAX_COL_PX,
    GRID_SORT_ICON_PX, PAGE_SIZE, cell_preview, cell_style_kind, column_editable, column_width,
    edit_block_reason, edit_text, find_cells, has_next_page, header_name_budget, next_sort,
    object_ref, page_label, parse_cell_input, reconstruct_ddl, replace_ignore_case, row_is_zebra,
    row_pk, unhide_and_reveal_column, unmatched_edits_warning,
};
use manta_app::table_prefs::ColumnLayoutPrefs;
use manta_core::connection::{AccessMode, EngineKind};
use manta_core::driver::{
    ColumnInfo, ForeignKeyInfo, IndexInfo, ObjectSchema, SortDirection, SortSpec, Value,
};

fn col(name: &str, data_type: &str, pk: bool) -> ColumnInfo {
    ColumnInfo {
        name: name.into(),
        data_type: data_type.into(),
        nullable: !pk,
        is_primary_key: pk,
        default_value: None,
        is_auto_generated: false,
        origin: None,
        is_generated: false,
        on_update_expr: None,
        enum_values: Vec::new(),
    }
}

fn events() -> ObjectSchema {
    ObjectSchema {
        name: "events".into(),
        schema: Some("main".into()),
        kind: "table".into(),
        columns: vec![
            col("id", "INTEGER", true),
            col("user_id", "INTEGER", false),
            ColumnInfo {
                default_value: Some("'click'".into()),
                ..col("kind", "TEXT", false)
            },
        ],
        indexes: vec![
            IndexInfo {
                name: "events_user".into(),
                columns: vec!["user_id".into()],
                is_unique: false,
                is_primary: false,
                constraint_name: None,
                is_immutable: false,
                ..Default::default()
            },
            IndexInfo {
                name: "sqlite_autoindex_events_1".into(),
                columns: vec!["kind".into()],
                is_unique: true,
                is_primary: false,
                constraint_name: None,
                is_immutable: false,
                ..Default::default()
            },
        ],
        foreign_keys: vec![ForeignKeyInfo {
            name: None,
            columns: vec!["user_id".into()],
            referenced_table: "users".into(),
            referenced_columns: vec!["id".into()],
            referenced_database: None,
            on_delete: None,
            on_update: None,
        }],
    }
}

#[test]
fn object_refs_are_schema_qualified_only_for_postgres() {
    assert_eq!(
        object_ref(EngineKind::Postgres, Some("public"), "users"),
        "public.users"
    );
    assert_eq!(
        object_ref(EngineKind::Sqlite, Some("main"), "events"),
        "events"
    );
    assert_eq!(
        object_ref(EngineKind::MySql, Some("shop"), "orders"),
        "orders"
    );
}

fn key(column: &str, direction: SortDirection) -> SortSpec {
    SortSpec {
        column: column.into(),
        direction,
    }
}

#[test]
fn header_click_cycles_asc_desc_none() {
    use SortDirection::{Asc, Desc};
    let asc = next_sort(&[], "id", false);
    assert_eq!(asc, vec![key("id", Asc)]);
    let desc = next_sort(&asc, "id", false);
    assert_eq!(desc, vec![key("id", Desc)]);
    assert_eq!(next_sort(&desc, "id", false), vec![]);
    // Another column starts over at ascending.
    assert_eq!(next_sort(&desc, "kind", false), vec![key("kind", Asc)]);
}

#[test]
fn shift_click_adds_cycles_and_removes_a_key() {
    use SortDirection::{Asc, Desc};
    let one = vec![key("a", Desc)];
    let two = next_sort(&one, "b", true);
    assert_eq!(two, vec![key("a", Desc), key("b", Asc)]);
    // A key keeps its priority while it cycles, and leaves after descending.
    assert_eq!(
        next_sort(&[key("a", Asc), key("b", Asc)], "a", true),
        vec![key("a", Desc), key("b", Asc)]
    );
    assert_eq!(next_sort(&two, "a", true), vec![key("b", Asc)]);
    assert_eq!(
        next_sort(&two, "b", true),
        vec![key("a", Desc), key("b", Desc)]
    );
    // Shift-click on nothing sorted is a plain first key.
    assert_eq!(next_sort(&[], "a", true), vec![key("a", Asc)]);
    // A plain click on one key of several restarts from that column alone.
    assert_eq!(next_sort(&two, "b", false), vec![key("b", Asc)]);
    assert_eq!(next_sort(&two, "a", false), vec![key("a", Asc)]);
}

#[test]
fn page_labels_and_next() {
    assert_eq!(PAGE_SIZE, 500);
    assert_eq!(page_label(0, 500, Some(100_000)), "rows 1–500 of 100,000");
    assert_eq!(
        page_label(99_500, 500, Some(100_000)),
        "rows 99,501–100,000 of 100,000"
    );
    assert_eq!(page_label(500, 20, None), "rows 501–520");
    assert_eq!(page_label(0, 0, Some(0)), "0 rows");
    assert!(has_next_page(0, 500, Some(100_000)));
    assert!(!has_next_page(99_500, 500, Some(100_000)));
    assert!(has_next_page(0, 500, None));
    assert!(!has_next_page(0, 20, None));
}

#[test]
fn edits_are_blocked_for_views_missing_pk_and_read_only() {
    let table = events();
    assert_eq!(
        edit_block_reason(&table, AccessMode::ApprovalRequired),
        None
    );
    assert_eq!(edit_block_reason(&table, AccessMode::AutoApprove), None);
    assert!(
        edit_block_reason(&table, AccessMode::ReadOnly)
            .expect("read-only")
            .contains("read-only")
    );
    let view = ObjectSchema {
        kind: "view".into(),
        ..events()
    };
    assert!(
        edit_block_reason(&view, AccessMode::AutoApprove)
            .expect("view")
            .contains("View")
    );
    let no_pk = ObjectSchema {
        columns: vec![col("id", "INTEGER", false)],
        ..events()
    };
    assert!(
        edit_block_reason(&no_pk, AccessMode::AutoApprove)
            .expect("no pk")
            .contains("primary key")
    );
}

#[test]
fn row_pk_maps_schema_pk_onto_page_columns() {
    let schema = events().columns;
    // The page may order columns differently from the schema.
    let page = vec![col("kind", "", false), col("id", "", false)];
    let row = vec![Value::Text("x".into()), Value::Int(42)];
    assert_eq!(
        row_pk(&schema, &page, &row),
        Some(vec![("id".into(), Value::Int(42))])
    );
    assert_eq!(row_pk(&schema, &page[..1], &row[..1]), None);
}

#[test]
fn cell_input_parses_back_to_the_original_variant() {
    assert_eq!(parse_cell_input(&Value::Int(1), " 42 "), Ok(Value::Int(42)));
    assert!(parse_cell_input(&Value::Int(1), "4x").is_err());
    assert_eq!(
        parse_cell_input(&Value::Float(1.0), "2.5"),
        Ok(Value::Float(2.5))
    );
    assert!(parse_cell_input(&Value::Float(1.0), "abc").is_err());
    assert_eq!(
        parse_cell_input(&Value::Bool(false), "TRUE"),
        Ok(Value::Bool(true))
    );
    assert_eq!(
        parse_cell_input(&Value::Bool(true), "0"),
        Ok(Value::Bool(false))
    );
    assert!(parse_cell_input(&Value::Bool(true), "maybe").is_err());
    assert_eq!(
        parse_cell_input(&Value::Text("a".into()), " b "),
        Ok(Value::Text(" b ".into()))
    );
    assert_eq!(
        parse_cell_input(&Value::Null, "7"),
        Ok(Value::Text("7".into()))
    );
    assert!(parse_cell_input(&Value::Bytes(vec![1]), "x").is_err());
    assert!(parse_cell_input(&Value::Json(serde_json::json!({})), "{").is_err());
    assert_eq!(
        parse_cell_input(&Value::Json(serde_json::json!({})), r#"{"a":1}"#),
        Ok(Value::Json(serde_json::json!({"a": 1})))
    );
}

#[test]
fn cell_text_for_editing_and_display() {
    assert_eq!(edit_text(&Value::Null), "");
    assert_eq!(edit_text(&Value::Int(5)), "5");
    assert_eq!(cell_preview(&Value::Null), "NULL");
    assert_eq!(cell_preview(&Value::Text("a\nb".into())), "a↵b");
    assert_eq!(
        cell_preview(&Value::Text("x".repeat(500))).chars().count(),
        201
    );
}

#[test]
fn ddl_is_reconstructed_from_metadata() {
    let ddl = reconstruct_ddl(EngineKind::Sqlite, &events());
    assert_eq!(
        ddl,
        "CREATE TABLE \"main\".\"events\" (\n  \
         \"id\" INTEGER NOT NULL,\n  \
         \"user_id\" INTEGER,\n  \
         \"kind\" TEXT DEFAULT 'click',\n  \
         PRIMARY KEY (\"id\"),\n  \
         FOREIGN KEY (\"user_id\") REFERENCES \"users\" (\"id\")\n\
         );\n\
         CREATE INDEX \"events_user\" ON \"main\".\"events\" (\"user_id\");"
    );
    let mysql = reconstruct_ddl(
        EngineKind::MySql,
        &ObjectSchema {
            schema: Some("shop".into()),
            ..events()
        },
    );
    assert!(mysql.starts_with("CREATE TABLE `shop`.`events` (\n  `id` INTEGER NOT NULL"));
    // The SQLite-internal unique index is only skipped for SQLite.
    assert!(mysql.contains("CREATE UNIQUE INDEX `sqlite_autoindex_events_1`"));

    let view = reconstruct_ddl(
        EngineKind::Sqlite,
        &ObjectSchema {
            kind: "view".into(),
            ..events()
        },
    );
    assert!(view.starts_with("-- "), "{view}");
    assert!(!view.contains("CREATE TABLE"), "{view}");
}

#[test]
fn primary_key_columns_are_not_editable() {
    let columns = events().columns;
    assert!(!column_editable(&columns, "id"));
    assert!(column_editable(&columns, "user_id"));
    assert!(column_editable(&columns, "kind"));
    // A column the schema does not know (e.g. a computed one) is not editable either.
    assert!(!column_editable(&columns, "nope"));
}

#[test]
fn commit_warns_when_edits_matched_no_row() {
    assert_eq!(unmatched_edits_warning(2, 2), None);
    assert_eq!(unmatched_edits_warning(3, 2), None);
    assert_eq!(
        unmatched_edits_warning(1, 2),
        Some("1 of 2 edits matched no row — the row may have changed".into())
    );
}

#[test]
fn cell_kinds() {
    assert_eq!(cell_style_kind(&Value::Null, false), CellKind::Null);
    assert_eq!(cell_style_kind(&Value::Int(7), false), CellKind::Number);
    assert_eq!(cell_style_kind(&Value::Float(1.5), false), CellKind::Number);
    assert_eq!(
        cell_style_kind(&Value::Text("x".into()), false),
        CellKind::Text
    );
    assert_eq!(cell_style_kind(&Value::Bool(true), false), CellKind::Text);
    assert_eq!(
        cell_style_kind(&Value::Bytes(vec![1]), false),
        CellKind::Text
    );
    // A staged edit wins over every value kind.
    for value in [
        Value::Null,
        Value::Int(7),
        Value::Float(1.5),
        Value::Text("x".into()),
    ] {
        assert_eq!(cell_style_kind(&value, true), CellKind::Staged, "{value:?}");
    }
}

#[test]
fn zebra_rows() {
    assert!(!row_is_zebra(0));
    assert!(row_is_zebra(1));
    assert!(!row_is_zebra(2));
    assert!(row_is_zebra(99_999));
}

#[test]
fn column_width_fits_key_icon_and_name() {
    // `id INTEGER` holding short numbers: the header, not the values, sets the width.
    let width = column_width("id", "INTEGER", 3);
    let key_and_name = GRID_KEY_ICON_PX + GRID_GAP_PX + 2.0 * GRID_CHAR_PX;
    assert!(width >= key_and_name + GRID_CELL_PADDING_PX, "{width}");
    // ... and the name keeps its full width beside the icons, even with a sort arrow.
    assert!(header_name_budget(width, true, true, true) >= 2.0 * GRID_CHAR_PX);
    // Long values widen the column, up to the cap.
    assert!(column_width("id", "INTEGER", 30) > width);
    assert_eq!(column_width("note", "TEXT", 10_000), GRID_MAX_COL_PX);
}

#[test]
fn header_name_budget_leaves_room_for_icons() {
    let width = 100.0;
    let plain = header_name_budget(width, false, false, false);
    assert_eq!(plain, width - GRID_CELL_PADDING_PX);
    let all = header_name_budget(width, true, true, true);
    assert_eq!(
        all,
        plain - GRID_KEY_ICON_PX - GRID_SORT_ICON_PX - 3.0 * GRID_GAP_PX
    );
    // Never negative, however narrow the column.
    assert_eq!(header_name_budget(10.0, true, true, true), 0.0);
}

#[test]
fn cell_preview_matches_full_format_for_short_values() {
    for v in [
        Value::Null,
        Value::Bool(true),
        Value::Int(-7),
        Value::Float(1.5),
        Value::Text("a\nb".into()),
        Value::Bytes(vec![0; 64 * 1024]),
        Value::Json(serde_json::json!({"k": [1, 2]})),
    ] {
        let full: String = v
            .to_string()
            .chars()
            .map(|c| if c == '\n' { '↵' } else { c })
            .collect();
        assert_eq!(cell_preview(&v), full);
    }
}

#[test]
fn cell_preview_truncates_long_text_and_json_at_200_chars() {
    let text = Value::Text("é".repeat(5000));
    assert_eq!(cell_preview(&text), format!("{}…", "é".repeat(200)));
    let json = Value::Json(serde_json::json!({"k": "x".repeat(10_000)}));
    let p = cell_preview(&json);
    assert_eq!(p.chars().count(), 201);
    assert!(p.starts_with("{\"k\":\"xxx") && p.ends_with('…'));
}

#[test]
fn cell_preview_exactly_200_chars_has_no_ellipsis() {
    assert_eq!(cell_preview(&Value::Text("z".repeat(200))), "z".repeat(200));
}

#[test]
fn find_cells_matches_text_ignoring_case_in_reading_order() {
    let rows = vec![
        vec![Value::Int(10), Value::Text("Paid".into()), Value::Null],
        vec![
            Value::Int(2),
            Value::Text("unpaid".into()),
            Value::Bytes(vec![b'p']),
        ],
    ];
    assert_eq!(find_cells(&rows, "PAID"), vec![(0, 1), (1, 1)]);
    assert_eq!(find_cells(&rows, "10"), vec![(0, 0)]);
    assert_eq!(find_cells(&rows, ""), vec![]);
    assert_eq!(find_cells(&rows, "p"), vec![(0, 1), (1, 1)]);
}

#[test]
fn replace_ignore_case_replaces_every_occurrence() {
    assert_eq!(replace_ignore_case("Paid / PAID", "paid", "ok"), "ok / ok");
    assert_eq!(replace_ignore_case("Đã Trả", "trả", "nhận"), "Đã nhận");
    assert_eq!(replace_ignore_case("aaa", "aa", "b"), "ba");
    assert_eq!(replace_ignore_case("none", "x", "y"), "none");
}

#[test]
fn jump_to_hidden_column_unhides_and_reveals() {
    let columns = vec![
        col("id", "INTEGER", true),
        col("a", "TEXT", false),
        col("b", "TEXT", false),
        col("c", "TEXT", false),
        col("d", "TEXT", false),
    ];
    let sampled = vec![100.0, 120.0, 120.0, 120.0, 120.0];
    let mut prefs = ColumnLayoutPrefs {
        widths: HashMap::new(),
        pinned: vec!["id".into()],
        hidden: vec!["c".into()],
        ..Default::default()
    };

    // Grid viewport is 460px, gutter is 44px, pinned `id` is 100px -> scroll viewport is 316px.
    // Jumping to hidden column `c` (index 3) unhides it and computes the horizontal scroll offset
    // needed to bring `c` (spanning 240..360 in scroll_indices [a, b, c, d]) into view.
    let (changed, resolved, offset) =
        unhide_and_reveal_column(&columns, &sampled, &mut prefs, 3, 460.0, 44.0, 0.0, 316.0);
    assert!(changed);
    assert!(!prefs.hidden.contains(&"c".to_string()));
    assert!(resolved.scroll_indices.contains(&3));
    assert_eq!(offset, Some(44.0));

    // Jumping to an already-visible pinned column makes no hidden change and needs no scroll.
    let (changed_pinned, _, offset_pinned) =
        unhide_and_reveal_column(&columns, &sampled, &mut prefs, 0, 460.0, 44.0, 0.0, 316.0);
    assert!(!changed_pinned);
    assert_eq!(offset_pinned, None);
}
