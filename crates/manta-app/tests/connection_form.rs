use manta_app::form::{ConnectionForm, Field, SshAuth, TunnelMode};
use manta_core::connection::{AccessMode, EngineKind, EnvTag};

fn fields(form: &ConnectionForm) -> Vec<Field> {
    form.validate().into_iter().map(|e| e.field).collect()
}

#[test]
fn form_validation() {
    // File engines need a path.
    let mut sqlite = ConnectionForm::new(EngineKind::Sqlite);
    sqlite.name = "local".into();
    assert_eq!(fields(&sqlite), vec![Field::FilePath]);
    sqlite.file_path = "/tmp/app.db".into();
    assert!(sqlite.validate().is_empty());

    // Network engines need host and a valid port; the engine default port is prefilled.
    let mut pg = ConnectionForm::new(EngineKind::Postgres);
    assert_eq!(pg.port, "5432");
    pg.port.clear();
    assert_eq!(fields(&pg), vec![Field::Name, Field::Host, Field::Port]);
    pg.name = "pg".into();
    pg.host = "db.internal".into();
    pg.port = "not-a-port".into();
    assert_eq!(fields(&pg), vec![Field::Port]);
    pg.port = "5432".into();
    assert!(pg.validate().is_empty());

    // SSH needs host/port/user, and a key path for key auth.
    pg.tunnel_mode = TunnelMode::Ssh;
    pg.ssh_auth = SshAuth::PrivateKey;
    pg.ssh_port.clear();
    assert_eq!(
        fields(&pg),
        vec![
            Field::SshHost,
            Field::SshPort,
            Field::SshUsername,
            Field::SshKeyPath
        ]
    );
    pg.tunnel_mode = TunnelMode::Off;

    // mTLS needs both the client certificate and its key.
    pg.tls_enabled = true;
    pg.tls_client_cert_path = "/certs/client.pem".into();
    assert_eq!(fields(&pg), vec![Field::TlsClientKey]);
    pg.tls_enabled = false;

    // Prod + Auto-approve raises the warning (it is not a blocker).
    pg.env_tag = EnvTag::Prod;
    pg.access_mode = AccessMode::AutoApprove;
    assert!(pg.shows_prod_warning());
    assert!(pg.validate().is_empty());
    let (cfg, _) = pg.to_config_and_secrets().expect("valid form");
    assert!(cfg.requires_prod_auto_approve_warning());

    pg.env_tag = EnvTag::Staging;
    assert!(!pg.shows_prod_warning());
    pg.env_tag = EnvTag::Prod;
    pg.access_mode = AccessMode::ReadOnly;
    assert!(!pg.shows_prod_warning());

    // Invalid forms do not produce a config.
    pg.host.clear();
    assert!(pg.to_config_and_secrets().is_err());
}

