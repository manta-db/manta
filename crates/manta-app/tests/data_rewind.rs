use manta_app::rewind::crypto::RewindKey;
use manta_app::rewind::store::RewindStore;
use manta_app::rewind::{
    DriftState, build_lookup_queries, build_restore_mutations, build_reverse_payload,
    capture_commit_snapshot, evaluate_drift,
};
use manta_app::row_ops::StagedChanges;
use manta_core::connection::{ConnectionConfig, EngineKind, EnvTag, ResolvedSecrets, WorktreeKey};
use manta_core::driver::{DriverAdapter as _, PageRequest, Value};
use manta_drivers::sqlite::SqliteDriver;

#[tokio::test]
async fn data_rewind_end_to_end_encrypted_drift_and_restore_on_sqlite() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("shop.db");
    let rewind_path = dir.path().join("rewind.db");

    let mut cfg = ConnectionConfig::new("shop", EngineKind::Sqlite, EnvTag::Local);
    cfg.file_path = Some(db_path);
    let driver = SqliteDriver::connect(&cfg, &ResolvedSecrets::default())
        .await
        .unwrap();

    driver
        .execute_write(
            "main",
            "CREATE TABLE orders (id INTEGER PRIMARY KEY, customer TEXT NOT NULL, status TEXT NOT NULL, total INTEGER NOT NULL); \
             INSERT INTO orders VALUES (1041, 'an@acme.vn', 'paid', 450), (1042, 'binh@acme.vn', 'paid', 1200), (1043, 'dung-secret@acme.vn', 'pending', 890);",
        )
        .await
        .unwrap();

    let schema = driver
        .get_schema("main", Some("orders"))
        .await
        .unwrap()
        .objects
        .into_iter()
        .next()
        .unwrap();
    let page = driver
        .fetch_page(
            "main",
            PageRequest {
                object: "orders".into(),
                limit: 50,
                ..Default::default()
            },
        )
        .await
        .unwrap();

    // Stage 2 updates + 1 delete, capture snapshot, commit, and record encrypted.
    let mut staged = StagedChanges::default();
    staged.edits.stage(
        vec![("id".into(), Value::Int(1041))],
        "status",
        Value::Text("cancelled".into()),
    );
    staged.edits.stage(
        vec![("id".into(), Value::Int(1042))],
        "status",
        Value::Text("pending".into()),
    );
    staged.mark_deleted(vec![("id".into(), Value::Int(1043))]);

    let payload = capture_commit_snapshot(EngineKind::Sqlite, &schema, &page, &staged).unwrap();
    let mutations = staged.mutations();
    driver
        .apply_mutations("main", "orders", &mutations)
        .await
        .unwrap();

    let key = RewindKey::from_bytes([0x5a; 32]);
    let store = RewindStore::open(&rewind_path, key, 10_000);
    let wk = WorktreeKey::new(&cfg.id, "main");
    let snap_id = store
        .record(&wk, "orders", EngineKind::Sqlite, &payload, 10_000)
        .unwrap();

    // Verify encrypted at rest: raw rewind.db must not contain plaintext customer email.
    let raw_bytes = std::fs::read(&rewind_path).unwrap();
    assert!(
        !raw_bytes
            .windows(b"dung-secret@acme.vn".len())
            .any(|w| w == b"dung-secret@acme.vn"),
        "plaintext row data leaked into rewind.db"
    );

    // Simulate an external change to row 1042 after our commit.
    driver
        .execute_write(
            "main",
            "UPDATE orders SET status = 'refunded' WHERE id = 1042",
        )
        .await
        .unwrap();

    // Decrypt snapshot and run live drift verification.
    let loaded = store.load_payload(snap_id).unwrap();
    let queries = build_lookup_queries(EngineKind::Sqlite, "orders", &loaded);
    let mut batches = Vec::new();
    for sql in queries {
        batches.push(driver.execute_read("main", &sql, None).await.unwrap());
    }
    let reviews = evaluate_drift(EngineKind::Sqlite, &loaded, &batches);
    assert_eq!(reviews.len(), 3);
    assert!(reviews[0].drift.is_clean() && reviews[0].selected);
    assert!(matches!(reviews[1].drift, DriftState::Drifted { .. }) && !reviews[1].selected);
    assert!(reviews[2].drift.is_clean() && reviews[2].selected);

    // Restore selected (Clean) rows and record reverse snapshot.
    let restore_muts = build_restore_mutations(&reviews);
    assert_eq!(restore_muts.len(), 2);
    driver
        .apply_mutations("main", "orders", &restore_muts)
        .await
        .unwrap();
    if let Some(rev) = build_reverse_payload(&reviews) {
        store
            .record(&wk, "orders", EngineKind::Sqlite, &rev, 20_000)
            .unwrap();
    }
    assert_eq!(store.count_for_table(&wk, "orders", 20_000), 2);

    // Verify DB state: 1041 restored to 'paid', 1042 kept 'refunded' (drifted), 1043 re-inserted.
    let after = driver
        .execute_read(
            "main",
            "SELECT id, customer, status, total FROM orders ORDER BY id",
            None,
        )
        .await
        .unwrap();
    assert_eq!(after.rows.len(), 3);
    assert_eq!(after.rows[0][2], Value::Text("paid".into()));
    assert_eq!(after.rows[1][2], Value::Text("refunded".into()));
    assert_eq!(after.rows[2][0], Value::Int(1043));
    assert_eq!(after.rows[2][1], Value::Text("dung-secret@acme.vn".into()));
    assert_eq!(after.rows[2][2], Value::Text("pending".into()));
    assert_eq!(after.rows[2][3], Value::Int(890));
}
