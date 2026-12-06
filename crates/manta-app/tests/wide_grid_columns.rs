use std::collections::HashMap;

use manta_app::grid::{
    GRID_RESIZE_MAX_COL_PX, GRID_RESIZE_MIN_COL_PX, PINNED_MAX_VIEWPORT_RATIO,
    SCROLL_MIN_REMAINING_PX, SelectionStatsKind, compute_selection_stats, find_cells_visible,
    format_stats_clipboard, format_stats_pill, format_stats_tooltip, nudge_column_order,
    reorder_column_layout, resolve_columns, scroll_x_to_reveal_resolved, total_pages,
};
use manta_app::grid_filter::{
    FilterCombinator, FilterOp, FilterRule, HighlightColor, HighlightRule, HighlightScope,
};
use manta_app::row_ops::CellEdits;
use manta_app::table_prefs::{
    ColumnLayoutPrefs, SavedFilter, SavedFilterBody, TABLE_PREFS_VERSION, TablePrefsHandle,
    table_prefs_key,
};
use manta_core::driver::{ColumnInfo, QueryResult, Value};

fn col(name: &str, pk: bool) -> ColumnInfo {
    ColumnInfo {
        name: name.into(),
        data_type: "text".into(),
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

#[test]
fn table_prefs_v1_migrates_cleanly_and_roundtrips_column_layout() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("table_prefs.json");
    let key = table_prefs_key("conn-1", "main", "orders");

    let v1_json = serde_json::json!({
        "version": 1,
        "tables": {
            &key: {
                "saved_filters": [
                    {
                        "id": "f1",
                        "name": "Paid",
                        "body": { "kind": "raw_sql", "sql": "status = 'paid'" }
                    }
                ],
                "highlight_rules": []
            }
        }
    });
    std::fs::write(&path, serde_json::to_string_pretty(&v1_json).unwrap()).unwrap();

    let handle = TablePrefsHandle::load(Some(path.clone()));
    assert_eq!(TABLE_PREFS_VERSION, 2);
    assert_eq!(handle.store().version, 2);

    let initial = handle.get(&key);
    assert_eq!(initial.saved_filters.len(), 1);
    assert_eq!(initial.columns, ColumnLayoutPrefs::default());

    let expected_layout = ColumnLayoutPrefs {
        widths: HashMap::from([("id".to_string(), 96.0), ("notes".to_string(), 280.0)]),
        pinned: vec!["id".to_string()],
        hidden: vec!["internal_tag".to_string()],
        ..Default::default()
    };
    handle.update(&key, |prefs| {
        prefs.columns = expected_layout.clone();
    });

    let reloaded = TablePrefsHandle::load(Some(path.clone()));
    assert_eq!(reloaded.store().version, 2);
    let got = reloaded.get(&key);
    assert_eq!(got.saved_filters.len(), 1);
    assert_eq!(got.columns, expected_layout);

    let disk_json: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(disk_json["version"], 2);
}

#[test]
fn resolve_columns_enforces_45_percent_pin_cap_and_160px_scroll_floor() {
    assert_eq!(PINNED_MAX_VIEWPORT_RATIO, 0.45);
    assert_eq!(SCROLL_MIN_REMAINING_PX, 160.0);

    let cols = vec![
        col("c0", true),
        col("c1", false),
        col("c2", false),
        col("c3", false),
        col("c4", false),
    ];
    let sampled = vec![120.0; 5];
    let prefs = ColumnLayoutPrefs {
        widths: HashMap::new(),
        pinned: vec!["c0".into(), "c1".into(), "c2".into(), "c3".into()],
        hidden: vec![],
        ..Default::default()
    };

    // On a 600px grid (gutter = 44px), 45% cap is 270px (scroll floor leaves 396px),
    // so at most 2 columns of 120px (240px <= 270px) remain pinned and c2, c3 overflow
    // to the front of scroll_indices ahead of unpinned c4.
    let resolved = resolve_columns(&cols, &sampled, &prefs, 600.0, 44.0);
    assert_eq!(resolved.pinned_indices, vec![0, 1]);
    assert_eq!(resolved.scroll_indices, vec![2, 3, 4]);
    assert_eq!(resolved.pinned_total_px, 240.0);
    assert!(resolved.pinned_total_px <= 270.0);
    assert_eq!(resolved.scroll_total_px, 360.0);
    assert_eq!(resolved.hidden_count, 0);

    // On a 360px grid (gutter = 44px): 45% is 162px, but 160px scroll floor only
    // allows 360 - 44 - 160 = 156px of pinned columns, so a 160px column overflows.
    let narrow_cols = vec![col("c0", true), col("c1", false)];
    let narrow_prefs = ColumnLayoutPrefs {
        widths: HashMap::from([("c0".into(), 160.0), ("c1".into(), 160.0)]),
        pinned: vec!["c0".into()],
        hidden: vec![],
        ..Default::default()
    };
    let narrow = resolve_columns(&narrow_cols, &[100.0, 100.0], &narrow_prefs, 360.0, 44.0);
    assert!(narrow.pinned_indices.is_empty());
    assert_eq!(narrow.scroll_indices, vec![0, 1]);
}

#[test]
fn resolve_columns_ignores_dropped_cols_and_prevents_zero_visible() {
    let cols = vec![col("id", true), col("name", false)];
    let sampled = vec![80.0, 140.0];
    let prefs = ColumnLayoutPrefs {
        widths: HashMap::from([
            ("ghost_width".into(), 300.0),
            ("id".into(), 20.0),
            ("name".into(), 999.0),
        ]),
        pinned: vec!["ghost".into()],
        hidden: vec!["id".into(), "name".into(), "ghost_hidden".into()],
        ..Default::default()
    };

    let resolved = resolve_columns(&cols, &sampled, &prefs, 800.0, 44.0);
    assert!(resolved.pinned_indices.is_empty());
    assert_eq!(resolved.scroll_indices, vec![0]);
    assert_eq!(resolved.hidden_count, 1);
    assert_eq!(
        resolved.effective_widths,
        vec![GRID_RESIZE_MIN_COL_PX, GRID_RESIZE_MAX_COL_PX]
    );
}

#[test]
fn scroll_x_to_reveal_resolved_handles_pinned_and_scroll_columns() {
    let cols = vec![
        col("id", true),
        col("a", false),
        col("b", false),
        col("c", false),
        col("hidden_col", false),
    ];
    let sampled = vec![100.0, 100.0, 100.0, 100.0, 100.0];
    let prefs = ColumnLayoutPrefs {
        widths: HashMap::new(),
        pinned: vec!["id".into()],
        hidden: vec!["hidden_col".into()],
        ..Default::default()
    };

    let resolved = resolve_columns(&cols, &sampled, &prefs, 800.0, 44.0);
    assert_eq!(resolved.pinned_indices, vec![0]);
    assert_eq!(resolved.scroll_indices, vec![1, 2, 3]);

    // Pinned and hidden columns return None.
    assert_eq!(scroll_x_to_reveal_resolved(&resolved, 0, 0.0, 150.0), None);
    assert_eq!(scroll_x_to_reveal_resolved(&resolved, 4, 0.0, 150.0), None);

    // Scrollable column 3 starts at 200..300 in scroll_indices ([1, 2, 3] of 100px each);
    // in a 150px scroll viewport at offset 0, revealing col 3 scrolls to 300 - 150 = 150.
    assert_eq!(
        scroll_x_to_reveal_resolved(&resolved, 3, 0.0, 150.0),
        Some(150.0)
    );
    // Scrollable column 1 starts at 0..100; when scrolled to 150, revealing col 1 returns 0.
    assert_eq!(
        scroll_x_to_reveal_resolved(&resolved, 1, 150.0, 150.0),
        Some(0.0)
    );
    // Already visible column 2 (100..200) inside [100..250] keeps scrolled offset.
    assert_eq!(
        scroll_x_to_reveal_resolved(&resolved, 2, 100.0, 150.0),
        Some(100.0)
    );
}

#[test]
fn find_cells_visible_skips_hidden_columns() {
    let result = QueryResult {
        columns: vec![
            col("id", true),
            col("secret", false),
            col("status", false),
            col("note", false),
        ],
        rows: vec![
            vec![
                Value::Int(1),
                Value::Text("alpha_secret".into()),
                Value::Text("alpha_status".into()),
                Value::Text("alpha_note".into()),
            ],
            vec![
                Value::Int(2),
                Value::Text("alpha_hidden".into()),
                Value::Text("beta".into()),
                Value::Text("alpha_two".into()),
            ],
        ],
        ..Default::default()
    };

    let mut staged = CellEdits::default();
    // Staged edit replaces row 1 status "beta" -> "alpha_edited".
    staged.stage(
        vec![("id".into(), Value::Int(2))],
        "status",
        Value::Text("alpha_edited".into()),
    );

    // Suppose col 3 ("note") is pinned, col 1 ("secret") is hidden, and cols 0, 2 are scrollable.
    // Reading order across zones: pinned [3], then scrollable [0, 2].
    let visible_reading_order = [3, 0, 2];
    let matches = find_cells_visible(&result, &staged, &[0], &visible_reading_order, "ALPHA");

    assert_eq!(matches, vec![(0, 3), (0, 2), (1, 3), (1, 2)]);
}

#[test]
fn total_pages_handles_unknown_zero_and_exact_boundaries() {
    assert_eq!(total_pages(None, 500), None);
    assert_eq!(total_pages(Some(100), 0), None);
    assert_eq!(total_pages(Some(0), 500), Some(1));
    assert_eq!(total_pages(Some(1), 500), Some(1));
    assert_eq!(total_pages(Some(500), 500), Some(1));
    assert_eq!(total_pages(Some(501), 500), Some(2));
    assert_eq!(total_pages(Some(1000), 500), Some(2));
}

#[test]
fn reset_all_column_layouts_preserves_filters_and_highlights() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("table_prefs.json");
    let k1 = table_prefs_key("conn-1", "main", "orders");
    let k2 = table_prefs_key("conn-2", "analytics", "events");

    let saved_filter = SavedFilter {
        id: "f1".to_string(),
        name: "Recent".to_string(),
        body: SavedFilterBody::Visual {
            rules: vec![FilterRule {
                id: 1,
                enabled: true,
                combinator: FilterCombinator::And,
                column: "status".to_string(),
                op: FilterOp::Eq,
                value: "paid".to_string(),
                value_end: String::new(),
            }],
        },
    };
    let highlight = HighlightRule {
        id: 7,
        enabled: true,
        column: "total".to_string(),
        op: FilterOp::Gt,
        value: "100".to_string(),
        value_end: String::new(),
        scope: HighlightScope::Row,
        color: HighlightColor::Amber,
    };

    let handle = TablePrefsHandle::load(Some(path.clone()));
    handle.update(&k1, |prefs| {
        prefs.saved_filters.push(saved_filter.clone());
        prefs.highlight_rules.push(highlight.clone());
        prefs.columns = ColumnLayoutPrefs {
            widths: HashMap::from([("id".into(), 96.0), ("notes".into(), 280.0)]),
            pinned: vec!["id".into()],
            hidden: vec!["secret".into()],
            ..Default::default()
        };
    });
    handle.update(&k2, |prefs| {
        prefs.columns = ColumnLayoutPrefs {
            widths: HashMap::from([("payload".into(), 320.0)]),
            pinned: vec!["id".into()],
            hidden: vec!["trace".into()],
            ..Default::default()
        };
    });

    handle.reset_all_column_layouts();

    let reloaded = TablePrefsHandle::load(Some(path));
    let p1 = reloaded.get(&k1);
    assert_eq!(p1.columns, ColumnLayoutPrefs::default());
    assert_eq!(p1.saved_filters, vec![saved_filter]);
    assert_eq!(p1.highlight_rules, vec![highlight]);

    let p2 = reloaded.get(&k2);
    assert_eq!(p2.columns, ColumnLayoutPrefs::default());
}

