use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use manta_app::agent::{
    AgentLaunchRequest, launch_agent, manta_cli_present, note_reported_session,
};
use manta_app::state::{TabKind, WorktreeState};
use manta_app::ui::prefs::AiAgentPrefs;
use manta_bridge::{BridgeConfig, BridgeHandle, BridgeServer};
use manta_core::agent::{
    AgentId, AgentPermissionMode, AgentRegistry, BuiltInAgent, BuiltInAgentOverride,
    CustomAgentProfile,
};
use manta_core::agent_account::ManagedAccount;
use manta_core::agent_resume::{AgentSessionRecord, ProviderSession, SessionStart};
use manta_core::approval::{ApprovalEvent, ApprovalManager, ApprovalRequest, ApprovalState};
use manta_core::classifier::StatementKind;
use manta_core::connection::{AccessMode, ConnectionConfig, EngineKind, EnvTag, WorktreeKey};
use manta_core::driver::DriverRegistry;
use manta_core::ipc::{BridgeMethod, BridgeRequest, BridgeResponse};
use manta_drivers::manager::ConnectionManager;
use manta_drivers::store::{ConnectionStore, InMemorySecretStore};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::broadcast::Receiver;

struct Harness {
    dir: tempfile::TempDir,
    bridge: BridgeHandle,
    approvals: ApprovalManager,
}

async fn harness() -> Harness {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(ConnectionStore::new(
        dir.path().join("connections.json"),
        Arc::new(InMemorySecretStore::default()),
    ));
    let manager = Arc::new(ConnectionManager::new(DriverRegistry::new(), store));
    let approvals = ApprovalManager::new(Duration::from_secs(60));
    let (bridge, _events) = BridgeServer::start(
        BridgeConfig::new(dir.path().join("bridge.sock")),
        manager,
        approvals.clone(),
    )
    .await
    .unwrap();
    Harness {
        dir,
        bridge,
        approvals,
    }
}

/// One `manta` CLI request over the bridge socket.
async fn call(socket: &Path, token: &str, method: BridgeMethod) -> BridgeResponse {
    let stream = manta_bridge::connect(socket).await.unwrap();
    let (r, mut w) = tokio::io::split(stream);
    let request = BridgeRequest {
        id: "1".into(),
        token: token.into(),
        client_name: None,
        method,
    };
    let mut line = serde_json::to_string(&request).unwrap();
    line.push('\n');
    w.write_all(line.as_bytes()).await.unwrap();
    let mut reply = String::new();
    tokio::time::timeout(
        Duration::from_secs(10),
        BufReader::new(r).read_line(&mut reply),
    )
    .await
    .expect("bridge reply timed out")
    .unwrap();
    serde_json::from_str(&reply).unwrap()
}

/// The last state published for approval `id` (closed sessions are forgotten right after
/// their pending approvals are cancelled, so the event stream is where `Cancelled` shows).
fn last_state(events: &mut Receiver<ApprovalEvent>, id: &str) -> Option<ApprovalState> {
    let mut last = None;
    while let Ok(ApprovalEvent::Changed(record)) = events.try_recv() {
        if record.request.id == id {
            last = Some(record.state);
        }
    }
    last
}

fn sqlite_connection() -> ConnectionConfig {
    let mut conn = ConnectionConfig::new("Local shop", EngineKind::Sqlite, EnvTag::Staging);
    conn.file_path = Some("/very/secret/shop.db".into());
    conn.secret_ref = Some("keyring-ref".into());
    conn.access_mode = AccessMode::ApprovalRequired;
    conn
}

fn request(h: &Harness, conn: &ConnectionConfig) -> AgentLaunchRequest {
    let mut req = AgentLaunchRequest::new(
        AgentId::AdHocCustom,
        conn.clone(),
        "main",
        h.dir.path().join("data"),
        h.dir.path().join("bin"),
    );
    req.custom_command = Some(vec!["sh".into(), "-l".into()]);
    req
}

