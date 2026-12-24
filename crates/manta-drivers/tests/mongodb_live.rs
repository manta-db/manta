//! Live MongoDB driver integration tests + URI config helper unit tests.
//!
//! Unit tests always run. Live Docker tests are `#[ignore]` and gated on `MANTA_TEST_MONGO_URL`
//! (e.g. `mongodb://127.0.0.1:27017` or `mongodb://user:pass@127.0.0.1:27017/test?authSource=admin`).
//!
//! Start a local container:
//! ```bash
//! docker run -d --name manta-test-mongo -p 127.0.0.1:27017:27017 mongo:7
//! MANTA_TEST_MONGO_URL=mongodb://127.0.0.1:27017 \
//!   cargo test -p manta-drivers --test mongodb_live -- --ignored
//! ```

use std::sync::Arc;

use manta_core::MantaError;
use manta_core::connection::{ConnectionConfig, EngineKind, EngineOptions, EnvTag, ResolvedSecrets};
use manta_core::driver::{
    CellEdit, DataModel, DriverAdapter, DriverRegistry, ImportBatchMsg, ImportedRow, PageRequest,
    ReadBatch, ReadSource, RowErrorPolicy, RowImportPlan, RowImportProgress, RowMutation,
    SortDirection, SortSpec, Value,
};
use manta_drivers::register_builtin_drivers;
use manta_drivers::ssh::SshTunnelManager;
use serde_json::json;

fn ssh_manager() -> Arc<SshTunnelManager> {
    Arc::new(SshTunnelManager::new(
        vec![],
        std::env::temp_dir().join("manta-mongodb-live-test"),
    ))
}

fn registry() -> DriverRegistry {
    let mut reg = DriverRegistry::new();
    register_builtin_drivers(&mut reg, ssh_manager());
    reg
}

fn uniq(prefix: &str) -> String {
    format!("{prefix}_{}", uuid::Uuid::new_v4().simple())
}

/// Parses a `mongodb://` or `mongodb+srv://` URL into a `(ConnectionConfig, ResolvedSecrets)`
/// pair suitable for `DriverRegistry::connect`.
fn parse_mongo_test_url(raw: &str) -> Result<(ConnectionConfig, ResolvedSecrets), String> {
    let trimmed = raw.trim();
    let (use_srv, rest) = if let Some(r) = trimmed.strip_prefix("mongodb+srv://") {
        (true, r)
    } else if let Some(r) = trimmed.strip_prefix("mongodb://") {
        (false, r)
    } else {
        return Err(format!(
            "expected mongodb:// or mongodb+srv:// URL, got `{trimmed}`"
        ));
    };

    let (before_query, query) = match rest.split_once('?') {
        Some((a, q)) => (a, Some(q)),
        None => (rest, None),
    };

    let (authority, db_part) = match before_query.split_once('/') {
        Some((a, d)) => (a, Some(d).filter(|s| !s.is_empty())),
        None => (before_query, None),
    };

    let (userinfo, hosts_part) = match authority.rsplit_once('@') {
        Some((u, h)) => (Some(u), h),
        None => (None, authority),
    };

    let (username, password) = match userinfo {
        Some(u) => match u.split_once(':') {
            Some((user, pass)) => (
                Some(user.to_string()).filter(|s| !s.is_empty()),
                Some(pass.to_string()).filter(|s| !s.is_empty()),
            ),
            None => (Some(u.to_string()).filter(|s| !s.is_empty()), None),
        },
        None => (None, None),
    };

    let mut host_entries = hosts_part
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let primary = host_entries
        .next()
        .ok_or_else(|| "missing host in MongoDB URL".to_string())?;
    let (host, port) = if use_srv {
        (primary.to_string(), None)
    } else if let Some((h, p)) = primary.rsplit_once(':') {
        let port = p
            .parse::<u16>()
            .map_err(|_| format!("invalid port `{p}` in MongoDB URL"))?;
        (h.to_string(), Some(port))
    } else {
        (primary.to_string(), Some(27017))
    };
    let additional_hosts: Vec<String> = host_entries.map(str::to_string).collect();

    let mut auth_source = None;
    let mut replica_set = None;
    let mut read_preference = None;
    let mut tls_enabled = use_srv;

    if let Some(q) = query {
        for pair in q.split('&') {
            if let Some((k, v)) = pair.split_once('=') {
                match k {
                    "authSource" if !v.is_empty() => auth_source = Some(v.to_string()),
                    "replicaSet" if !v.is_empty() => replica_set = Some(v.to_string()),
                    "readPreference" if !v.is_empty() => read_preference = Some(v.to_string()),
                    "tls" | "ssl" => tls_enabled = v.eq_ignore_ascii_case("true") || v == "1",
                    _ => {}
                }
            }
        }
    }

    let mut cfg = ConnectionConfig::new("live-mongodb", EngineKind::MongoDb, EnvTag::Local);
    cfg.host = Some(host);
    cfg.port = port;
    cfg.username = username;
    cfg.default_database = db_part.map(str::to_string);
    cfg.tls.enabled = tls_enabled;
    cfg.engine_options = Some(EngineOptions::MongoDb {
        use_srv,
        additional_hosts,
        auth_source,
        replica_set,
        read_preference,
    });

    let secrets = ResolvedSecrets {
        password,
        ..Default::default()
    };

    Ok((cfg, secrets))
}

