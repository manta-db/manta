use std::path::PathBuf;

use manta_app::connection_edit::{
    ApplyStep, ConnectionChange, DELETED_NOTE, DeleteImpact, DeleteOutcome, apply_steps,
    classify_change, delete_message, delete_outcome,
};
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

    let mut cmd_cfg = old.clone();
    cmd_cfg.tunnel_command = Some(manta_core::connection::TunnelCommandConfig {
        command: "kubectl port-forward svc/pg {local_port}:5432".into(),
        local_port: None,
        ready_timeout_secs: 15,
    });
    assert_eq!(
        classify_change(&old, &cmd_cfg, false),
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
        key_separator: false,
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

#[test]
fn delete_message_copy() {
    assert_eq!(
        delete_message(DeleteImpact {
            tabs: 3,
            agents: 1,
            pending: 2
        }),
        "This closes 3 tabs, stops 1 agent and rejects 2 pending approvals. \
         The saved credentials are removed from the keyring."
    );
    assert_eq!(
        delete_message(DeleteImpact {
            tabs: 1,
            agents: 2,
            pending: 1
        }),
        "This closes 1 tab, stops 2 agents and rejects 1 pending approval. \
         The saved credentials are removed from the keyring."
    );
    assert_eq!(
        delete_message(DeleteImpact {
            tabs: 0,
            agents: 0,
            pending: 0
        }),
        "This closes 0 tabs, stops 0 agents and rejects 0 pending approvals. \
         The saved credentials are removed from the keyring."
    );
}

#[test]
fn delete_failure_keeps_row() {
    match delete_outcome(Err("keyring locked".into())) {
        DeleteOutcome::Failed(msg) => assert!(msg.contains("keyring locked"), "{msg}"),
        other => panic!("expected Failed, got {other:?}"),
    }
    assert_eq!(delete_outcome(Ok(())), DeleteOutcome::Removed);
}

#[test]
fn delete_note_copy() {
    assert_eq!(DELETED_NOTE, "Connection deleted");
}

#[test]
fn org_metadata_changes_do_not_trigger_reconnect_or_scope_updates() {
    let old = cfg();
    let mut new = old.clone();
    new.group = Some("Work".into());
    new.tags = vec!["billing".into()];
    new.favorite = true;
    let change = classify_change(&old, &new, false);
    assert_eq!(change, ConnectionChange::default());
    assert!(apply_steps(change).is_empty());
}

#[test]
fn timeout_only_change_updates_scopes_only() {
    let old = cfg();
    let mut new = old.clone();
    new.agent_query_timeout_secs = 5;
    let change = classify_change(&old, &new, false);
    assert_eq!(
        change,
        ConnectionChange {
            scope: true,
            ..Default::default()
        }
    );
    assert_eq!(apply_steps(change), vec![ApplyStep::UpdateScopes]);
}
