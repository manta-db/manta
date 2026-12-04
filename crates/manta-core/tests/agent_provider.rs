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

fn ctx(repo: Option<PathBuf>, data_dir: PathBuf) -> AgentLaunchContext {
    AgentLaunchContext {
        worktree: WorktreeKey::new("conn-1", "appdb"),
        engine: EngineKind::Postgres,
        access_mode: AccessMode::ApprovalRequired,
        socket_path: PathBuf::from("/tmp/manta.sock"),
        token: "tok123".into(),
        agent_session_id: "sess-1".into(),
        project_repo_path: repo,
        data_dir,
        cli_bin_dir: PathBuf::from("/opt/manta/bin"),
        custom_command: None,
    }
}

#[test]
fn repo_bound_launch_never_touches_repo() {
    let repo = tempfile::tempdir().unwrap();
    std::fs::write(repo.path().join("CLAUDE.md"), b"# claude\n").unwrap();
    std::fs::write(repo.path().join("AGENTS.md"), b"# agents\n").unwrap();
    let data = tempfile::tempdir().unwrap();
    let c = ctx(Some(repo.path().to_path_buf()), data.path().to_path_buf());

    let before = snapshot(repo.path());
    let claude = ClaudeCodeProvider.build_launch(&c).unwrap();
    let codex = CodexProvider.build_launch(&c).unwrap();
    assert_eq!(before, snapshot(repo.path()));

    for spec in [&claude, &codex] {
        assert_eq!(spec.cwd, repo.path());
        let mut keys: Vec<&str> = spec.env.iter().map(|(k, _)| k.as_str()).collect();
        keys.sort();
        assert_eq!(
            keys,
            [
                "MANTA_CONNECTION",
                "MANTA_DATABASE",
                "MANTA_ENGINE",
                "MANTA_MODE",
                "MANTA_SOCKET",
                "MANTA_TOKEN",
                "PATH"
            ]
        );
        let path = &spec.env.iter().find(|(k, _)| k == "PATH").unwrap().1;
        assert_eq!(
            std::env::split_paths(path).next(),
            Some(PathBuf::from("/opt/manta/bin")),
            "{path}"
        );
        assert!(spec.env.iter().all(|(_, v)| !v.contains(PASSWORD)));
    }

    assert_eq!(claude.program, "claude");
    let i = claude
        .args
        .iter()
        .position(|a| a == "--append-system-prompt")
        .unwrap();
    assert_eq!(claude.args[i + 1], MANTA_SKILL_MD);

    assert_eq!(codex.program, "codex");
    let i = codex.args.iter().position(|a| a == "-c").unwrap();
    let arg = &codex.args[i + 1];
    assert!(arg.starts_with("developer_instructions=\""));
    assert!(arg.contains("manta wait"));
    assert!(!arg.contains('\n'), "newlines must be escaped");
}

#[test]
fn unbound_launch_uses_stable_scratch_dir() {
    let data = tempfile::tempdir().unwrap();
    let c = ctx(None, data.path().to_path_buf());
    let expected = data.path().join("workspaces").join("conn-1").join("appdb");
    assert!(!expected.exists());
    let a = ClaudeCodeProvider.build_launch(&c).unwrap();
    assert_eq!(a.cwd, expected);
    assert!(expected.is_dir());
    let b = CodexProvider.build_launch(&c).unwrap();
    assert_eq!(b.cwd, expected);
}

#[test]
fn custom_provider_requires_command() {
    let data = tempfile::tempdir().unwrap();
    let mut c = ctx(None, data.path().to_path_buf());
    assert!(CustomCliProvider.build_launch(&c).is_err());
    c.custom_command = Some(vec![]);
    assert!(CustomCliProvider.build_launch(&c).is_err());
    c.custom_command = Some(vec!["my-agent".into(), "--flag".into()]);
    let spec = CustomCliProvider.build_launch(&c).unwrap();
    assert_eq!(spec.program, "my-agent");
    assert_eq!(spec.args, ["--flag"]);
}

#[test]
fn registry_looks_up_by_kind() {
    let reg = AgentRegistry::new();
    for kind in [AgentKind::ClaudeCode, AgentKind::Codex, AgentKind::Custom] {
        assert_eq!(reg.get(kind).unwrap().kind(), kind);
    }
    assert_eq!(reg.all().count(), 3);
}

#[test]
fn skill_mentions_wait_flow() {
    assert!(MANTA_SKILL_MD.contains("manta wait"));
    assert!(MANTA_SKILL_MD.contains("exit code 3"));
    assert!(MANTA_SKILL_MD.contains("do not re-send"));
    assert!(MANTA_SKILL_MD.contains("background command"));
    assert!(MANTA_SKILL_MD.contains("triggers and functions on the affected tables"));
}