#[test]
fn parse_mongo_test_url_handles_standard_url() {
    let (cfg, secrets) =
        parse_mongo_test_url("mongodb://127.0.0.1:27017").expect("parse standard url");
    assert_eq!(cfg.engine, EngineKind::MongoDb);
    assert_eq!(cfg.host.as_deref(), Some("127.0.0.1"));
    assert_eq!(cfg.port, Some(27017));
    assert_eq!(cfg.username, None);
    assert_eq!(cfg.default_database, None);
    assert!(!cfg.tls.enabled);
    assert!(secrets.password.is_none());
    assert_eq!(
        cfg.engine_options,
        Some(EngineOptions::MongoDb {
            use_srv: false,
            additional_hosts: vec![],
            auth_source: None,
            replica_set: None,
            read_preference: None,
        })
    );
}

#[test]
fn parse_mongo_test_url_handles_auth_multihost_and_options() {
    let (cfg, secrets) = parse_mongo_test_url(
        "mongodb://admin:s3cr3t@h1.local:27017,h2.local:27018/app?authSource=admin&replicaSet=rs0&readPreference=secondaryPreferred&tls=true",
    )
    .expect("parse multihost url");
    assert_eq!(cfg.host.as_deref(), Some("h1.local"));
    assert_eq!(cfg.port, Some(27017));
    assert_eq!(cfg.username.as_deref(), Some("admin"));
    assert_eq!(cfg.default_database.as_deref(), Some("app"));
    assert!(cfg.tls.enabled);
    assert_eq!(secrets.password.as_deref(), Some("s3cr3t"));
    assert_eq!(
        cfg.engine_options,
        Some(EngineOptions::MongoDb {
            use_srv: false,
            additional_hosts: vec!["h2.local:27018".into()],
            auth_source: Some("admin".into()),
            replica_set: Some("rs0".into()),
            read_preference: Some("secondaryPreferred".into()),
        })
    );
}

#[test]
fn parse_mongo_test_url_handles_srv_and_rejects_other_schemes() {
    let (cfg, _) =
        parse_mongo_test_url("mongodb+srv://cluster0.example.mongodb.net/prod").expect("parse srv");
    assert_eq!(cfg.host.as_deref(), Some("cluster0.example.mongodb.net"));
    assert_eq!(cfg.port, None);
    assert_eq!(cfg.default_database.as_deref(), Some("prod"));
    assert!(cfg.tls.enabled);
    match cfg.engine_options {
        Some(EngineOptions::MongoDb { use_srv, .. }) => assert!(use_srv),
        other => panic!("expected MongoDb options, got {other:?}"),
    }

    assert!(parse_mongo_test_url("postgres://127.0.0.1:5432/db").is_err());
}