#[test]
fn form_to_config_keeps_secret_out_of_config() {
    let mut pg = ConnectionForm::new(EngineKind::Postgres);
    pg.name = "orders".into();
    pg.host = "db.internal".into();
    pg.username = "app".into();
    pg.password = "pw-hunter2".into();
    pg.database = "orders".into();
    pg.tunnel_mode = TunnelMode::Ssh;
    pg.ssh_host = "bastion".into();
    pg.ssh_username = "ops".into();
    pg.ssh_auth = SshAuth::PrivateKey;
    pg.ssh_key_path = "/home/ops/.ssh/id_ed25519".into();
    pg.ssh_passphrase = "pp-swordfish".into();
    pg.ssh_password = "ignored-for-key-auth".into();
    pg.project_repo_path = Some("/src/orders".into());

    let (cfg, secrets) = pg.to_config_and_secrets().expect("valid form");
    assert_eq!(secrets.password.as_deref(), Some("pw-hunter2"));
    assert_eq!(secrets.ssh_passphrase.as_deref(), Some("pp-swordfish"));
    assert_eq!(secrets.ssh_password, None);
    assert_eq!(secrets.sqlcipher_key, None);

    assert_eq!(cfg.name, "orders");
    assert_eq!(cfg.host.as_deref(), Some("db.internal"));
    assert_eq!(cfg.port, Some(5432));
    assert_eq!(cfg.username.as_deref(), Some("app"));
    assert_eq!(cfg.default_database.as_deref(), Some("orders"));
    assert_eq!(cfg.file_path, None);
    assert_eq!(
        cfg.secret_ref, None,
        "the store assigns the secret_ref on save"
    );
    assert_eq!(cfg.access_mode, AccessMode::ApprovalRequired);
    assert_eq!(
        cfg.project_repo_path.as_deref(),
        Some(std::path::Path::new("/src/orders"))
    );
    let ssh = cfg.ssh.as_ref().expect("ssh config");
    assert_eq!((ssh.host.as_str(), ssh.port), ("bastion", 22));
    assert_eq!(ssh.username, "ops");
    assert_eq!(
        ssh.private_key_path.as_deref(),
        Some(std::path::Path::new("/home/ops/.ssh/id_ed25519"))
    );

    let json = serde_json::to_string(&cfg).expect("serialize");
    let debug = format!("{cfg:?}");
    for secret in ["pw-hunter2", "pp-swordfish", "ignored-for-key-auth"] {
        assert!(
            !json.contains(secret),
            "{secret} leaked into the saved config"
        );
        assert!(!debug.contains(secret), "{secret} leaked into Debug");
    }

    // SQLite: only the file path and SQLCipher key apply; network fields are dropped.
    let mut sqlite = ConnectionForm::new(EngineKind::Sqlite);
    sqlite.name = "local".into();
    sqlite.file_path = "/data/app.db".into();
    sqlite.sqlcipher_key = "cipher-key-1".into();
    sqlite.host = "stale-host".into();
    sqlite.password = "stale-password".into();
    let (cfg, secrets) = sqlite.to_config_and_secrets().expect("valid form");
    assert_eq!(secrets.sqlcipher_key.as_deref(), Some("cipher-key-1"));
    assert_eq!(secrets.password, None);
    assert_eq!(cfg.host, None);
    assert_eq!(cfg.port, None);
    assert_eq!(
        cfg.file_path.as_deref(),
        Some(std::path::Path::new("/data/app.db"))
    );
    assert!(
        !serde_json::to_string(&cfg)
            .unwrap()
            .contains("cipher-key-1")
    );
}

#[test]
fn form_reads_the_mtls_client_key_into_secrets_only() {
    let dir = tempfile::tempdir().expect("tempdir");
    let key_path = dir.path().join("client.key");
    std::fs::write(&key_path, "-----BEGIN PRIVATE KEY-----\nsecretbody\n").unwrap();

    let mut my = ConnectionForm::new(EngineKind::MySql);
    my.name = "my".into();
    my.host = "db".into();
    my.tls_enabled = true;
    my.tls_client_cert_path = "/certs/client.pem".into();
    my.tls_client_key_path = key_path.display().to_string();
    let (cfg, secrets) = my.to_config_and_secrets().expect("valid form");
    assert!(cfg.tls.enabled);
    assert!(
        secrets
            .tls_client_key_pem
            .as_deref()
            .unwrap()
            .contains("secretbody")
    );
    assert!(!serde_json::to_string(&cfg).unwrap().contains("secretbody"));

    my.tls_client_key_path = dir.path().join("missing.key").display().to_string();
    let errs = my.to_config_and_secrets().expect_err("unreadable key");
    assert_eq!(errs[0].field, Field::TlsClientKey);
}

