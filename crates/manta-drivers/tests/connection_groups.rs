use std::path::PathBuf;
use std::sync::Arc;

use manta_core::connection::{ConnectionConfig, EngineKind, EnvTag, ResolvedSecrets};
use manta_drivers::store::{ConnectionStore, InMemorySecretStore};

fn setup() -> (tempfile::TempDir, PathBuf, ConnectionStore) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cfg").join("connections.json");
    let store = ConnectionStore::new(path.clone(), Arc::new(InMemorySecretStore::default()));
    (dir, path, store)
}

fn pg(name: &str) -> ConnectionConfig {
    let mut c = ConnectionConfig::new(name, EngineKind::Postgres, EnvTag::Local);
    c.host = Some("h".into());
    c
}

fn pw(p: &str) -> ResolvedSecrets {
    ResolvedSecrets {
        password: Some(p.into()),
        ..Default::default()
    }
}

#[test]
fn list_groups_missing_file_is_empty() {
    let (_d, _p, store) = setup();
    assert_eq!(store.list_groups().unwrap(), Vec::<String>::new());
}

#[test]
fn list_groups_appends_groups_used_by_connections() {
    let (_d, path, store) = setup();
    for g in [Some("A"), Some(" b "), None, Some("A")] {
        let mut c = pg("c");
        c.group = g.map(Into::into);
        store.save(c, ResolvedSecrets::default()).unwrap();
    }
    std::fs::write(
        path.with_file_name("connection_groups.json"),
        r#"{"version":1,"groups":["B"]}"#,
    )
    .unwrap();
    assert_eq!(store.list_groups().unwrap(), vec!["B", "A"]);
}

#[test]
fn rewrite_persists_both_files_and_keeps_secrets() {
    let (_d, path, store) = setup();
    let c = store.save(pg("a"), pw("secret")).unwrap();
    store
        .rewrite(|c, g| {
            g.push("Empty".into());
            c[0].group = Some("Empty".into());
        })
        .unwrap();
    let raw = std::fs::read_to_string(path.with_file_name("connection_groups.json")).unwrap();
    let v: serde_json::Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(v, serde_json::json!({"version":1,"groups":["Empty"]}));
    assert_eq!(store.list().unwrap()[0].group.as_deref(), Some("Empty"));
    assert_eq!(
        store.resolve_secrets(&c.id).unwrap().password.as_deref(),
        Some("secret")
    );
}

#[test]
fn rewrite_refuses_changed_id_set() {
    let (_d, _p, store) = setup();
    store.save(pg("a"), ResolvedSecrets::default()).unwrap();
    let before = store.list().unwrap();
    assert!(
        store
            .rewrite(|c, _| {
                c.pop();
            })
            .is_err()
    );
    assert_eq!(store.list().unwrap(), before);
}

#[test]
fn rewrite_refuses_duplicate_group_names() {
    let (_d, path, store) = setup();
    store.save(pg("a"), ResolvedSecrets::default()).unwrap();
    assert!(
        store
            .rewrite(|_, g| {
                g.push("Work".into());
                g.push("work".into());
            })
            .is_err()
    );
    assert!(!path.with_file_name("connection_groups.json").exists());
}

#[cfg(unix)]
#[test]
fn rewrite_failure_leaves_files_untouched() {
    use std::os::unix::fs::PermissionsExt;
    let (_d, path, store) = setup();
    store.save(pg("a"), ResolvedSecrets::default()).unwrap();
    let before = store.list().unwrap();
    let groups_before = store.list_groups().unwrap();
    let cfg_dir = path.parent().unwrap();
    std::fs::set_permissions(cfg_dir, std::fs::Permissions::from_mode(0o555)).unwrap();
    // Root ignores directory modes; skip when the probe write succeeds.
    if std::fs::write(cfg_dir.join("probe"), b"x").is_ok() {
        std::fs::set_permissions(cfg_dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        return;
    }
    let res = store.rewrite(|c, g| {
        g.push("X".into());
        c[0].group = Some("X".into());
    });
    std::fs::set_permissions(cfg_dir, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(res.is_err());
    assert_eq!(store.list().unwrap(), before);
    assert_eq!(store.list_groups().unwrap(), groups_before);
}

#[test]
fn duplicate_copies_secrets_into_new_ref() {
    let (_d, _p, store) = setup();
    let a = store.save(pg("A"), pw("pw")).unwrap();
    let b = store.save(pg("B"), ResolvedSecrets::default()).unwrap();
    let mut dup = a.clone();
    dup.id = "new-id".into();
    dup.name = "A copy".into();
    let saved = store.duplicate(&a.id, dup).unwrap();
    assert_ne!(saved.secret_ref, a.secret_ref);
    assert!(saved.secret_ref.is_some());
    assert_eq!(
        store
            .resolve_secrets(&saved.id)
            .unwrap()
            .password
            .as_deref(),
        Some("pw")
    );
    let ids: Vec<_> = store.list().unwrap().into_iter().map(|c| c.id).collect();
    assert_eq!(ids, vec![a.id, saved.id, b.id]);
}

#[test]
fn duplicate_without_secrets_writes_no_secret() {
    let (_d, _p, store) = setup();
    let mut cfg = ConnectionConfig::new("s", EngineKind::Sqlite, EnvTag::Local);
    cfg.file_path = Some("/tmp/x.db".into());
    let a = store.save(cfg, ResolvedSecrets::default()).unwrap();
    let mut dup = a.clone();
    dup.id = "new-id".into();
    let saved = store.duplicate(&a.id, dup).unwrap();
    assert_eq!(saved.secret_ref, None);
}

#[test]
fn corrupt_groups_file_keeps_connections_listable_and_blocks_rewrite() {
    let (_d, path, store) = setup();
    store.save(pg("c"), ResolvedSecrets::default()).unwrap();
    let groups_path = path.with_file_name("connection_groups.json");
    std::fs::write(&groups_path, "not json").unwrap();
    assert_eq!(store.list().unwrap().len(), 1);
    assert!(store.list_groups().is_err());
    assert!(store.rewrite(|_, _| {}).is_err());
    assert_eq!(std::fs::read_to_string(&groups_path).unwrap(), "not json");
}
