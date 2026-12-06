use manta_app::explorer::{
    LoadError, filter_explorer_tree, group_objects, kind_heading, shows_schema_level,
};
use manta_core::MantaError;
use manta_core::driver::{ObjectSchema, RoutineInfo, RoutineKind};

fn obj(schema: Option<&str>, name: &str, kind: &str) -> ObjectSchema {
    ObjectSchema {
        name: name.into(),
        schema: schema.map(Into::into),
        kind: kind.into(),
        columns: vec![],
        indexes: vec![],
        foreign_keys: vec![],
    }
}

#[test]
fn objects_group_by_schema_then_kind() {
    let groups = group_objects(&[
        obj(Some("public"), "users", "table"),
        obj(Some("audit"), "events", "table"),
        obj(Some("public"), "active_users", "view"),
        obj(Some("public"), "orders", "table"),
        obj(Some("public"), "daily", "materialized view"),
    ]);
    let flat: Vec<(Option<&str>, &str, Vec<&str>)> = groups
        .iter()
        .flat_map(|g| {
            g.kinds.iter().map(move |k| {
                (
                    g.schema.as_deref(),
                    k.kind.as_str(),
                    k.objects.iter().map(String::as_str).collect(),
                )
            })
        })
        .collect();
    assert_eq!(
        flat,
        vec![
            (Some("audit"), "table", vec!["events"]),
            (Some("public"), "table", vec!["orders", "users"]),
            (Some("public"), "view", vec!["active_users"]),
            (Some("public"), "materialized view", vec!["daily"]),
        ]
    );
}

#[test]
fn schemaless_engines_get_a_single_group() {
    let groups = group_objects(&[obj(None, "notes", "table"), obj(None, "v", "view")]);
    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0].schema, None);
    assert_eq!(groups[0].kinds.len(), 2);
    assert!(group_objects(&[]).is_empty());
}

#[test]
fn kind_headings_are_plural() {
    assert_eq!(kind_heading("table"), "Tables");
    assert_eq!(kind_heading("view"), "Views");
    assert_eq!(kind_heading("materialized view"), "Materialized views");
    assert_eq!(kind_heading("foreign table"), "Foreign tables");
}

#[test]
fn load_errors_keep_host_key_details_and_display_text() {
    let unknown = LoadError::from(MantaError::SshHostKeyUnknown {
        host: "bastion".into(),
        port: 22,
        fingerprint: "SHA256:abc".into(),
        public_key_openssh: "ssh-ed25519 AAAA".into(),
    });
    assert_eq!(
        unknown,
        LoadError::HostKeyUnknown {
            host: "bastion".into(),
            port: 22,
            fingerprint: "SHA256:abc".into(),
            public_key_openssh: "ssh-ed25519 AAAA".into(),
        }
    );
    let mismatch = LoadError::from(MantaError::SshHostKeyMismatch {
        host: "bastion".into(),
        port: 22,
        fingerprint: "SHA256:def".into(),
    });
    assert!(matches!(mismatch, LoadError::HostKeyMismatch { .. }));
    assert_eq!(
        LoadError::from(MantaError::Connection("refused".into())),
        LoadError::Other("connection error: refused".into())
    );
}

#[test]
fn schema_level_is_skipped_when_it_only_repeats_the_database() {
    // SQLite: database `main` with the single schema `main`.
    let sqlite = group_objects(&[obj(Some("main"), "users", "table")]);
    assert!(!shows_schema_level("main", &sqlite));
    // Schemaless objects.
    let none = group_objects(&[obj(None, "notes", "table")]);
    assert!(!shows_schema_level("app", &none));
    // A single schema that differs from the database stays visible.
    let pg = group_objects(&[obj(Some("public"), "users", "table")]);
    assert!(shows_schema_level("shop", &pg));
    // Several schemas always show, even if one is named like the database.
    let many = group_objects(&[
        obj(Some("shop"), "users", "table"),
        obj(Some("audit"), "events", "table"),
    ]);
    assert!(shows_schema_level("shop", &many));
}

#[test]
fn filter_explorer_tree_matches_across_all_object_kinds() {
    let schemas = group_objects(&[
        obj(Some("public"), "orders", "table"),
        obj(Some("public"), "users", "table"),
        obj(Some("public"), "v_order_totals", "view"),
        obj(Some("audit"), "events", "table"),
    ]);
    let routines = vec![
        RoutineInfo {
            kind: RoutineKind::Trigger,
            schema: Some("public".into()),
            name: "orders_audit".into(),
            signature: None,
            table: Some("public.orders".into()),
        },
        RoutineInfo {
            kind: RoutineKind::Function,
            schema: Some("audit".into()),
            name: "purge_events".into(),
            signature: Some("days int".into()),
            table: None,
        },
    ];
    let saved_queries = vec![
        ("q1".to_string(), "Daily Orders".to_string()),
        ("q2".to_string(), "Active Users".to_string()),
    ];
    let agents = vec![
        ("a1".to_string(), "Order analyst".to_string()),
        ("a2".to_string(), "Schema helper".to_string()),
    ];

    // Empty/whitespace query leaves the tree unfiltered and inactive.
    let unfiltered = filter_explorer_tree("   ", &saved_queries, &schemas, &routines, &agents);
    assert!(!unfiltered.query_active);
    assert_eq!(unfiltered.saved_query_ids, vec!["q1", "q2"]);
    assert_eq!(unfiltered.schemas, schemas);
    assert_eq!(unfiltered.routines, routines);
    assert_eq!(unfiltered.agent_session_ids, vec!["a1", "a2"]);

    // Case-insensitive match across tables, views, saved queries, routines, and agents;
    // empty schema groups (`audit`) and non-matching items are dropped.
    let filtered = filter_explorer_tree("order", &saved_queries, &schemas, &routines, &agents);
    assert!(filtered.query_active);
    assert_eq!(filtered.saved_query_ids, vec!["q1"]);
    assert_eq!(filtered.schemas.len(), 1);
    assert_eq!(filtered.schemas[0].schema.as_deref(), Some("public"));
    assert_eq!(filtered.schemas[0].kinds.len(), 2);
    assert_eq!(filtered.schemas[0].kinds[0].kind, "table");
    assert_eq!(filtered.schemas[0].kinds[0].objects, vec!["orders"]);
    assert_eq!(filtered.schemas[0].kinds[1].kind, "view");
    assert_eq!(filtered.schemas[0].kinds[1].objects, vec!["v_order_totals"]);
    assert_eq!(filtered.routines.len(), 1);
    assert_eq!(filtered.routines[0].name, "orders_audit");
    assert_eq!(filtered.agent_session_ids, vec!["a1"]);

    // `schema.name` matching also works for objects and routines.
    let by_schema =
        filter_explorer_tree("audit.events", &saved_queries, &schemas, &routines, &agents);
    assert!(by_schema.query_active);
    assert_eq!(by_schema.schemas.len(), 1);
    assert_eq!(by_schema.schemas[0].schema.as_deref(), Some("audit"));
    assert_eq!(by_schema.schemas[0].kinds[0].objects, vec!["events"]);

    let routine_by_schema = filter_explorer_tree(
        "audit.purge_events",
        &saved_queries,
        &schemas,
        &routines,
        &agents,
    );
    assert!(routine_by_schema.query_active);
    assert_eq!(routine_by_schema.routines.len(), 1);
    assert_eq!(routine_by_schema.routines[0].name, "purge_events");
}