#[tokio::test]
async fn launch_issues_scoped_token_and_close_revokes() {
    let h = harness().await;
    let registry = AgentRegistry::new();
    let conn = sqlite_connection();
    let req = request(&h, &conn);

    let launched = launch_agent(&h.bridge, &registry, &req).await.unwrap();
    let spec = launched.spec;
    let token = launched.token;

    assert_eq!(token.len(), 64);
    assert!(token.chars().all(|c| c.is_ascii_hexdigit()));
    assert_eq!(
        Path::new(&spec.program)
            .file_stem()
            .and_then(|s| s.to_str()),
        Some("sh"),
        "program: {}",
        spec.program
    );
    assert_eq!(spec.args, vec!["-l".to_string()]);
    assert!(launched.session_dir.join("MANTA_SKILL.md").is_file());
    // No repo bound: the stable per-worktree scratch directory.
    assert!(!req.uses_repo());
    assert_eq!(
        spec.cwd,
        h.dir
            .path()
            .join("data")
            .join("workspaces")
            .join(&conn.id)
            .join("main")
    );
    let var = |name: &str| {
        spec.env
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.clone())
    };
    assert_eq!(
        var("MANTA_SOCKET").as_deref(),
        h.bridge.socket_path().to_str()
    );
    assert_eq!(var("MANTA_TOKEN"), Some(token.clone()));
    assert_eq!(var("MANTA_CONNECTION"), Some(conn.id.clone()));
    assert_eq!(var("MANTA_DATABASE").as_deref(), Some("main"));
    assert_eq!(var("MANTA_ENGINE").as_deref(), Some("Sqlite"));
    assert_eq!(var("MANTA_MODE").as_deref(), Some("ApprovalRequired"));
    for (key, value) in &spec.env {
        assert!(
            !value.contains("secret"),
            "{key} leaks connection secrets or the DB file path"
        );
    }

    // The token is scoped to exactly this worktree.
    let status = call(h.bridge.socket_path(), &token, BridgeMethod::Status).await;
    assert!(status.ok, "status failed: {status:?}");
    let data = status.data.unwrap();
    assert_eq!(data["connection_name"], "Local shop");
    assert_eq!(data["database"], "main");
    assert_eq!(data["engine"], "Sqlite");
    assert_eq!(data["access_mode"], "ApprovalRequired");
    assert_eq!(data["env_tag"], "Staging");

    // The tab carries the session; a pending approval belongs to it.
    let mut wt = WorktreeState::default();
    let tab = wt.open_tab(TabKind::Agent {
        agent_session_id: req.agent_session_id.clone(),
    });
    let approval = h
        .approvals
        .submit(ApprovalRequest::new(
            WorktreeKey::new(conn.id.clone(), "main"),
            req.agent_session_id.clone(),
            EngineKind::Sqlite,
            "Custom",
            "DELETE FROM orders",
            StatementKind::Write,
            "cleanup",
        ))
        .await;

    // Closing the tab hands back the session, whose token the app then revokes.
    let mut events = h.approvals.subscribe();
    assert_eq!(wt.close_tab(tab), Some(req.agent_session_id.clone()));
    h.bridge.revoke_token(&token).await;

    assert_eq!(
        last_state(&mut events, &approval),
        Some(ApprovalState::Cancelled)
    );
    assert!(h.approvals.all_pending().await.is_empty());
    let after = call(h.bridge.socket_path(), &token, BridgeMethod::Status).await;
    assert!(!after.ok, "revoked token still accepted");
    assert_eq!(after.error.unwrap().code, "auth");
}

#[tokio::test]
async fn every_launch_gets_its_own_session_and_token() {
    let h = harness().await;
    let registry = AgentRegistry::new();
    let conn = sqlite_connection();
    let first = request(&h, &conn);
    let second = request(&h, &conn);
    assert_ne!(first.agent_session_id, second.agent_session_id);

    let token_a = launch_agent(&h.bridge, &registry, &first).await.unwrap().token;
    let token_b = launch_agent(&h.bridge, &registry, &second).await.unwrap().token;
    assert_ne!(token_a, token_b);

    // Revoking one agent's token leaves the other agent working.
    h.bridge.revoke_token(&token_a).await;
    let status = call(h.bridge.socket_path(), &token_b, BridgeMethod::Status).await;
    assert!(status.ok, "second agent lost access: {status:?}");
}