#[test]
fn form_expands_tilde_in_ssh_key_and_tls_paths() {
    let home = dirs::home_dir().expect("home dir");
    let mut pg = ConnectionForm::new(EngineKind::Postgres);
    pg.name = "pg".into();
    pg.host = "db".into();
    pg.tunnel_mode = TunnelMode::Ssh;
    pg.ssh_host = "bastion".into();
    pg.ssh_username = "ops".into();
    pg.ssh_auth = SshAuth::PrivateKey;
    pg.ssh_key_path = " ~/.ssh/id_ed25519 ".into();
    pg.tls_enabled = true;
    pg.tls_ca_cert_path = "~/certs/ca.pem".into();
    let (cfg, _) = pg.to_config_and_secrets().expect("valid form");
    let ssh = cfg.ssh.expect("ssh config");
    assert_eq!(ssh.private_key_path, Some(home.join(".ssh/id_ed25519")));
    assert_eq!(cfg.tls.ca_cert_path, Some(home.join("certs/ca.pem")));

    // Only the current user's `~/` is expanded; `~user` stays as typed.
    pg.tls_ca_cert_path = "~user/ca.pem".into();
    let (cfg, _) = pg.to_config_and_secrets().expect("valid form");
    assert_eq!(
        cfg.tls.ca_cert_path.as_deref(),
        Some(std::path::Path::new("~user/ca.pem"))
    );

    // mTLS: the client key is read from the expanded path.
    pg.tls_client_cert_path = "~/certs/client.pem".into();
    pg.tls_client_key_path = "~/manta-test-missing-client.key".into();
    let errs = pg.to_config_and_secrets().expect_err("missing key");
    let missing = home.join("manta-test-missing-client.key");
    assert!(
        errs[0].message.contains(&missing.display().to_string()),
        "{}",
        errs[0].message
    );
}

mod edit_mode {
    use manta_app::form::{ConnectionForm, SshAuth, StoredSecrets};
    use manta_core::connection::{
        AccessMode, ConnectionConfig, EngineKind, EnvTag, SshConfig, TlsConfig,
    };
    use manta_drivers::store::{SecretEdit, SecretEdits};
    use std::path::PathBuf;

    fn full_cfg() -> ConnectionConfig {
        let mut cfg = ConnectionConfig::new("prod pg", EngineKind::Postgres, EnvTag::Prod);
        cfg.secret_ref = Some("ref-1".into());
        cfg.access_mode = AccessMode::ReadOnly;
        cfg.host = Some("db.internal".into());
        cfg.port = Some(5433);
        cfg.username = Some("app".into());
        cfg.default_database = Some("main".into());
        cfg.project_repo_path = Some(PathBuf::from("/repo"));
        cfg.ssh = Some(SshConfig {
            host: "bastion".into(),
            port: 2222,
            username: "jump".into(),
            private_key_path: Some(PathBuf::from("/home/u/.ssh/id")),
            secret_ref: None,
            ..Default::default()
        });
        cfg.tls = TlsConfig {
            enabled: true,
            ca_cert_path: Some(PathBuf::from("/certs/ca.pem")),
            client_cert_path: Some(PathBuf::from("/certs/client.pem")),
            client_key_secret_ref: None,
            danger_accept_invalid_certs: true,
        };
        cfg
    }

    #[test]
    fn from_config_round_trips() {
        let cfg = full_cfg();
        let form = ConnectionForm::from_config(&cfg);
        assert_eq!(form.ssh_auth, SshAuth::PrivateKey);
        assert!(form.password.is_empty() && form.tls_client_key_path.is_empty());
        let (back, edits) = form
            .to_config_and_edits(&cfg, &StoredSecrets::default())
            .unwrap();
        assert_eq!(back, cfg);
        assert_eq!(edits, SecretEdits::default());
    }

    #[test]
    fn typed_password_is_set() {
        let cfg = full_cfg();
        let mut form = ConnectionForm::from_config(&cfg);
        form.password = "pw".into();
        let (_, edits) = form
            .to_config_and_edits(&cfg, &StoredSecrets::default())
            .unwrap();
        assert_eq!(edits.password, SecretEdit::Set("pw".into()));
        assert_eq!(edits.ssh_passphrase, SecretEdit::Keep);
    }

