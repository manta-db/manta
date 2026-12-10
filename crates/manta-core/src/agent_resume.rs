//! Pure per-provider rules for resuming agent sessions across app restarts.

use std::path::{Path, PathBuf};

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
            let dir = data_dir.join("agent-sessions");
            let _ = std::fs::create_dir_all(&dir);
            Some(ProviderSession {
                transcript_path: Some(dir.join(format!("{id}.jsonl"))),
                id,
            })
        }
        _ => None,
    }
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