#[test]
fn resolve_columns_applies_custom_order_and_appends_new_schema_cols() {
    let cols = vec![
        col("id", true),
        col("name", false),
        col("email", false),
        col("status", false),
        col("newly_added", false),
    ];
    let sampled = vec![100.0; 5];
    let prefs = ColumnLayoutPrefs {
        widths: HashMap::new(),
        pinned: vec!["id".into()],
        hidden: vec![],
        order: vec![
            "status".into(),
            "dropped_col".into(),
            "id".into(), // already pinned: must be deduplicated
            "name".into(),
            "name".into(), // duplicate in order: ignored
        ],
    };

    let resolved = resolve_columns(&cols, &sampled, &prefs, 1200.0, 44.0);
    assert_eq!(resolved.pinned_indices, vec![0]);
    // Ordered columns (`status`=3, `name`=1), then unlisted schema columns (`email`=2, `newly_added`=4) in natural order.
    assert_eq!(resolved.scroll_indices, vec![3, 1, 2, 4]);
}

#[test]
fn reorder_column_layout_crosses_pin_boundary_cleanly() {
    let cols = vec![
        col("id", true),
        col("a", false),
        col("b", false),
        col("c", false),
    ];
    let mut prefs = ColumnLayoutPrefs {
        widths: HashMap::new(),
        pinned: vec!["id".into()],
        hidden: vec![],
        order: vec![],
    };

    // Dragging unpinned `c` before pinned `id` pins `c` at slot 0.
    assert!(reorder_column_layout(&mut prefs, &cols, "c", "id", false, true));
    assert_eq!(prefs.pinned, vec!["c", "id"]);
    assert!(!prefs.order.contains(&"c".to_string()));

    // Dragging pinned `id` after unpinned `a` unpins `id` and places it after `a`.
    assert!(reorder_column_layout(&mut prefs, &cols, "id", "a", true, false));
    assert_eq!(prefs.pinned, vec!["c"]);
    assert_eq!(prefs.order, vec!["a", "id", "b"]);

    // Nudge within scroll zone and verify boundary checks return false.
    assert!(!nudge_column_order(&mut prefs, &cols, "a", -1));
    assert!(!nudge_column_order(&mut prefs, &cols, "b", 1));
    assert!(nudge_column_order(&mut prefs, &cols, "id", 1));
    assert_eq!(prefs.order, vec!["a", "b", "id"]);
    assert!(!nudge_column_order(&mut prefs, &cols, "id", 1));

    // Nudge within single-item pinned zone returns false at both boundaries.
    assert!(!nudge_column_order(&mut prefs, &cols, "c", -1));
    assert!(!nudge_column_order(&mut prefs, &cols, "c", 1));
}