    #[test]
    fn cleared_flag_is_clear() {
        let cfg = full_cfg();
        let form = ConnectionForm::from_config(&cfg);
        let cleared = StoredSecrets {
            password: true,
            ssh_passphrase: true,
            ..Default::default()
        };
        let (_, edits) = form.to_config_and_edits(&cfg, &cleared).unwrap();
        assert_eq!(edits.password, SecretEdit::Clear);
        assert_eq!(edits.ssh_passphrase, SecretEdit::Clear);
        assert_eq!(edits.sqlcipher_key, SecretEdit::Keep);
    }

    #[test]
    fn typed_value_wins_over_clear_and_key_file_is_set() {
        let cfg = full_cfg();
        let dir = tempfile::tempdir().unwrap();
        let key = dir.path().join("k.pem");
        std::fs::write(&key, "PEM").unwrap();
        let mut form = ConnectionForm::from_config(&cfg);
        form.password = "pw".into();
        form.tls_client_key_path = key.display().to_string();
        let cleared = StoredSecrets {
            password: true,
            ..Default::default()
        };
        let (_, edits) = form.to_config_and_edits(&cfg, &cleared).unwrap();
        assert_eq!(edits.password, SecretEdit::Set("pw".into()));
        assert_eq!(edits.tls_client_key_pem, SecretEdit::Set("PEM".into()));
    }

    #[test]
    fn tls_ca_only_round_trips() {
        let mut cfg = full_cfg();
        cfg.tls.client_cert_path = None;
        let form = ConnectionForm::from_config(&cfg);
        let (back, _) = form
            .to_config_and_edits(&cfg, &StoredSecrets::default())
            .unwrap();
        assert_eq!(back, cfg);
    }

    #[test]
    fn newly_enabled_tls_cert_without_key_fails() {
        let mut cfg = full_cfg();
        cfg.tls = TlsConfig::default();
        let mut form = ConnectionForm::from_config(&cfg);
        form.tls_enabled = true;
        form.tls_client_cert_path = "/certs/client.pem".into();
        let errs = form
            .to_config_and_edits(&cfg, &StoredSecrets::default())
            .unwrap_err();
        assert_eq!(errs[0].field, manta_app::form::Field::TlsClientKey);
    }

    #[test]
    fn org_fields_round_trip_for_server_and_sqlite() {
        let mut server = ConnectionForm::new(EngineKind::Postgres);
        server.name = "Billing".into();
        server.host = "127.0.0.1".into();
        server.group = "  Payments  ".into();
        server.tags = "core, billing, CORE".into();
        server.favorite = true;
        let (cfg, _) = server.to_config_and_secrets().unwrap();
        assert_eq!(cfg.group.as_deref(), Some("Payments"));
        assert_eq!(cfg.tags, vec!["core".to_string(), "billing".to_string()]);
        assert!(cfg.favorite);
        let back_form = ConnectionForm::from_config(&cfg);
        assert_eq!(back_form.group, "Payments");
        assert_eq!(back_form.tags, "core, billing");
        assert!(back_form.favorite);

        let mut sqlite = ConnectionForm::new(EngineKind::Sqlite);
        sqlite.name = "Local App".into();
        sqlite.file_path = "/tmp/app.db".into();
        sqlite.group = "Local".into();
        sqlite.tags = "dev, scratch".into();
        sqlite.favorite = true;
        let (sq_cfg, _) = sqlite.to_config_and_secrets().unwrap();
        assert_eq!(sq_cfg.group.as_deref(), Some("Local"));
        assert_eq!(sq_cfg.tags, vec!["dev".to_string(), "scratch".to_string()]);
        assert!(sq_cfg.favorite);
    }
}