#[tokio::test]
async fn repo_bound_agent_runs_in_repo_without_touching_it() {
    let h = harness().await;
    let repo = h.dir.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    std::fs::write(repo.join("README.md"), "hi").unwrap();
    let mut conn = sqlite_connection();
    conn.project_repo_path = Some(repo.clone());
    let req = request(&h, &conn);
    assert!(req.uses_repo());

    let spec = launch_agent(&h.bridge, &AgentRegistry::new(), &req)
        .await
        .unwrap()
        .spec;

    assert_eq!(spec.cwd, repo);
    let entries: Vec<_> = std::fs::read_dir(&repo)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(entries, vec![std::ffi::OsString::from("README.md")]);
}

#[tokio::test]
async fn failed_build_revokes_the_issued_token() {
    let h = harness().await;
    let mut req = request(&h, &sqlite_connection());
    req.custom_command = Some(vec![]);
    let approval_session = req.agent_session_id.clone();
    let pending = h
        .approvals
        .submit(ApprovalRequest::new(
            WorktreeKey::new(req.connection.id.clone(), "main"),
            approval_session,
            EngineKind::Sqlite,
            "Custom",
            "DELETE FROM orders",
            StatementKind::Write,
            "cleanup",
        ))
        .await;

    let mut events = h.approvals.subscribe();

    assert!(
        launch_agent(&h.bridge, &AgentRegistry::new(), &req)
            .await
            .is_err()
    );
    // The token issued for the failed launch was revoked, which closes its session.
    assert_eq!(
        last_state(&mut events, &pending),
        Some(ApprovalState::Cancelled)
    );
}

#[test]
fn manta_cli_presence_is_checked_in_the_given_dir() {
    let dir = tempfile::tempdir().unwrap();
    assert!(!manta_cli_present(dir.path()));
    std::fs::write(
        dir.path()
            .join(format!("manta{}", std::env::consts::EXE_SUFFIX)),
        "",
    )
    .unwrap();
    assert!(manta_cli_present(dir.path()));
}

#[test]
fn same_kind_agents_are_numbered_per_worktree() {
    use manta_app::agent::numbered_agent_labels;
    assert_eq!(
        numbered_agent_labels(&[
            "Claude Code",
            "Codex",
            "Claude Code",
            "Claude Code",
            "Codex"
        ]),
        vec![
            "Claude Code",
            "Codex",
            "Claude Code 2",
            "Claude Code 3",
            "Codex 2"
        ]
    );
    assert_eq!(numbered_agent_labels(&["Codex"]), vec!["Codex"]);
    assert!(numbered_agent_labels(&[]).is_empty());
}

#[tokio::test]
async fn session_bundle_cleaned_up_on_close() {
    let h = harness().await;
    let req = request(&h, &sqlite_connection());
    let launched = launch_agent(&h.bridge, &AgentRegistry::new(), &req)
        .await
        .unwrap();
    assert!(launched.session_dir.join("MANTA_SKILL.md").is_file());
    manta_core::agent::SessionBundle::cleanup_dir(&launched.session_dir);
    assert!(!launched.session_dir.exists());
}

#[test]
fn binary_cache_filters_disabled_and_orders_default_first() {
    use manta_app::agent::AgentBinaryCache;
    use manta_app::ui::prefs::AiAgentPrefs;
    use manta_core::agent::{BuiltInAgent, BuiltInAgentOverride, CustomAgentProfile};
    use manta_core::agent_detect::AgentSearchEnv;
    use std::collections::HashMap;

    let mut detected = HashMap::new();
    detected.insert(BuiltInAgent::ClaudeCode, Some("/bin/claude".into()));
    detected.insert(BuiltInAgent::Codex, Some("/bin/codex".into()));
    detected.insert(BuiltInAgent::GeminiCli, Some("/bin/gemini".into()));
    let cache = AgentBinaryCache {
        search_env: AgentSearchEnv { dirs: vec![] },
        detected,
    };

    let mut prefs = AiAgentPrefs {
        default_agent: Some(AgentId::BuiltIn(BuiltInAgent::GeminiCli)),
        ..Default::default()
    };
    prefs.builtin_overrides.insert(
        BuiltInAgent::Codex,
        BuiltInAgentOverride {
            enabled: false,
            binary_path: None,
            extra_args: String::new(),
            permission_mode: None,
        },
    );
    prefs.custom_profiles.push(CustomAgentProfile {
        id: "p1".into(),
        name: "My Custom".into(),
        command: "my-cli".into(),
        enabled: true,
    });

    let items = cache.plus_agent_items(&prefs);
    assert_eq!(items[0].id, AgentId::BuiltIn(BuiltInAgent::GeminiCli));
    assert!(items[0].is_default);
    assert!(
        !items
            .iter()
            .any(|i| i.id == AgentId::BuiltIn(BuiltInAgent::Codex))
    );
    assert!(
        items
            .iter()
            .any(|i| i.id == AgentId::CustomProfile("p1".into()))
    );
}

