//! Pure per-provider rules for resuming agent sessions across app restarts.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde::{Deserialize, Serialize};

use crate::agent::{AgentId, BuiltInAgent};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderSession {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transcript_path: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionStart {
    Fresh(ProviderSession),
    Resume(ProviderSession),
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SessionArgs {
    pub leading: Vec<String>,
    pub trailing: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentSessionRecord {
    pub agent: AgentId,
    /// Only set for `AgentId::AdHocCustom`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom_command: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_session: Option<ProviderSession>,
    pub cwd: PathBuf,
}

/// Session Manta can choose up front; `None` when the provider assigns its own id.
pub fn fresh_session(agent: BuiltInAgent, data_dir: &Path) -> Option<ProviderSession> {
    let id = uuid::Uuid::new_v4().to_string();
    match agent {
        BuiltInAgent::ClaudeCode => Some(ProviderSession {
            id,
            transcript_path: None,
        }),
        BuiltInAgent::Pi => {
            let dir = session_files_dir(data_dir);
            let _ = std::fs::create_dir_all(&dir);
            Some(ProviderSession {
                transcript_path: Some(dir.join(format!("{id}.jsonl"))),
                id,
            })
        }
        _ => None,
    }
}

/// Where Manta keeps the session files it picks (see [`fresh_session`]).
pub fn session_files_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("agent-sessions")
}

/// `path` is a session file Manta picked: a `*.jsonl` directly in [`session_files_dir`].
pub fn is_session_file(data_dir: &Path, path: &Path) -> bool {
    path.parent() == Some(session_files_dir(data_dir).as_path())
        && path.extension().is_some_and(|e| e == "jsonl")
}

/// Session files not in `keep` and last modified before `cutoff`.
pub fn stale_session_files(
    data_dir: &Path,
    keep: &HashSet<PathBuf>,
    cutoff: SystemTime,
) -> Vec<PathBuf> {
    let Ok(rd) = std::fs::read_dir(session_files_dir(data_dir)) else {
        return Vec::new();
    };
    rd.flatten()
        .filter(|e| {
            e.metadata()
                .is_ok_and(|m| m.is_file() && m.modified().is_ok_and(|t| t < cutoff))
        })
        .map(|e| e.path())
        .filter(|p| is_session_file(data_dir, p) && !keep.contains(p))
        .collect()
}

/// Empty when the id or the value passed looks like a flag (`-…`): it would be read as one.
pub fn session_args(agent: BuiltInAgent, start: &SessionStart) -> SessionArgs {
    let (SessionStart::Fresh(s) | SessionStart::Resume(s)) = start;
    if s.id.starts_with('-') {
        return SessionArgs::default();
    }
    let trailing = match (agent, start) {
        (BuiltInAgent::ClaudeCode, SessionStart::Fresh(s)) => {
            vec!["--session-id".to_string(), s.id.clone()]
        }
        (BuiltInAgent::ClaudeCode, SessionStart::Resume(s)) => {
            vec!["--resume".to_string(), s.id.clone()]
        }
        (BuiltInAgent::Codex, SessionStart::Resume(s)) => {
            vec!["resume".to_string(), s.id.clone()]
        }
        (BuiltInAgent::Antigravity, SessionStart::Resume(s)) => {
            vec!["--resume".to_string(), s.id.clone()]
        }
        (BuiltInAgent::Pi, SessionStart::Fresh(s) | SessionStart::Resume(s)) => s
            .transcript_path
            .as_ref()
            .map(|p| vec!["--session".to_string(), p.to_string_lossy().into_owned()])
            .unwrap_or_default(),
        _ => Vec::new(),
    };
    if trailing.last().is_some_and(|v| v.starts_with('-')) {
        return SessionArgs::default();
    }
    SessionArgs {
        leading: Vec::new(),
        trailing,
    }
}

/// Extracts the thread id from a Codex `notify` JSON payload; only a UUID is accepted, as
/// it is later passed to `codex resume`.
pub fn codex_thread_id(notify_payload: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(notify_payload).ok()?;
    let id = v.get("thread-id")?.as_str()?;
    uuid::Uuid::parse_str(id).is_ok().then(|| id.to_string())
}

/// Extracts the conversation id from an Antigravity (`agy`) hook JSON payload on stdin;
/// only a UUID is accepted, as it is later passed to `agy --resume`.
pub fn antigravity_conversation_id(hook_payload: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(hook_payload).ok()?;
    let id = v.get("conversationId")?.as_str()?;
    uuid::Uuid::parse_str(id).is_ok().then(|| id.to_string())
}

/// Directory where Antigravity CLI stores saved conversation databases (`<id>.db`).
pub fn antigravity_conversations_dir(home: &Path) -> PathBuf {
    home.join(".gemini")
        .join("antigravity-cli")
        .join("conversations")
}

/// True when `id`'s saved conversation file exists under `<home>/.gemini/antigravity-cli/conversations/`.
pub fn antigravity_conversation_exists(home: &Path, id: &str) -> bool {
    if id.is_empty() || id.contains('/') || id.contains('\\') || id.contains("..") {
        return false;
    }
    antigravity_conversations_dir(home)
        .join(format!("{id}.db"))
        .is_file()
}

/// Claude stores transcripts at `<config_dir>/projects/<slug>/<id>.jsonl`.
pub fn claude_conversation_exists(config_dir: &Path, id: &str) -> bool {
    let Ok(rd) = std::fs::read_dir(config_dir.join("projects")) else {
        return false;
    };
    rd.flatten()
        .any(|e| e.path().join(format!("{id}.jsonl")).is_file())
}

#[cfg(test)]
mod tests {
    use super::*;
    use BuiltInAgent::*;

    fn ps(id: &str) -> ProviderSession {
        ProviderSession {
            id: id.into(),
            transcript_path: None,
        }
    }

    #[test]
    fn fresh_session_claude_is_uuid() {
        let s = fresh_session(ClaudeCode, Path::new("/d")).unwrap();
        assert!(uuid::Uuid::parse_str(&s.id).is_ok());
        assert_eq!(s.transcript_path, None);
    }

    #[test]
    fn fresh_session_pi_picks_path_under_data_dir() {
        let t = tempfile::tempdir().unwrap();
        let d = t.path();
        let s = fresh_session(Pi, d).unwrap();
        assert_eq!(
            s.transcript_path,
            Some(d.join("agent-sessions").join(format!("{}.jsonl", s.id)))
        );
    }

    #[test]
    fn is_session_file_only_matches_jsonl_directly_in_the_dir() {
        let d = Path::new("/d");
        assert!(is_session_file(d, Path::new("/d/agent-sessions/a.jsonl")));
        for p in [
            "/d/agent-sessions/a.json",
            "/d/agent-sessions/x/a.jsonl",
            "/d/agent-sessions/../a.jsonl",
            "/d/a.jsonl",
            "/e/agent-sessions/a.jsonl",
        ] {
            assert!(!is_session_file(d, Path::new(p)), "{p}");
        }
    }

    // Windows opens a directory only with FILE_FLAG_BACKUP_SEMANTICS, and
    // set_modified needs FILE_WRITE_ATTRIBUTES access.
    #[cfg(windows)]
    fn open_dir(path: &Path) -> std::fs::File {
        use std::os::windows::fs::OpenOptionsExt;
        std::fs::OpenOptions::new()
            .access_mode(0x100)
            .custom_flags(0x0200_0000)
            .open(path)
            .unwrap()
    }

    #[cfg(not(windows))]
    fn open_dir(path: &Path) -> std::fs::File {
        std::fs::File::open(path).unwrap()
    }

    #[test]
    fn stale_session_files_skips_kept_new_and_other_files() {
        let t = tempfile::tempdir().unwrap();
        let dir = session_files_dir(t.path());
        std::fs::create_dir_all(dir.join("sub.jsonl")).unwrap();
        let old = SystemTime::now() - std::time::Duration::from_secs(8 * 24 * 3600);
        let cutoff = SystemTime::now() - std::time::Duration::from_secs(7 * 24 * 3600);
        for (name, aged) in [
            ("stale.jsonl", true),
            ("kept.jsonl", true),
            ("new.jsonl", false),
            ("other.txt", true),
        ] {
            let f = std::fs::File::create(dir.join(name)).unwrap();
            if aged {
                f.set_modified(old).unwrap();
            }
        }
        open_dir(&dir.join("sub.jsonl")).set_modified(old).unwrap();
        let keep = HashSet::from([dir.join("kept.jsonl")]);
        assert_eq!(
            stale_session_files(t.path(), &keep, cutoff),
            [dir.join("stale.jsonl")]
        );
        assert!(stale_session_files(&t.path().join("none"), &keep, cutoff).is_empty());
    }

    #[test]
    fn fresh_session_none_for_others() {
        for a in [
            Codex,
            GeminiCli,
            OpenCode,
            Antigravity,
            CursorAgent,
            Aider,
            Goose,
            Devin,
        ] {
            assert!(fresh_session(a, Path::new("/d")).is_none(), "{a:?}");
        }
    }

    #[test]
    fn claude_args() {
        let f = session_args(ClaudeCode, &SessionStart::Fresh(ps("i")));
        assert_eq!(f.trailing, ["--session-id", "i"]);
        assert!(f.leading.is_empty());
        let r = session_args(ClaudeCode, &SessionStart::Resume(ps("i")));
        assert_eq!(r.trailing, ["--resume", "i"]);
        assert!(r.leading.is_empty());
    }

    #[test]
    fn codex_args() {
        let r = session_args(Codex, &SessionStart::Resume(ps("i")));
        assert_eq!(r.trailing, ["resume", "i"]);
        let f = session_args(Codex, &SessionStart::Fresh(ps("i")));
        assert_eq!(f, SessionArgs::default());
    }

    #[test]
    fn pi_args() {
        let s = ProviderSession {
            id: "i".into(),
            transcript_path: Some("/d/i.jsonl".into()),
        };
        for start in [SessionStart::Fresh(s.clone()), SessionStart::Resume(s)] {
            assert_eq!(
                session_args(Pi, &start).trailing,
                ["--session", "/d/i.jsonl"]
            );
        }
    }

    #[test]
    fn codex_thread_id_parses_payload() {
        let id = "0199a213-81c0-7800-8aa1-bbab2a035a53";
        let p = format!(r#"{{"type":"agent-turn-complete","thread-id":"{id}","turn-id":"1"}}"#);
        assert_eq!(codex_thread_id(&p).as_deref(), Some(id));
        assert_eq!(codex_thread_id("not json"), None);
        assert_eq!(codex_thread_id(r#"{"type":"agent-turn-complete"}"#), None);
        assert_eq!(codex_thread_id(r#"{"thread-id":""}"#), None);
    }

    #[test]
    fn codex_thread_id_rejects_non_uuid() {
        let flag = r#"{"thread-id":"--dangerously-bypass-approvals-and-sandbox"}"#;
        assert_eq!(codex_thread_id(flag), None);
        assert_eq!(codex_thread_id(r#"{"thread-id":"abc"}"#), None);
    }

    #[test]
    fn session_args_skip_ids_that_look_like_flags() {
        let s = ProviderSession {
            id: "-x".into(),
            transcript_path: Some("/d/i.jsonl".into()),
        };
        for a in BuiltInAgent::ALL {
            for start in [
                SessionStart::Fresh(s.clone()),
                SessionStart::Resume(s.clone()),
            ] {
                assert_eq!(session_args(a, &start), SessionArgs::default(), "{a:?}");
            }
        }
    }

    #[test]
    fn antigravity_args() {
        let r = session_args(Antigravity, &SessionStart::Resume(ps("i")));
        assert_eq!(r.trailing, ["--resume", "i"]);
        let f = session_args(Antigravity, &SessionStart::Fresh(ps("i")));
        assert_eq!(f, SessionArgs::default());
    }

    #[test]
    fn antigravity_conversation_id_parses_and_validates_uuid() {
        let id = "79ef2f3e-5af5-47a2-bd4e-8571cdb7bbd0";
        let p = format!(r#"{{"conversationId":"{id}","hookEventName":"SessionStart"}}"#);
        assert_eq!(antigravity_conversation_id(&p).as_deref(), Some(id));
        assert_eq!(antigravity_conversation_id("not json"), None);
        assert_eq!(antigravity_conversation_id(r#"{"hookEventName":"Stop"}"#), None);
        assert_eq!(antigravity_conversation_id(r#"{"conversationId":""}"#), None);
        assert_eq!(
            antigravity_conversation_id(r#"{"conversationId":"--dangerously-skip-permissions"}"#),
            None
        );
    }

    #[test]
    fn antigravity_conversation_exists_checks_db_file() {
        let t = tempfile::tempdir().unwrap();
        let id = "79ef2f3e-5af5-47a2-bd4e-8571cdb7bbd0";
        assert!(!antigravity_conversation_exists(t.path(), id));
        let dir = antigravity_conversations_dir(t.path());
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(format!("{id}.db")), "").unwrap();
        assert!(antigravity_conversation_exists(t.path(), id));
        assert!(!antigravity_conversation_exists(t.path(), "other"));
        assert!(!antigravity_conversation_exists(t.path(), "../escape"));
    }

    #[test]
    fn claude_conversation_exists_finds_transcript_in_any_project() {
        let t = tempfile::tempdir().unwrap();
        assert!(!claude_conversation_exists(t.path(), "ID"));
        let p = t.path().join("projects/-home-x-repo");
        std::fs::create_dir_all(&p).unwrap();
        std::fs::write(p.join("ID.jsonl"), "").unwrap();
        assert!(claude_conversation_exists(t.path(), "ID"));
        assert!(!claude_conversation_exists(t.path(), "OTHER"));
    }

    #[test]
    fn record_round_trips() {
        let full = AgentSessionRecord {
            agent: AgentId::AdHocCustom,
            custom_command: Some(vec!["x".into(), "y".into()]),
            account: Some("a".into()),
            provider_session: Some(ProviderSession {
                id: "i".into(),
                transcript_path: Some("/t.jsonl".into()),
            }),
            cwd: "/x".into(),
        };
        let j = serde_json::to_string(&full).unwrap();
        assert_eq!(
            serde_json::from_str::<AgentSessionRecord>(&j).unwrap(),
            full
        );
        let min: AgentSessionRecord =
            serde_json::from_str(r#"{"agent":{"type":"built-in","id":"claude-code"},"cwd":"/x"}"#)
                .unwrap();
        assert_eq!(min.agent, AgentId::BuiltIn(ClaudeCode));
        assert_eq!(min.provider_session, None);
    }
}