#[cfg(feature = "mongodb")]
#[tokio::test]
#[ignore = "needs MANTA_TEST_MONGO_URL"]
async fn live_mongodb_full_suite() {
    let url = std::env::var("MANTA_TEST_MONGO_URL")
        .expect("MANTA_TEST_MONGO_URL must be set (e.g. mongodb://127.0.0.1:27017)");
    let (cfg, secrets) = parse_mongo_test_url(&url).expect("valid MANTA_TEST_MONGO_URL");

    // 1. Connect & capabilities
    let driver: Arc<dyn DriverAdapter> = registry()
        .connect(cfg, secrets)
        .await
        .expect("connect to MongoDB");
    assert_eq!(driver.engine(), EngineKind::MongoDb);
    let caps = driver.capabilities();
    assert_eq!(caps.data_model, DataModel::Document);
    assert!(!caps.supports_schemas);
    assert!(caps.supports_transactions);
    assert!(caps.supports_explain);
    assert!(!caps.supports_cancel);
    assert!(caps.supports_inline_edit);
    assert!(caps.supports_pagination);

    let dbs = driver.list_databases().await.expect("list_databases");
    assert!(
        dbs.iter().any(|d| d == "admin" || d == "local"),
        "expected system db in {dbs:?}"
    );

    let db = uniq("manta_mongo_live");

    // 2. Collection create, rename, and drop
    driver
        .execute_write(&db, r#"db.createCollection("raw_items")"#)
        .await
        .expect("createCollection");
    driver
        .execute_write(&db, r#"db.raw_items.renameCollection("items")"#)
        .await
        .expect("renameCollection");
    driver
        .execute_write(&db, r#"db.createCollection("ephemeral")"#)
        .await
        .expect("create ephemeral collection");
    driver
        .execute_write(&db, r#"db.ephemeral.drop()"#)
        .await
        .expect("drop ephemeral collection");

    let schema_after_ddl = driver.get_schema(&db, None).await.expect("get_schema");
    let coll_names: Vec<&str> = schema_after_ddl
        .objects
        .iter()
        .map(|o| o.name.as_str())
        .collect();
    assert!(
        coll_names.contains(&"items"),
        "expected `items` in {coll_names:?}"
    );
    assert!(
        !coll_names.contains(&"ephemeral"),
        "dropped `ephemeral` still present in {coll_names:?}"
    );

    // 3. Index create, list, and drop
    driver
        .execute_write(
            &db,
            r#"db.items.createIndex({ sku: 1 }, { name: "sku_unique_idx", unique: true, sparse: true })"#,
        )
        .await
        .expect("createIndex");

    let item_schema = driver
        .get_schema(&db, Some("items"))
        .await
        .expect("get_schema items");
    assert_eq!(item_schema.objects.len(), 1);
    let sku_idx = item_schema.objects[0]
        .indexes
        .iter()
        .find(|idx| idx.name == "sku_unique_idx")
        .expect("sku_unique_idx in get_schema");
    assert!(sku_idx.is_unique);
    assert!(sku_idx.is_sparse);
    assert_eq!(sku_idx.columns, vec!["sku"]);

    let list_idx_qr = driver
        .execute_read(&db, r#"db.items.getIndexes()"#, None)
        .await
        .expect("getIndexes");
    assert!(
        list_idx_qr.rows.len() >= 2,
        "expected _id_ and sku_unique_idx"
    );

    driver
        .execute_write(&db, r#"db.items.dropIndex("sku_unique_idx")"#)
        .await
        .expect("dropIndex");

    // Re-create non-unique index on `score` for explain IXSCAN check later.
    driver
        .execute_write(&db, r#"db.items.createIndex({ score: -1 })"#)
        .await
        .expect("createIndex score");

    // 4. Seed documents (including a 24-hex plain string _id + distinct BSON numeric types)
    let hex_str_id = "507f1f77bcf86cd799439011";
    driver
        .execute_write(
            &db,
            &format!(
                r#"db.items.insertMany([
                    {{ _id: "{hex_str_id}", sku: "A-1", score: NumberInt(10), qty: NumberLong("9007199254740993"), price: NumberDecimal("19.99"), keep_me: "untouched", drop_me: "bye" }},
                    {{ sku: "B-2", score: NumberInt(20), qty: NumberLong("42"), price: NumberDecimal("5.50"), keep_me: "second" }}
                ])"#
            ),
        )
        .await
        .expect("insertMany");

    // 5. fetch_page with canonical_extjson + projection + sort
    let page = driver
        .fetch_page(
            &db,
            PageRequest {
                object: "items".into(),
                limit: 10,
                offset: 0,
                sort: vec![SortSpec {
                    column: "score".into(),
                    direction: SortDirection::Desc,
                }],
                filter: None,
                include_row_id: false,
                projection: Some(r#"{ sku: 1, score: 1, qty: 1, price: 1 }"#.into()),
                canonical_extjson: true,
            },
        )
        .await
        .expect("fetch_page canonical + projection + sort");
    assert_eq!(page.rows.len(), 2);
    assert_eq!(page.total_count, Some(2));
    // Row 0 has score=20 (ObjectId _id), Row 1 has score=10 (24-hex string _id).
    let row0_id = &page.rows[0][0];
    let row1_id = &page.rows[1][0];
    assert!(
        matches!(row0_id, Value::Json(j) if j.get("$oid").is_some()),
        "expected canonical ObjectId for row 0, got {row0_id:?}"
    );
    assert_eq!(
        row1_id,
        &Value::Json(json!(hex_str_id)),
        "24-hex string _id must stay plain JSON string in canonical mode"
    );
    let Value::Json(ref row1_doc) = page.rows[1][1] else {
        panic!("expected JSON doc for row 1");
    };
    assert_eq!(row1_doc["score"], json!({ "$numberInt": "10" }));
    assert_eq!(row1_doc["qty"], json!({ "$numberLong": "9007199254740993" }));
    assert_eq!(row1_doc["price"], json!({ "$numberDecimal": "19.99" }));
    assert!(
        row1_doc.get("keep_me").is_none(),
        "projection should exclude keep_me"
    );

    // 6. Field-level $set / $unset patch mutation under active projection (preserves unprojected fields!)
    let patch_applied = driver
        .apply_mutations(
            &db,
            "items",
            &[RowMutation::Update(CellEdit {
                primary_key: vec![("_id".into(), row1_id.clone())],
                column: "score".into(),
                new_value: Value::Json(json!({ "$numberInt": "99" })),
                extra_sets: vec![("sku".into(), Value::Text("A-1-PATCHED".into()))],
                limit_one: false,
                unset_columns: vec!["drop_me".into()],
            })],
        )
        .await
        .expect("apply_mutations $set/$unset patch");
    assert_eq!(patch_applied, 1);

    // Verify unprojected `keep_me` survived, `drop_me` was unset, and `_id` stayed a string.
    let after_patch = driver
        .fetch_page(
            &db,
            PageRequest {
                object: "items".into(),
                limit: 10,
                offset: 0,
                filter: Some(format!(r#"{{ _id: "{hex_str_id}" }}"#)),
                canonical_extjson: true,
                ..Default::default()
            },
        )
        .await
        .expect("fetch_page after patch");
    assert_eq!(after_patch.rows.len(), 1);
    let Value::Json(ref patched_doc) = after_patch.rows[0][1] else {
        panic!("expected JSON doc");
    };
    assert_eq!(patched_doc["_id"], json!(hex_str_id));
    assert_eq!(patched_doc["sku"], json!("A-1-PATCHED"));
    assert_eq!(patched_doc["score"], json!({ "$numberInt": "99" }));
    assert_eq!(patched_doc["keep_me"], json!("untouched"));
    assert!(patched_doc.get("drop_me").is_none());

    // 7. Full-document replace_one via synthetic `document` column
    let replace_applied = driver
        .apply_mutations(
            &db,
            "items",
            &[RowMutation::Update(CellEdit {
                primary_key: vec![("_id".into(), row0_id.clone())],
                column: "document".into(),
                new_value: Value::Json(json!({
                    "sku": "B-2-REPLACED",
                    "score": { "$numberInt": "250" }
                })),
                extra_sets: vec![],
                limit_one: false,
                unset_columns: vec![],
            })],
        )
        .await
        .expect("apply_mutations replace_one");
    assert_eq!(replace_applied, 1);

    let after_replace = driver
        .execute_read(&db, r#"db.items.find({ sku: "B-2-REPLACED" })"#, None)
        .await
        .expect("find replaced doc");
    assert_eq!(after_replace.rows.len(), 1);

    // 8. stream_read (cursor-based streaming)
    let (read_tx, mut read_rx) = tokio::sync::mpsc::channel(8);
    let streamed_count = driver
        .stream_read(
            &db,
            ReadSource::Object {
                object: "items".into(),
                filter: None,
                sort: vec![],
            },
            1,
            read_tx,
        )
        .await
        .expect("stream_read");
    assert_eq!(streamed_count, 2);
    let mut streamed_rows = 0usize;
    while let Some(batch) = read_rx.recv().await {
        if let ReadBatch::Rows(rows) = batch {
            streamed_rows += rows.len();
        }
    }
    assert_eq!(streamed_rows, 2);

    // 9. import_rows (document column + multi-column rows)
    let (imp_tx, imp_rx) = tokio::sync::mpsc::channel(4);
    let (prog_tx, _prog_rx) = tokio::sync::mpsc::channel::<RowImportProgress>(4);
    imp_tx
        .send(ImportBatchMsg::Batch(vec![
            ImportedRow {
                row_number: 1,
                values: vec![Value::Json(json!({ "sku": "IMP-1", "score": 300 }))],
            },
            ImportedRow {
                row_number: 2,
                values: vec![Value::Json(json!({ "sku": "IMP-2", "score": 400 }))],
            },
        ]))
        .await
        .expect("send import batch");
    imp_tx
        .send(ImportBatchMsg::Finish)
        .await
        .expect("send import finish");
    drop(imp_tx);

    let imp_outcome = driver
        .import_rows(
            &db,
            RowImportPlan {
                create_table_sql: None,
                target_table: "items".into(),
                columns: vec!["document".into()],
                single_transaction: false,
                on_error: RowErrorPolicy::StopKeep,
            },
            imp_rx,
            prog_tx,
        )
        .await
        .expect("import_rows");
    assert_eq!(imp_outcome.inserted, 2);
    assert_eq!(imp_outcome.failed_count, 0);

    // 10. .explain("executionStats") on find and aggregate
    let explain_find = driver
        .execute_read(
            &db,
            r#"db.items.find({ score: { $gte: 100 } }).explain("executionStats")"#,
            None,
        )
        .await
        .expect("explain find executionStats");
    assert_eq!(explain_find.rows.len(), 1);
    let Value::Json(ref explain_doc) = explain_find.rows[0][1] else {
        panic!("expected JSON explain output");
    };
    assert!(
        explain_doc.get("queryPlanner").is_some() && explain_doc.get("executionStats").is_some(),
        "expected queryPlanner + executionStats in {explain_doc}"
    );

    let explain_agg = driver
        .execute_read(
            &db,
            r#"db.items.aggregate([{ $match: { score: { $gte: 100 } } }]).explain("executionStats")"#,
            None,
        )
        .await
        .expect("explain aggregate executionStats");
    assert_eq!(explain_agg.rows.len(), 1);

    // 11. adminCommand (serverStatus, currentOp), runCommand (dbStats), and validate
    let server_status = driver
        .execute_read(&db, r#"db.adminCommand({ serverStatus: 1 })"#, None)
        .await
        .expect("adminCommand serverStatus");
    assert_eq!(server_status.rows.len(), 1);

    let current_op = driver
        .execute_read(&db, r#"db.adminCommand({ currentOp: true })"#, None)
        .await
        .expect("adminCommand currentOp");
    assert_eq!(current_op.rows.len(), 1);

    let db_stats = driver
        .execute_read(&db, r#"db.runCommand({ dbStats: 1 })"#, None)
        .await
        .expect("runCommand dbStats");
    assert_eq!(db_stats.rows.len(), 1);

    let validate = driver
        .execute_read(&db, r#"db.items.validate()"#, None)
        .await
        .expect("items.validate()");
    assert_eq!(validate.rows.len(), 1);

    // 12. Read-only safety guards on execute_read
    for dangerous in [
        r#"db.items.insertOne({ sku: "EVIL" })"#,
        r#"db.items.aggregate([{ $out: "evil_out" }]).explain("executionStats")"#,
        r#"db.adminCommand({ killOp: 1, op: 42 })"#,
        r#"db.items.find({}).limit(1); db.items.drop()"#,
    ] {
        let err = driver
            .execute_read(&db, dangerous, None)
            .await
            .unwrap_err();
        assert!(
            matches!(err, MantaError::QueryRejected(_)),
            "expected QueryRejected for `{dangerous}`, got {err:?}"
        );
    }

    // 13. Cleanup test database and close
    driver
        .execute_write(&db, r#"db.runCommand({ dropDatabase: 1 })"#)
        .await
        .expect("cleanup dropDatabase");
    driver.close().await.expect("close");
}