#[test]
fn session_record_keeps_what_a_restart_needs() {
    let session = ProviderSession {
        id: "abc".into(),
        transcript_path: None,
    };
    let mut req = AgentLaunchRequest::new(
        AgentId::BuiltIn(BuiltInAgent::ClaudeCode),
        sqlite_connection(),
        "main",
        "/data",
        "/bin",
    );
    req.account_id = Some("work".into());
    req.session = Some(SessionStart::Resume(session.clone()));
    // Only an ad-hoc command is a launch input; a stray one is not recorded.
    req.custom_command = Some(vec!["sh".into()]);
    let rec = req.session_record("/repo".into());
    assert_eq!(rec.agent, AgentId::BuiltIn(BuiltInAgent::ClaudeCode));
    assert_eq!(rec.account.as_deref(), Some("work"));
    assert_eq!(rec.provider_session, Some(session));
    assert_eq!(rec.custom_command, None);
    assert_eq!(rec.cwd, Path::new("/repo"));

    let mut adhoc = AgentLaunchRequest::new(
        AgentId::AdHocCustom,
        sqlite_connection(),
        "main",
        "/data",
        "/bin",
    );
    adhoc.custom_command = Some(vec!["sh".into(), "-l".into()]);
    let rec = adhoc.session_record("/scratch".into());
    assert_eq!(rec.custom_command, Some(vec!["sh".into(), "-l".into()]));
    assert_eq!(rec.provider_session, None);
}

#[test]
fn only_codex_takes_a_reported_session_id() {
    let mut codex = AgentLaunchRequest::new(
        AgentId::BuiltIn(BuiltInAgent::Codex),
        sqlite_connection(),
        "main",
        "/data",
        "/bin",
    )
    .session_record("/w".into());
    note_reported_session(&mut codex, None);
    assert_eq!(codex.provider_session, None);
    // Only a UUID: anything else could reach `codex resume` as a flag.
    note_reported_session(
        &mut codex,
        Some("--dangerously-bypass-approvals-and-sandbox".into()),
    );
    assert_eq!(codex.provider_session, None);
    let thread = "0199a213-81c0-7800-8aa1-bbab2a035a53";
    note_reported_session(&mut codex, Some(thread.into()));
    assert_eq!(
        codex.provider_session,
        Some(ProviderSession {
            id: thread.into(),
            transcript_path: None,
        })
    );

    let mut agy = AgentLaunchRequest::new(
        AgentId::BuiltIn(BuiltInAgent::Antigravity),
        sqlite_connection(),
        "main",
        "/data",
        "/bin",
    )
    .session_record("/w".into());
    note_reported_session(&mut agy, Some("--dangerously-skip-permissions".into()));
    assert_eq!(agy.provider_session, None);
    note_reported_session(&mut agy, Some(thread.into()));
    assert_eq!(
        agy.provider_session,
        Some(ProviderSession {
            id: thread.into(),
            transcript_path: None,
        })
    );

    let mut claude = AgentLaunchRequest::new(
        AgentId::BuiltIn(BuiltInAgent::ClaudeCode),
        sqlite_connection(),
        "main",
        "/data",
        "/bin",
    )
    .session_record("/w".into());
    note_reported_session(&mut claude, Some(thread.into()));
    assert_eq!(claude.provider_session, None);
}

