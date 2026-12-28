//! GPUI-free classification of what an edit changed, so the shell knows what to refresh.

use crate::i18n::tr;
use crate::trf;
use manta_core::connection::{AccessMode, ConnectionConfig, EngineOptions};

/// What differs between the saved config and the edited one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ConnectionChange {
    /// Name, environment tag, access mode or agent query timeout changed: live scopes and
    /// labels need updating.
    pub scope: bool,
    /// Anything that affects how the connection is made (or a secret): drop the cached driver.
    pub details: bool,
    /// Only the names of keys are split differently: the server stays the same.
    pub key_separator: bool,
    /// The new access mode is read-only and the old one was not.
    pub became_read_only: bool,
    /// The project repo path changed: applies to agents launched afterwards.
    pub repo_path: bool,
}

/// The options that affect how the connection is made, without the ones that say nothing new.
fn connect_options(cfg: &ConnectionConfig) -> Option<EngineOptions> {
    let mut options = cfg.engine_options.clone()?;
    // Each field by name, so that a new one has to be sorted in here.
    if let EngineOptions::Redis {
        topology: _,
        extra_nodes: _,
        sentinel_master: _,
        sentinel_uses_auth: _,
        key_separator,
    } = &mut options
    {
        *key_separator = None;
    }
    options.unless_default()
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
        // Only an import can change the engine.
        details: old.engine != new.engine
            || old.host != new.host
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
            || connect_options(old) != connect_options(new)
            || secrets_edited,
        key_separator: old.key_separator() != new.key_separator(),
        became_read_only: new.access_mode == AccessMode::ReadOnly
            && old.access_mode != AccessMode::ReadOnly,
        repo_path: old.project_repo_path != new.project_repo_path,
    }
}

