//! GPUI-free classification of what an edit changed, so the shell knows what to refresh.

use manta_core::connection::{AccessMode, ConnectionConfig};

/// What differs between the saved config and the edited one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ConnectionChange {
    /// Name, environment tag, access mode or agent query timeout changed: live scopes and
    /// labels need updating.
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
            || old.access_mode != new.access_mode
            || old.agent_query_timeout_secs != new.agent_query_timeout_secs,
        details: old.host != new.host
            || old.port != new.port
            || old.username != new.username
            || old.default_database != new.default_database
            || old.file_path != new.file_path
            || old.ssh != new.ssh
            || old.tunnel_command != new.tunnel_command
            || old.tls != new.tls
            || old.credential_profile_id != new.credential_profile_id
            || old.credential_source != new.credential_source
            || old.ssh_profile_id != new.ssh_profile_id
            || old.aws_iam != new.aws_iam
            || old.socks5_proxy != new.socks5_proxy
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
    /// Rewrite the live agent scopes of the connection (name, env tag, access mode, agent
    /// query timeout).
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

/// Note on pending approvals rejected when their connection is deleted.
pub const DELETED_NOTE: &str = "Connection deleted";

/// What deleting a connection tears down, counted when the confirm dialog opens.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DeleteImpact {
    /// Open tabs of the connection's worktrees.
    pub tabs: usize,
    /// Running agents of the connection.
    pub agents: usize,
    /// Approvals of the connection waiting for a decision.
    pub pending: usize,
}

/// The confirm dialog's message for `impact`.
pub fn delete_message(impact: DeleteImpact) -> String {
    let count =
        |n: usize, one: &str, many: &str| format!("{n} {}", if n == 1 { one } else { many });
    format!(
        "This closes {}, stops {} and rejects {}. The saved credentials are removed from the \
         keyring.",
        count(impact.tabs, "tab", "tabs"),
        count(impact.agents, "agent", "agents"),
        count(impact.pending, "pending approval", "pending approvals"),
    )
}

/// How a delete ended, from the store's result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeleteOutcome {
    /// The connection and its secrets are gone: drop its row.
    Removed,
    /// The store failed: keep the row and show this message.
    Failed(String),
}

/// Maps the store's delete result (its error as text, which never holds a secret).
pub fn delete_outcome(store_result: Result<(), String>) -> DeleteOutcome {
    match store_result {
        Ok(()) => DeleteOutcome::Removed,
        Err(err) => DeleteOutcome::Failed(format!("Could not delete the connection: {err}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use manta_core::connection::{
        AwsIamAuthConfig, CredentialSource, EngineKind, EnvTag, Socks5ProxyConfig, TlsConfig,
    };

    fn sample_cfg() -> ConnectionConfig {
        ConnectionConfig {
            id: "c1".into(),
            name: "db".into(),
            engine: EngineKind::Postgres,
            env_tag: EnvTag::Local,
            access_mode: AccessMode::ApprovalRequired,
            host: Some("localhost".into()),
            port: Some(5432),
            username: Some("pg".into()),
            default_database: Some("app".into()),
            file_path: None,
            ssh: None,
            tunnel_command: None,
            tls: TlsConfig::default(),
            secret_ref: None,
            project_repo_path: None,
            favorite: false,
            group: None,
            tags: Vec::new(),
            agent_query_timeout_secs: 30,
            credential_profile_id: None,
            credential_source: None,
            ssh_profile_id: None,
            aws_iam: None,
            socks5_proxy: None,
            engine_options: None,
        }
    }

    #[test]
    fn wave_d_fields_trigger_details_change() {
        let base = sample_cfg();

        let mut c1 = base.clone();
        c1.credential_profile_id = Some("cred-1".into());
        assert!(classify_change(&base, &c1, false).details);

        let mut c2 = base.clone();
        c2.credential_source = Some(CredentialSource::Env {
            var: "DB_PASS".into(),
        });
        assert!(classify_change(&base, &c2, false).details);

        let mut c3 = base.clone();
        c3.ssh_profile_id = Some("ssh-1".into());
        assert!(classify_change(&base, &c3, false).details);

        let mut c4 = base.clone();
        c4.aws_iam = Some(AwsIamAuthConfig {
            region: "us-east-1".into(),
            profile: None,
        });
        assert!(classify_change(&base, &c4, false).details);

        let mut c5 = base.clone();
        c5.socks5_proxy = Some(Socks5ProxyConfig {
            host: "127.0.0.1".into(),
            port: 1080,
            username: None,
        });
        assert!(classify_change(&base, &c5, false).details);
    }
}