#[test]
fn resume_picks_account_session_and_note_from_record() {
    let t = tempfile::tempdir().unwrap();
    let (data, home) = (t.path().join("data"), t.path().join("home"));
    let transcript = |config: &Path, id: &str| {
        let dir = config.join("projects").join("-repo");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(format!("{id}.jsonl")), "").unwrap();
    };
    transcript(&home.join(".claude"), "c1");
    transcript(
        &data.join("accounts").join("claude-code").join("work"),
        "w1",
    );
    let mut prefs = AiAgentPrefs::default();
    prefs.add_managed_account(ManagedAccount {
        id: "work".into(),
        provider: BuiltInAgent::ClaudeCode,
        label: "Work".into(),
        created_at_ms: 0,
    });
    prefs.custom_profiles.push(CustomAgentProfile {
        id: "p1".into(),
        name: "Helper".into(),
        command: "helper".into(),
        enabled: true,
    });
    let ps = |id: &str| ProviderSession {
        id: id.into(),
        transcript_path: None,
    };
    let rec = |agent: BuiltInAgent, account: &str, id: Option<&str>| AgentSessionRecord {
        agent: AgentId::BuiltIn(agent),
        custom_command: None,
        account: Some(account.into()),
        provider_session: id.map(ps),
        cwd: t.path().into(),
    };
    let resume = |r: &AgentSessionRecord, home: Option<&Path>| {
        let mut req =
            AgentLaunchRequest::new(r.agent.clone(), sqlite_connection(), "main", &data, "/bin");
        let note = req.resume(r, &prefs, home, None);
        (req, note)
    };
    let not_resumed = |name: &str| {
        Some(format!(
            "Previous {name} conversation could not be resumed; started a new one."
        ))
    };

    // A transcript on disk resumes; none starts fresh with the same id, without a note.
    let (req, note) = resume(
        &rec(BuiltInAgent::ClaudeCode, "system", Some("c1")),
        Some(&home),
    );
    assert_eq!(req.session, Some(SessionStart::Resume(ps("c1"))));
    assert_eq!((req.account_id.as_deref(), note), (Some("system"), None));
    assert_eq!(req.cwd.as_deref(), Some(t.path()));
    let (req, note) = resume(
        &rec(BuiltInAgent::ClaudeCode, "system", Some("c2")),
        Some(&home),
    );
    assert_eq!(
        (req.session, note),
        (Some(SessionStart::Fresh(ps("c2"))), None)
    );
    let (req, _) = resume(&rec(BuiltInAgent::ClaudeCode, "system", Some("c1")), None);
    assert_eq!(req.session, Some(SessionStart::Fresh(ps("c1"))));

    // The system account honours a CLAUDE_CONFIG_DIR inherited by the app.
    let inherited = t.path().join("inherited");
    transcript(&inherited, "i1");
    let resume_inherited = |id: &str| {
        let r = rec(BuiltInAgent::ClaudeCode, "system", Some(id));
        let mut req =
            AgentLaunchRequest::new(r.agent.clone(), sqlite_connection(), "main", &data, "/bin");
        req.resume(&r, &prefs, Some(&home), Some(&inherited));
        req.session
    };
    assert_eq!(resume_inherited("i1"), Some(SessionStart::Resume(ps("i1"))));
    assert_eq!(resume_inherited("c1"), Some(SessionStart::Fresh(ps("c1"))));

    // A managed account looks in its own config dir.
    let (req, note) = resume(
        &rec(BuiltInAgent::ClaudeCode, "work", Some("w1")),
        Some(&home),
    );
    assert_eq!(req.session, Some(SessionStart::Resume(ps("w1"))));
    assert_eq!((req.account_id.as_deref(), note), (Some("work"), None));
    assert!(
        req.account_env
            .iter()
            .any(|(k, _)| k == "CLAUDE_CONFIG_DIR")
    );

    // A removed account falls back to the active one, with a new session.
    let (req, note) = resume(
        &rec(BuiltInAgent::ClaudeCode, "removed", Some("c1")),
        Some(&home),
    );
    assert_eq!(req.account_id.as_deref(), Some("system"));
    assert_eq!(note, not_resumed("Claude Code"));
    match req.session {
        Some(SessionStart::Fresh(s)) => assert_ne!(s.id, "c1"),
        other => panic!("expected a fresh session, got {other:?}"),
    }

    // Codex resumes a reported thread; without one it starts fresh and says so.
    let (req, note) = resume(&rec(BuiltInAgent::Codex, "system", Some("x")), Some(&home));
    assert_eq!(
        (req.session, note),
        (Some(SessionStart::Resume(ps("x"))), None)
    );
    let (req, note) = resume(&rec(BuiltInAgent::Codex, "system", None), Some(&home));
    assert_eq!((req.session, note), (None, not_resumed("Codex")));

    // Antigravity resumes a reported conversation when its .db exists; a deleted one falls back.
    let agy_dir = home
        .join(".gemini")
        .join("antigravity-cli")
        .join("conversations");
    std::fs::create_dir_all(&agy_dir).unwrap();
    let agy_id = "79ef2f3e-5af5-47a2-bd4e-8571cdb7bbd0";
    std::fs::write(agy_dir.join(format!("{agy_id}.db")), "").unwrap();
    let (req, note) = resume(
        &rec(BuiltInAgent::Antigravity, "system", Some(agy_id)),
        Some(&home),
    );
    assert_eq!(
        (req.session, note),
        (Some(SessionStart::Resume(ps(agy_id))), None)
    );
    let (req, note) = resume(
        &rec(BuiltInAgent::Antigravity, "system", Some("deleted-id")),
        Some(&home),
    );
    assert_eq!((req.session, note), (None, not_resumed("Antigravity")));
    let (req, note) = resume(&rec(BuiltInAgent::Antigravity, "system", None), Some(&home));
    assert_eq!((req.session, note), (None, not_resumed("Antigravity")));

    // An ad-hoc command comes back from the record; a missing cwd launches where it would today.
    let mut adhoc = rec(BuiltInAgent::ClaudeCode, "system", None);
    adhoc.agent = AgentId::AdHocCustom;
    adhoc.custom_command = Some(vec!["sh".into()]);
    adhoc.cwd = t.path().join("missing");
    let (req, note) = resume(&adhoc, Some(&home));
    assert_eq!(req.custom_command, Some(vec!["sh".to_string()]));
    let fresh = |name: &str| {
        Some(format!(
            "{name} started a new session (custom agents can't resume)."
        ))
    };
    assert_eq!((req.cwd, note), (None, fresh("Custom")));

    // A custom profile comes back from the prefs, also as a new session.
    let mut custom = adhoc.clone();
    custom.agent = AgentId::CustomProfile("p1".into());
    custom.custom_command = None;
    let (req, note) = resume(&custom, Some(&home));
    assert_eq!(
        req.custom_profile.map(|p| p.name).as_deref(),
        Some("Helper")
    );
    assert_eq!(note, fresh("Helper"));
}