#[test]
fn selection_stats_handles_numeric_text_mixed_and_all_null() {
    // Fewer than 2 values -> None.
    assert_eq!(compute_selection_stats("amount", [&Value::Int(10)]), None);
    assert_eq!(compute_selection_stats("amount", std::iter::empty::<&Value>()), None);

    // Numeric ints + decimal text + Null -> NumericStats.
    let vals = [Value::Int(10), Value::Text("20.5".into()), Value::Null];
    let stats = compute_selection_stats("amount", &vals).expect("numeric stats");
    match &stats.kind {
        SelectionStatsKind::Numeric(n) => {
            assert_eq!(n.count, 3);
            assert_eq!(n.non_null, 2);
            assert_eq!(n.null_count, 1);
            assert!((n.sum - 30.5).abs() < 1e-9);
            assert!((n.avg - 15.25).abs() < 1e-9);
            assert!((n.min - 10.0).abs() < 1e-9);
            assert!((n.max - 20.5).abs() < 1e-9);
        }
        other => panic!("expected Numeric, got {other:?}"),
    }
    let full_pill = format_stats_pill(&stats, false);
    let compact_pill = format_stats_pill(&stats, true);
    assert!(full_pill.contains("amount") && full_pill.contains("30.5") && full_pill.contains("15.25"));
    assert!(compact_pill.len() < full_pill.len());
    assert!(format_stats_tooltip(&stats).contains("30.5"));
    let clip = format_stats_clipboard(&stats);
    assert!(clip.contains("amount") && clip.contains("30.5") && clip.contains("15.25"));

    // Mixed numeric + non-numeric text -> Categorical.
    let mixed = [Value::Text("10".into()), Value::Text("N/A".into())];
    let mixed_stats = compute_selection_stats("code", &mixed).expect("categorical stats");
    match mixed_stats.kind {
        SelectionStatsKind::Categorical(c) => {
            assert_eq!(c.count, 2);
            assert_eq!(c.non_null, 2);
            assert_eq!(c.null_count, 0);
            assert_eq!(c.distinct, 2);
        }
        other => panic!("expected Categorical, got {other:?}"),
    }

    // "NaN" / "inf" text -> Categorical (never produces NaN).
    let nan_vals = [Value::Text("NaN".into()), Value::Text("1".into())];
    assert!(matches!(
        compute_selection_stats("ratio", &nan_vals).unwrap().kind,
        SelectionStatsKind::Categorical(_)
    ));
    let inf_vals = [Value::Text("inf".into()), Value::Text("1".into())];
    assert!(matches!(
        compute_selection_stats("ratio", &inf_vals).unwrap().kind,
        SelectionStatsKind::Categorical(_)
    ));

    // All NULL -> Categorical with non_null = 0, distinct = 0.
    let all_null = [Value::Null, Value::Null];
    match compute_selection_stats("note", &all_null).unwrap().kind {
        SelectionStatsKind::Categorical(c) => {
            assert_eq!(c.count, 2);
            assert_eq!(c.non_null, 0);
            assert_eq!(c.null_count, 2);
            assert_eq!(c.distinct, 0);
        }
        other => panic!("expected Categorical, got {other:?}"),
    }
}
