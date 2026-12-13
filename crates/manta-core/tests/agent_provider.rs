use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use manta_core::agent::*;
use manta_core::connection::{AccessMode, EngineKind, WorktreeKey};
use manta_core::skill::MANTA_SKILL_MD;

const PASSWORD: &str = "hunter2-db-password";

fn snapshot(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut out = BTreeMap::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let p = entry.unwrap().path();
        out.insert(p.clone(), std::fs::read(&p).unwrap());
    }
    out
}

fn ctx(repo: Option<PathBuf>, data_dir: PathBuf, cli_bin_dir: PathBuf) -> AgentLaunchContext {
    AgentLaunchContext {
        worktree: WorktreeKey::new("conn-1", "appdb"),
        engine: EngineKind::Postgres,
        access_mode: AccessMode::ApprovalRequired,
        socket_path: PathBuf::from("/tmp/manta.sock"),
        token: "tok123".into(),
        agent_session_id: "sess-1".into(),
        project_repo_path: repo,
        data_dir,
        cli_bin_dir,
        custom_command: None,
        binary_override: None,
        extra_args: None,
        permission_mode: AgentPermissionMode::AgentDefault,
        session: None,
        search_env: None,
        account_env: Vec::new(),
        account_id: None,
        cwd: None,
    }
}

