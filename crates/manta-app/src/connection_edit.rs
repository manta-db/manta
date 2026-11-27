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
