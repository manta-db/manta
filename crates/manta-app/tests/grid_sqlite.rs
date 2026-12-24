//! The data-grid flow against a real (in-memory) SQLite driver, without the GPUI view:
//! filter check -> sorted page -> stage two cells -> commit -> reload.

use manta_app::grid::{
    PAGE_SIZE, check_filter, column_editable, edit_block_reason, next_sort, object_ref,
    parse_cell_input, row_pk, unmatched_edits_warning,
};
use manta_app::state::StagedEdits;
use manta_core::connection::{AccessMode, ConnectionConfig, EngineKind, EnvTag, ResolvedSecrets};
use manta_core::driver::{DriverAdapter, PageRequest, Value};
use manta_drivers::sqlite::SqliteDriver;

#[tokio::test]
async fn filter_sort_stage_two_cells_commit_and_reload() {
    let mut cfg = ConnectionConfig::new("mem", EngineKind::Sqlite, EnvTag::Local);
    cfg.file_path = Some(":memory:".into());
    let d = SqliteDriver::connect(&cfg, &ResolvedSecrets::default())
        .await
        .unwrap();
    d.execute_write(
        "main",
        "CREATE TABLE events(id integer primary key, kind text, amount real);
         WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 1200)
         INSERT INTO events SELECT i, 'k' || (i % 3), i * 1.5 FROM n;",
    )
    .await
    .unwrap();

    let schema = d
        .get_schema("main", Some("events"))
        .await
        .unwrap()
        .objects
        .remove(0);
    assert_eq!(
        edit_block_reason(&schema, AccessMode::ApprovalRequired),
        None
    );
    let object = object_ref(EngineKind::Sqlite, schema.schema.as_deref(), &schema.name);

    let filter = check_filter(
        EngineKind::Sqlite,
        AccessMode::ApprovalRequired,
        &object,
        "amount > 3",
    )
    .unwrap();
    let request = PageRequest {
        object: object.clone(),
        limit: PAGE_SIZE,
        offset: 0,
        sort: next_sort(&next_sort(&[], "id", false), "id", false),
        filter,
        include_row_id: false,
        ..Default::default()
    };
    let page = d.fetch_page("main", request.clone()).await.unwrap();
    assert_eq!(page.rows.len(), PAGE_SIZE);
    assert_eq!(page.total_count, Some(1198));
    assert_eq!(page.rows[0][0], Value::Int(1200)); // descending

    assert!(!column_editable(&schema.columns, "id"));
    let mut staged = StagedEdits::default();
    for (r, c, text) in [(0, 1, "edited"), (1, 2, "99.5")] {
        let pk = row_pk(&schema.columns, &page.columns, &page.rows[r]).unwrap();
        let original = &page.rows[r][c];
        let value = parse_cell_input(original, text).unwrap();
        staged.stage_against_original(pk, page.columns[c].name.clone(), value, original);
    }
    assert_eq!(staged.len(), 2);
    assert_eq!(
        d.apply_edits("main", &object, &staged.take())
            .await
            .unwrap(),
        2
    );

    // An edit whose row is gone commits "successfully" with fewer rows updated.
    d.execute_write("main", "DELETE FROM events WHERE id = 1")
        .await
        .unwrap();
    let mut gone = StagedEdits::default();
    gone.stage(
        vec![("id".into(), Value::Int(1))],
        "kind",
        Value::Text("x".into()),
    );
    gone.stage(
        vec![("id".into(), Value::Int(2))],
        "kind",
        Value::Text("y".into()),
    );
    let count = gone.len();
    let updated = d.apply_edits("main", &object, &gone.take()).await.unwrap();
    assert_eq!(updated, 1);
    assert!(unmatched_edits_warning(updated, count).is_some());

    let reloaded = d.fetch_page("main", request).await.unwrap();
    assert_eq!(reloaded.rows[0][1], Value::Text("edited".into()));
    assert_eq!(reloaded.rows[1][2], Value::Float(99.5));
}
