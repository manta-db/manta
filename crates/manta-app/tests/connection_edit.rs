use std::path::PathBuf;

use manta_app::connection_edit::{ApplyStep, ConnectionChange, apply_steps, classify_change};
use manta_core::connection::{AccessMode, ConnectionConfig, EngineKind, EnvTag};

fn cfg() -> ConnectionConfig {
    let mut c = ConnectionConfig::new("pg", EngineKind::Postgres, EnvTag::Local);
    c.host = Some("db".into());
    c.access_mode = AccessMode::AutoApprove;
    c
}

#[test]
fn identical_is_default() {
    let c = cfg();
    assert_eq!(
        classify_change(&c, &c.clone(), false),
        ConnectionChange::default()
    );
}

#[test]
fn rename_is_scope_only() {
    let old = cfg();
    let mut new = old.clone();
    new.name = "other".into();
    assert_eq!(
        classify_change(&old, &new, false),
        ConnectionChange {
            scope: true,
            ..Default::default()
        }
    );
    let mut new = old.clone();
    new.env_tag = EnvTag::Prod;
    assert!(classify_change(&old, &new, false).scope);
}

#[test]
fn read_only_downgrade() {
    let mut old = cfg();
    old.access_mode = AccessMode::AutoApprove;
    let mut new = old.clone();
    new.access_mode = AccessMode::ReadOnly;
    assert_eq!(
        classify_change(&old, &new, false),
        ConnectionChange {
            scope: true,
            became_read_only: true,
            ..Default::default()
        }
    );
    // Read-only to read-only is not a downgrade; leaving read-only is scope only.
    assert!(!classify_change(&new, &new, false).became_read_only);
    let out = classify_change(&new, &old, false);
    assert!(out.scope && !out.became_read_only);
}

#[test]
fn host_change_is_details() {
    let old = cfg();
    let mut new = old.clone();
    new.host = Some("other".into());
    assert_eq!(
        classify_change(&old, &new, false),
        ConnectionChange {
            details: true,
            ..Default::default()
        }
    );
}

#[test]
fn secrets_edited_is_details() {
    let c = cfg();
    assert_eq!(
        classify_change(&c, &c, true),
        ConnectionChange {
            details: true,
            ..Default::default()
        }
    );
}

#[test]
fn repo_path_only() {
    let old = cfg();
    let mut new = old.clone();
    new.project_repo_path = Some(PathBuf::from("/r"));
    assert_eq!(
        classify_change(&old, &new, false),
        ConnectionChange {
            repo_path: true,
            ..Default::default()
        }
    );
}

const READ_ONLY_NOTE: &str = "Connection changed to read-only";
const SETTINGS_NOTE: &str = "Connection settings changed \u{2014} please resubmit";

#[test]
fn apply_steps_scope_only() {
    let change = ConnectionChange {
        scope: true,
        ..Default::default()
    };
    assert_eq!(apply_steps(change), vec![ApplyStep::UpdateScopes]);
}

#[test]
fn apply_steps_read_only() {
    let change = ConnectionChange {
        scope: true,
        became_read_only: true,
        ..Default::default()
    };
    assert_eq!(
        apply_steps(change),
        vec![
            ApplyStep::UpdateScopes,
            ApplyStep::RejectPending(READ_ONLY_NOTE)
        ]
    );
}

#[test]
fn apply_steps_details() {
    let change = ConnectionChange {
        details: true,
        ..Default::default()
    };
    assert_eq!(
        apply_steps(change),
        vec![
            ApplyStep::RejectPending(SETTINGS_NOTE),
            ApplyStep::RetireDriver,
            ApplyStep::ReloadTrees
        ]
    );
}

#[test]
fn apply_steps_read_only_and_details() {
    let change = ConnectionChange {
        scope: true,
        details: true,
        became_read_only: true,
        repo_path: true,
    };
    assert_eq!(
        apply_steps(change),
        vec![
            ApplyStep::UpdateScopes,
            ApplyStep::RejectPending(READ_ONLY_NOTE),
            ApplyStep::RetireDriver,
            ApplyStep::ReloadTrees
        ]
    );
}

#[test]
fn apply_steps_scope_and_details() {
    let change = ConnectionChange {
        scope: true,
        details: true,
        ..Default::default()
    };
    assert_eq!(
        apply_steps(change),
        vec![
            ApplyStep::UpdateScopes,
            ApplyStep::RejectPending(SETTINGS_NOTE),
            ApplyStep::RetireDriver,
            ApplyStep::ReloadTrees
        ]
    );
}

#[test]
fn apply_steps_repo_path_only() {
    let change = ConnectionChange {
        repo_path: true,
        ..Default::default()
    };
    assert!(apply_steps(change).is_empty());
    assert!(apply_steps(ConnectionChange::default()).is_empty());
}
