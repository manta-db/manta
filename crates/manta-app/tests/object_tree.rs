use manta_app::explorer::{LoadError, group_objects, kind_heading, shows_schema_level};
use manta_core::MantaError;
use manta_core::driver::ObjectSchema;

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