#[test]
fn form_round_trips_agent_query_timeout() {
    let mut sqlite = ConnectionForm::new(EngineKind::Sqlite);
    sqlite.name = "local".into();
    sqlite.file_path = "/tmp/app.db".into();
    let (cfg, _) = sqlite.to_config_and_secrets().expect("valid form");
    assert_eq!(cfg.agent_query_timeout_secs, 30);

    let mut saved = cfg.clone();
    saved.agent_query_timeout_secs = 45;
    let mut form = ConnectionForm::from_config(&saved);
    assert_eq!(form.agent_query_timeout, "45");
    let (cfg, _) = form.to_config_and_secrets().expect("valid form");
    assert_eq!(cfg.agent_query_timeout_secs, 45);

    form.agent_query_timeout = " 0 ".into();
    let (cfg, _) = form.to_config_and_secrets().expect("valid form");
    assert_eq!(cfg.agent_query_timeout_secs, 0);
}

#[test]
fn form_rejects_bad_agent_query_timeout() {
    let mut form = ConnectionForm::new(EngineKind::Sqlite);
    form.name = "local".into();
    form.file_path = "/tmp/app.db".into();
    for bad in ["-1", "abc", "1.5", "", "99999999999"] {
        form.agent_query_timeout = bad.into();
        assert_eq!(
            form.validate(),
            vec![manta_app::form::FieldError {
                field: Field::AgentQueryTimeout,
                message: "Agent query timeout must be a whole number of seconds (0 = no limit)"
                    .into(),
            }],
            "input {bad:?}"
        );
        assert!(form.to_config_and_secrets().is_err());
    }
}

#[test]
fn form_ssh_agent_and_jump_host_validation_and_roundtrip() {
    let mut pg = ConnectionForm::new(EngineKind::Postgres);
    pg.name = "prod".into();
    pg.host = "db.internal".into();
    pg.tunnel_mode = TunnelMode::Ssh;
    pg.ssh_host = "target-ssh".into();
    pg.ssh_username = "ops".into();
    pg.ssh_auth = SshAuth::Agent;
    pg.ssh_password = "ignored".into();
    pg.ssh_passphrase = "ignored".into();
    // Agent auth does not require a key path or secrets.
    assert!(pg.validate().is_empty());

    // Jump host enabled requires jump host/port/user (and key path for key auth).
    pg.jump_enabled = true;
    pg.jump_port.clear();
    pg.jump_auth = SshAuth::PrivateKey;
    assert_eq!(
        fields(&pg),
        vec![
            Field::JumpHost,
            Field::JumpPort,
            Field::JumpUsername,
            Field::JumpKeyPath
        ]
    );

    pg.jump_host = "bastion.corp".into();
    pg.jump_port = "2222".into();
    pg.jump_username = "jumpuser".into();
    pg.jump_key_path = "~/.ssh/jump_key".into();
    pg.jump_passphrase = "jump-pp".into();
    pg.jump_password = "ignored-jump-pw".into();

    let (cfg, secrets) = pg.to_config_and_secrets().expect("valid jump config");
    assert_eq!(secrets.ssh_password, None);
    assert_eq!(secrets.ssh_passphrase, None);
    assert_eq!(secrets.jump_ssh_password, None);
    assert_eq!(secrets.jump_ssh_passphrase.as_deref(), Some("jump-pp"));

    let ssh = cfg.ssh.as_ref().expect("ssh");
    assert!(ssh.use_agent);
    assert_eq!(ssh.private_key_path, None);
    let jump = ssh.jump_host.as_ref().expect("jump");
    assert_eq!((jump.host.as_str(), jump.port), ("bastion.corp", 2222));
    assert_eq!(jump.username, "jumpuser");
    assert!(!jump.use_agent);
    assert!(jump.private_key_path.as_ref().unwrap().ends_with(".ssh/jump_key"));

    let back = ConnectionForm::from_config(&cfg);
    assert_eq!(back.tunnel_mode, TunnelMode::Ssh);
    assert_eq!(back.ssh_auth, SshAuth::Agent);
    assert!(back.jump_enabled);
    assert_eq!(back.jump_auth, SshAuth::PrivateKey);
    assert_eq!(back.jump_host, "bastion.corp");
    assert_eq!(back.jump_port, "2222");
    assert_eq!(back.jump_username, "jumpuser");

    let (roundtrip, _) = back
        .to_config_and_edits(&cfg, &manta_app::form::StoredSecrets::default())
        .expect("roundtrip");
    assert_eq!(roundtrip, cfg);
}

