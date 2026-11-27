//! GPUI-free classification of what an edit changed, so the shell knows what to refresh.

use manta_core::connection::{AccessMode, ConnectionConfig};

/// What differs between the saved config and the edited one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ConnectionChange {
    /// Name, environment tag or access mode changed: live scopes and labels need updating.
    pub scope: bool,
    /// Anything that affects how the connection is made (or a secret): drop the cached driver.
    pub details: bool,
    /// The new access mode is read-only and the old one was not.
    pub became_read_only: bool,
    /// The project repo path changed: applies to agents launched afterwards.
    pub repo_path: bool,
}

/// Compares `old` and `new`; `secrets_edited` is true when any secret was set or cleared.
pub fn classify_change(
    old: &ConnectionConfig,
    new: &ConnectionConfig,
    secrets_edited: bool,
) -> ConnectionChange {
    ConnectionChange {
        scope: old.name != new.name
            || old.env_tag != new.env_tag
            || old.access_mode != new.access_mode,
        details: old.host != new.host
            || old.port != new.port
            || old.username != new.username
            || old.default_database != new.default_database
            || old.file_path != new.file_path
            || old.ssh != new.ssh
            || old.tls != new.tls
            || secrets_edited,
        became_read_only: new.access_mode == AccessMode::ReadOnly
            && old.access_mode != AccessMode::ReadOnly,
        repo_path: old.project_repo_path != new.project_repo_path,
    }
}

/// Note on pending approvals rejected when a connection becomes read-only.
pub const READ_ONLY_NOTE: &str = "Connection changed to read-only";
/// Note on pending approvals rejected when a connection's details change.
pub const SETTINGS_CHANGED_NOTE: &str = "Connection settings changed — please resubmit";

/// One thing the shell does, in order, after an edit was saved.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApplyStep {
    /// Rewrite the live agent scopes of the connection (name, env tag, access mode).
    UpdateScopes,
    /// Reject the connection's pending approvals with this note.
    RejectPending(&'static str),
    /// Drop the cached driver; work already using it finishes first.
    RetireDriver,
    /// Reload the connection's database list and open object trees.
    ReloadTrees,
}

/// The steps for `change`, in order. A downgrade to read-only and a details change both
/// reject pending approvals once, with the read-only note winning. A repo path change needs
/// no step (it applies to agents launched afterwards).
pub fn apply_steps(change: ConnectionChange) -> Vec<ApplyStep> {
    let mut steps = Vec::new();
    if change.scope {
        steps.push(ApplyStep::UpdateScopes);
    }
    if change.became_read_only {
        steps.push(ApplyStep::RejectPending(READ_ONLY_NOTE));
    } else if change.details {
        steps.push(ApplyStep::RejectPending(SETTINGS_CHANGED_NOTE));
    }
    if change.details {
        steps.push(ApplyStep::RetireDriver);
        steps.push(ApplyStep::ReloadTrees);
    }
    steps
}