fn make_fake_cli(dir: &Path) {
    let cli = dir.join(format!("manta{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(&cli, b"#!/bin/sh\n").unwrap();
}

#[test]
fn all_ten_builtin_providers_build_launch_without_touching_repo() {
    let repo = tempfile::tempdir().unwrap();
    std::fs::write(repo.path().join("CLAUDE.md"), b"# claude\n").unwrap();
    std::fs::write(repo.path().join("AGENTS.md"), b"# agents\n").unwrap();
    let data = tempfile::tempdir().unwrap();
    let cli_dir = tempfile::tempdir().unwrap();
    make_fake_cli(cli_dir.path());

    let before = snapshot(repo.path());
    let reg = AgentRegistry::new();
    assert_eq!(BuiltInAgent::ALL.len(), 10);

    for agent in BuiltInAgent::ALL {
        let mut c = ctx(
            Some(repo.path().to_path_buf()),
            data.path().to_path_buf(),
            cli_dir.path().to_path_buf(),
        );
        c.agent_session_id = format!("sess-{}", agent.slug());
        let (spec, bundle) = reg.build_builtin_launch(agent, &c).unwrap();
        assert_eq!(spec.cwd, repo.path());
        assert!(bundle.skill_file.is_file(), "{agent:?}");
        assert!(bundle.dir.join("AGENTS.md").is_file(), "{agent:?}");
        assert!(bundle.dir.join("CLAUDE.md").is_file(), "{agent:?}");
        assert!(bundle.mcp_config.as_ref().is_some_and(|p| p.is_file()), "{agent:?}");
        assert!(spec.env.iter().any(|(k, _)| k == "MANTA_SKILL_FILE"));
        assert!(spec.env.iter().any(|(k, _)| k == "MANTA_MCP_CONFIG"));
        assert!(spec.env.iter().all(|(_, v)| !v.contains(PASSWORD)));

        match agent {
            BuiltInAgent::ClaudeCode => {
                assert!(spec.args.iter().any(|a| a == "--append-system-prompt-file"));
                assert!(spec.args.iter().any(|a| a == "--mcp-config"));
            }
            BuiltInAgent::Codex => {
                assert!(spec.args.iter().any(|a| a.starts_with("developer_instructions=")));
                assert!(spec.args.iter().any(|a| a.starts_with("mcp_servers.manta.command=")));
            }
            BuiltInAgent::GeminiCli => {
                assert!(spec.env.iter().any(|(k, _)| k == "GEMINI_SYSTEM_MD"));
            }
            BuiltInAgent::OpenCode => {
                assert!(spec.env.iter().any(|(k, _)| k == "OPENCODE_CONFIG_CONTENT"));
            }
            BuiltInAgent::Antigravity => {
                assert!(spec.args.iter().any(|a| a == "--add-dir"));
            }
            BuiltInAgent::Aider => {
                assert!(spec.args.iter().any(|a| a == "--read"));
            }
            BuiltInAgent::Pi => {
                assert!(spec.args.iter().any(|a| a == "--append-system-prompt"));
            }
            BuiltInAgent::CursorAgent | BuiltInAgent::Goose | BuiltInAgent::Devin => {}
        }
    }

    assert_eq!(before, snapshot(repo.path()));
}

#[test]
fn custom_profile_expands_placeholders_with_spaces_in_paths() {
    let base = tempfile::tempdir().unwrap();
    let data = base.path().join("My Data Dir");
    let cli_dir = base.path().join("My Cli Dir");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::create_dir_all(&cli_dir).unwrap();
    make_fake_cli(&cli_dir);

    let mut c = ctx(None, data.clone(), cli_dir);
    c.engine = EngineKind::MongoDb;
    c.worktree = WorktreeKey::new("c1", "shop_db");

    let profile = CustomAgentProfile {
        id: "p1".into(),
        name: "My Agent".into(),
        command: r#""my-agent" --prompt "{{skill_file}}" --mcp "{{mcp_config}}" --db "{{database}}" --engine "{{engine}}""#.into(),
        enabled: true,
    };
    let (spec, bundle) = build_custom_profile_launch(&profile, &c).unwrap();
    assert_eq!(spec.program, "my-agent");
    assert_eq!(spec.args[0], "--prompt");
    assert_eq!(spec.args[1], bundle.skill_file.to_string_lossy());
    assert_eq!(spec.args[2], "--mcp");
    assert_eq!(
        spec.args[3],
        bundle.mcp_config.as_ref().unwrap().to_string_lossy()
    );
    assert_eq!(spec.args[4], "--db");
    assert_eq!(spec.args[5], "shop_db");
    assert_eq!(spec.args[6], "--engine");
    assert_eq!(spec.args[7], "MongoDb");
}

#[test]
fn sweep_stale_removes_leftover_session_dirs() {
    let data = tempfile::tempdir().unwrap();
    let stale = data.path().join("sessions").join("old-sess-1");
    std::fs::create_dir_all(&stale).unwrap();
    std::fs::write(stale.join("MANTA_SKILL.md"), b"stale").unwrap();
    assert!(stale.exists());

    SessionBundle::sweep_stale(data.path());
    assert!(!stale.exists());
}

#[test]
fn skill_mentions_wait_flow() {
    assert!(MANTA_SKILL_MD.contains("manta wait"));
    assert!(MANTA_SKILL_MD.contains("exit code 3"));
    assert!(MANTA_SKILL_MD.contains("do not re-send"));
    assert!(MANTA_SKILL_MD.contains("background command"));
    assert!(MANTA_SKILL_MD.contains("triggers and functions on the affected tables"));
}

#[test]
fn account_env_merges_without_overriding_manta_reserved_vars() {
    let data = tempfile::tempdir().unwrap();
    let cli_dir = tempfile::tempdir().unwrap();
    make_fake_cli(cli_dir.path());
    let mut c = ctx(None, data.path().to_path_buf(), cli_dir.path().to_path_buf());
    c.account_env = vec![
        ("CLAUDE_CONFIG_DIR".into(), "/isolated/work".into()),
        ("MANTA_TOKEN".into(), "hijack".into()),
        ("PATH".into(), "/hijack".into()),
    ];
    let reg = AgentRegistry::new();
    let (spec, _bundle) = reg.build_builtin_launch(BuiltInAgent::ClaudeCode, &c).unwrap();
    assert!(spec
        .env
        .iter()
        .any(|(k, v)| k == "CLAUDE_CONFIG_DIR" && v == "/isolated/work"));
    assert_eq!(
        spec.env.iter().filter(|(k, _)| k == "MANTA_TOKEN").count(),
        1
    );
    assert!(spec
        .env
        .iter()
        .any(|(k, v)| k == "MANTA_TOKEN" && v == "tok123"));
    assert_eq!(spec.env.iter().filter(|(k, _)| k == "PATH").count(), 1);
}