#[tokio::test]
async fn launch_and_resume_apply_effective_permission_mode() {
    let h = harness().await;
    let registry = AgentRegistry::new();
    let conn = sqlite_connection();

    let mut req = AgentLaunchRequest::new(
        AgentId::BuiltIn(BuiltInAgent::ClaudeCode),
        conn.clone(),
        "main",
        h.dir.path().join("data"),
        h.dir.path().join("bin"),
    );
    req.permission_mode = AgentPermissionMode::FullAccess;
    let launched = launch_agent(&h.bridge, &registry, &req).await.unwrap();
    assert!(
        launched
            .spec
            .args
            .contains(&"--dangerously-skip-permissions".to_string())
    );

    let mut prefs = AiAgentPrefs {
        permission_mode: AgentPermissionMode::FullAccess,
        ..Default::default()
    };
    prefs.builtin_overrides.insert(
        BuiltInAgent::ClaudeCode,
        BuiltInAgentOverride {
            permission_mode: Some(AgentPermissionMode::ApproveForMe),
            ..Default::default()
        },
    );
    let rec = AgentSessionRecord {
        agent: AgentId::BuiltIn(BuiltInAgent::ClaudeCode),
        custom_command: None,
        account: None,
        provider_session: None,
        cwd: h.dir.path().to_path_buf(),
    };
    let mut resumed = AgentLaunchRequest::new(
        AgentId::BuiltIn(BuiltInAgent::ClaudeCode),
        conn,
        "main",
        h.dir.path().join("data"),
        h.dir.path().join("bin"),
    );
    resumed.resume(&rec, &prefs, None, None);
    assert_eq!(resumed.permission_mode, AgentPermissionMode::ApproveForMe);
    let launched_resumed = launch_agent(&h.bridge, &registry, &resumed).await.unwrap();
    assert!(
        launched_resumed
            .spec
            .args
            .windows(2)
            .any(|w| w == ["--permission-mode", "acceptEdits"])
    );
}