/// The connections of `old` that are saved with other settings in `new`: before, now and what
/// changed. `overwritten` has the ids whose secrets may be others, which the lists do not tell.
pub fn changed_connections(
    old: &[ConnectionConfig],
    new: &[ConnectionConfig],
    overwritten: &[String],
) -> Vec<(ConnectionConfig, ConnectionConfig, ConnectionChange)> {
    old.iter()
        .filter_map(|old| {
            let new = new.iter().find(|new| new.id == old.id)?;
            let change = classify_change(old, new, overwritten.contains(&new.id));
            (change != ConnectionChange::default()).then(|| (old.clone(), new.clone(), change))
        })
        .collect()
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
    // The driver splits the key names of the sidebar.
    if change.details || change.key_separator {
        steps.push(ApplyStep::RetireDriver);
    }
    if change.details {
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
    let tabs = match impact.tabs {
        1 => tr("1 tab").to_string(),
        n => trf!("{n} tabs", n = n),
    };
    let agents = match impact.agents {
        1 => tr("1 agent").to_string(),
        n => trf!("{n} agents", n = n),
    };
    let approvals = match impact.pending {
        1 => tr("1 pending approval").to_string(),
        n => trf!("{n} pending approvals", n = n),
    };
    trf!(
        "This closes {tabs}, stops {agents} and rejects {approvals}. The saved credentials are \
         removed from the keyring.",
        tabs = tabs,
        agents = agents,
        approvals = approvals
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
        Err(err) => DeleteOutcome::Failed(trf!("Could not delete the connection: {err}", err = err)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::form::{ConnectionForm, StoredSecrets};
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

    fn changed(
        base: &ConnectionConfig,
        change: impl FnOnce(&mut ConnectionConfig),
    ) -> ConnectionChange {
        let mut new = base.clone();
        change(&mut new);
        classify_change(base, &new, false)
    }

    #[test]
    fn a_reload_finds_the_connections_with_other_settings() {
        let named = |id: &str| ConnectionConfig { id: id.into(), ..sample_cfg() };
        let old = ["same", "moved", "password", "renamed", "sorted", "deleted"].map(named);
        let mut new = old[..5].to_vec();
        new[1].host = Some("other".into());
        new[3].name = "new name".into();
        (new[4].favorite, new[4].group) = (true, Some("team".into()));
        // Written by the driver when it got its first tokens.
        new[4].secret_ref = Some("ref".into());
        new.push(named("added"));
        new.reverse();

        let overwritten = ["password".to_string(), "added".into()];
        let found = changed_connections(&old, &new, &overwritten);
        let details = ConnectionChange { details: true, ..Default::default() };
        let scope = ConnectionChange { scope: true, ..Default::default() };
        let ids: Vec<_> = found.iter().map(|(old, _, change)| (&*old.id, *change)).collect();
        assert_eq!(ids, [("moved", details), ("password", details), ("renamed", scope)]);
        assert_eq!((&found[0].0, &found[0].1), (&old[1], &new[4]));

        let mut engine = old[0].clone();
        engine.engine = EngineKind::Redis;
        assert!(classify_change(&old[0], &engine, false).details);
    }

    #[test]
    fn options_that_lead_to_another_server_are_details() {
        let mut redis = sample_cfg();
        redis.engine = EngineKind::Redis;
        let with = |json: serde_json::Value| {
            let options = serde_json::from_value(json).unwrap();
            move |c: &mut ConnectionConfig| c.engine_options = Some(options)
        };
        let reconnect = [
            ApplyStep::RejectPending(SETTINGS_CHANGED_NOTE),
            ApplyStep::RetireDriver,
            ApplyStep::ReloadTrees,
        ];
        assert!(changed(&redis, |c| c.host = Some("other".into())).details);
        for options in [
            serde_json::json!({"kind": "redis", "topology": "cluster"}),
            serde_json::json!({"kind": "redis", "extra_nodes": ["h2"]}),
            serde_json::json!({"kind": "redis", "sentinel_master": "m"}),
            serde_json::json!({"kind": "redis", "sentinel_uses_auth": true}),
        ] {
            let change = changed(&redis, with(options.clone()));
            assert!(change.details, "{options}");
            assert_eq!(apply_steps(change), reconnect);
        }
        // What an older file says, and what is saved now.
        let same = changed(&redis, with(serde_json::json!({"kind": "redis"})));
        assert_eq!(same, ConnectionChange::default());

        let mut clickhouse = sample_cfg();
        clickhouse.engine = EngineKind::ClickHouse;
        with(serde_json::json!({"kind": "click_house", "native_port": 9000}))(&mut clickhouse);
        assert_eq!(changed(&clickhouse, |_| {}), ConnectionChange::default());
        let other = serde_json::json!({"kind": "click_house", "native_port": 9001});
        assert_eq!(apply_steps(changed(&clickhouse, with(other))), reconnect);
        assert!(changed(&clickhouse, |c| c.engine_options = None).details);
    }

    #[test]
    fn another_key_separator_only_gets_a_new_driver() {
        let mut redis = sample_cfg();
        redis.engine = EngineKind::Redis;
        let separator = |text: &str| {
            let json = serde_json::json!({"kind": "redis", "key_separator": text});
            let options = serde_json::from_value(json).unwrap();
            move |c: &mut ConnectionConfig| c.engine_options = Some(options)
        };
        let change = changed(&redis, separator("/"));
        assert!(!change.details && change.key_separator);
        assert_eq!(apply_steps(change), [ApplyStep::RetireDriver]);
        assert_eq!(changed(&redis, separator(":")), ConnectionChange::default());
    }

    #[test]
    fn a_rename_that_writes_default_options_is_no_changed_connection() {
        for engine in [
            EngineKind::Redshift,
            EngineKind::Trino,
            EngineKind::Presto,
            EngineKind::Druid,
            EngineKind::Pinot,
        ] {
            let mut old = sample_cfg();
            old.engine = engine;
            let mut form = ConnectionForm::from_config(&old);
            form.name = "renamed".into();
            let (new, _) = form.to_config_and_edits(&old, &StoredSecrets::default()).unwrap();
            assert!(new.engine_options.is_some(), "{engine:?}");
            let change = classify_change(&old, &new, false);
            let renamed = ConnectionChange { scope: true, ..Default::default() };
            assert_eq!(change, renamed, "{engine:?}");
        }
    }
}