#[test]
fn form_custom_tunnel_command_validation_and_roundtrip() {
    let mut pg = ConnectionForm::new(EngineKind::Postgres);
    pg.name = "k8s-pg".into();
    pg.host = "postgres.svc".into();
    pg.tunnel_mode = TunnelMode::Command;
    assert_eq!(fields(&pg), vec![Field::TunnelCommand]);

    // Without fixed local port, command must reference {local_port} or MANTA_LOCAL_PORT.
    pg.tunnel_command = "kubectl port-forward svc/postgres 5432:5432".into();
    assert_eq!(fields(&pg), vec![Field::TunnelCommand]);

    // Adding a fixed local port makes it valid.
    pg.tunnel_local_port = "0".into();
    assert_eq!(fields(&pg), vec![Field::TunnelLocalPort]);
    pg.tunnel_local_port = "15432".into();
    pg.tunnel_ready_timeout = "0".into();
    assert_eq!(fields(&pg), vec![Field::TunnelReadyTimeout]);
    pg.tunnel_ready_timeout = "20".into();
    assert!(pg.validate().is_empty());

    let (cfg, _) = pg.to_config_and_secrets().expect("valid fixed port");
    assert_eq!(cfg.ssh, None);
    let cmd = cfg.tunnel_command.as_ref().expect("tunnel_command");
    assert_eq!(cmd.local_port, Some(15432));
    assert_eq!(cmd.ready_timeout_secs, 20);

    // Ephemeral port works with {local_port}.
    pg.tunnel_local_port.clear();
    pg.tunnel_command = "kubectl port-forward svc/postgres {local_port}:5432".into();
    let (cfg, _) = pg.to_config_and_secrets().expect("valid ephemeral port");
    let back = ConnectionForm::from_config(&cfg);
    assert_eq!(back.tunnel_mode, TunnelMode::Command);
    assert_eq!(back.tunnel_local_port, "");
    assert_eq!(back.tunnel_ready_timeout, "20");
    let (roundtrip, _) = back
        .to_config_and_edits(&cfg, &manta_app::form::StoredSecrets::default())
        .expect("roundtrip");
    assert_eq!(roundtrip, cfg);
}

#[test]
fn sqlite_form_keeps_ssh_tunnel() {
    let mut sqlite = ConnectionForm::new(EngineKind::Sqlite);
    sqlite.name = "remote".into();
    sqlite.file_path = "/srv/app.db".into();
    sqlite.tunnel_mode = TunnelMode::Ssh;
    sqlite.ssh_host = "bastion".into();
    sqlite.ssh_username = "deploy".into();
    sqlite.ssh_password = "ssh-pw".into();
    let (cfg, secrets) = sqlite.to_config_and_secrets().expect("valid form");
    let ssh = cfg.ssh.as_ref().expect("ssh kept");
    assert_eq!((ssh.host.as_str(), ssh.username.as_str()), ("bastion", "deploy"));
    assert_eq!(secrets.ssh_password.as_deref(), Some("ssh-pw"));
    assert_eq!(ConnectionForm::from_config(&cfg).ssh_host, "bastion");

    sqlite.ssh_host.clear();
    assert!(sqlite.validate().iter().any(|e| e.field == Field::SshHost));
}
