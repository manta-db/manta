//! Agent launch providers: build the command that starts a coding agent bound to a worktree.
//!
//! Providers never create or modify files inside the bound repository; the Skill is passed via
//! command-line arguments, and the only filesystem side effect is the scratch directory used
//! when no repository is bound.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use crate::connection::{AccessMode, EngineKind, WorktreeKey};
use crate::skill::MANTA_SKILL_MD;
use crate::{MantaError, Result};

/// Supported coding agents.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AgentKind {
    ClaudeCode,
    Codex,
    Custom,
}

/// Everything needed to launch an agent for one worktree session.
#[derive(Debug, Clone)]
pub struct AgentLaunchContext {
    pub worktree: WorktreeKey,
    pub engine: EngineKind,
    pub access_mode: AccessMode,
    pub socket_path: PathBuf,
    pub token: String,
    pub agent_session_id: String,
    pub project_repo_path: Option<PathBuf>,
    pub data_dir: PathBuf,
    pub cli_bin_dir: PathBuf,
    pub custom_command: Option<Vec<String>>,
}

/// A fully resolved process to spawn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentLaunchSpec {
    pub program: String,
    pub args: Vec<String>,
    pub cwd: PathBuf,
    pub env: Vec<(String, String)>,
}

/// Builds launch specs for one kind of agent.
pub trait AgentProvider: Send + Sync {
    fn kind(&self) -> AgentKind;
    fn display_name(&self) -> &'static str;
    /// Locates the agent binary on `PATH`, if it has a fixed binary name.
    fn detect_binary(&self) -> Option<PathBuf>;
    fn build_launch(&self, ctx: &AgentLaunchContext) -> Result<AgentLaunchSpec>;
}

fn find_on_path(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join(name))
        .find(|candidate| candidate.is_file())
}

fn sanitize_component(s: &str) -> String {
    let cleaned: String = s
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect();
    if cleaned.is_empty() || cleaned.chars().all(|c| c == '.') {
        "_".to_string()
    } else {
        cleaned
    }
}

/// Repo when bound, otherwise a stable scratch directory created on demand.
fn working_dir(ctx: &AgentLaunchContext) -> Result<PathBuf> {
    if let Some(repo) = &ctx.project_repo_path {
        return Ok(repo.clone());
    }
    let dir = ctx
        .data_dir
        .join("workspaces")
        .join(sanitize_component(&ctx.worktree.connection_id))
        .join(sanitize_component(&ctx.worktree.database));
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

fn path_with_cli_dir(cli_bin_dir: &Path) -> Result<String> {
    let mut dirs = vec![cli_bin_dir.to_path_buf()];
    if let Some(existing) = std::env::var_os("PATH") {
        dirs.extend(std::env::split_paths(&existing));
    }
    let joined: OsString = std::env::join_paths(dirs)
        .map_err(|e| MantaError::Unsupported(format!("cannot build PATH: {e}")))?;
    Ok(joined.to_string_lossy().into_owned())
}

/// Exactly the `MANTA_*` variables plus `PATH`; never any secret.
fn launch_env(ctx: &AgentLaunchContext) -> Result<Vec<(String, String)>> {
    Ok(vec![
        (
            "MANTA_SOCKET".into(),
            ctx.socket_path.to_string_lossy().into_owned(),
        ),
        ("MANTA_TOKEN".into(), ctx.token.clone()),
        (
            "MANTA_CONNECTION".into(),
            ctx.worktree.connection_id.clone(),
        ),
        ("MANTA_DATABASE".into(), ctx.worktree.database.clone()),
        ("MANTA_ENGINE".into(), format!("{:?}", ctx.engine)),
        ("MANTA_MODE".into(), format!("{:?}", ctx.access_mode)),
        ("PATH".into(), path_with_cli_dir(&ctx.cli_bin_dir)?),
    ])
}

/// Quotes `s` as a TOML basic string.
fn toml_quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 || c as u32 == 0x7f => {
                out.push_str(&format!("\\u{:04X}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Claude Code: skill via `--append-system-prompt`.
pub struct ClaudeCodeProvider;

impl AgentProvider for ClaudeCodeProvider {
    fn kind(&self) -> AgentKind {
        AgentKind::ClaudeCode
    }
    fn display_name(&self) -> &'static str {
        "Claude Code"
    }
    fn detect_binary(&self) -> Option<PathBuf> {
        find_on_path("claude")
    }
    fn build_launch(&self, ctx: &AgentLaunchContext) -> Result<AgentLaunchSpec> {
        Ok(AgentLaunchSpec {
            program: "claude".into(),
            args: vec!["--append-system-prompt".into(), MANTA_SKILL_MD.into()],
            cwd: working_dir(ctx)?,
            env: launch_env(ctx)?,
        })
    }
}

/// Codex: skill via `-c developer_instructions=<toml string>`.
pub struct CodexProvider;

impl AgentProvider for CodexProvider {
    fn kind(&self) -> AgentKind {
        AgentKind::Codex
    }
    fn display_name(&self) -> &'static str {
        "Codex"
    }
    fn detect_binary(&self) -> Option<PathBuf> {
        find_on_path("codex")
    }
    fn build_launch(&self, ctx: &AgentLaunchContext) -> Result<AgentLaunchSpec> {
        Ok(AgentLaunchSpec {
            program: "codex".into(),
            args: vec![
                "-c".into(),
                format!("developer_instructions={}", toml_quote(MANTA_SKILL_MD)),
            ],
            cwd: working_dir(ctx)?,
            env: launch_env(ctx)?,
        })
    }
}

/// User-supplied command line; the skill is not injected.
pub struct CustomCliProvider;

impl AgentProvider for CustomCliProvider {
    fn kind(&self) -> AgentKind {
        AgentKind::Custom
    }
    fn display_name(&self) -> &'static str {
        "Custom"
    }
    fn detect_binary(&self) -> Option<PathBuf> {
        None
    }
    fn build_launch(&self, ctx: &AgentLaunchContext) -> Result<AgentLaunchSpec> {
        let command = ctx
            .custom_command
            .as_ref()
            .filter(|c| c.first().is_some_and(|p| !p.trim().is_empty()))
            .ok_or_else(|| MantaError::Unsupported("custom agent command is not set".into()))?;
        Ok(AgentLaunchSpec {
            program: command[0].clone(),
            args: command[1..].to_vec(),
            cwd: working_dir(ctx)?,
            env: launch_env(ctx)?,
        })
    }
}

/// The three built-in providers, looked up by kind.
pub struct AgentRegistry {
    providers: Vec<Box<dyn AgentProvider>>,
}

impl AgentRegistry {
    pub fn new() -> Self {
        Self {
            providers: vec![
                Box::new(ClaudeCodeProvider),
                Box::new(CodexProvider),
                Box::new(CustomCliProvider),
            ],
        }
    }

    pub fn get(&self, kind: AgentKind) -> Option<&dyn AgentProvider> {
        self.providers
            .iter()
            .find(|p| p.kind() == kind)
            .map(|p| p.as_ref())
    }

    pub fn all(&self) -> impl Iterator<Item = &dyn AgentProvider> {
        self.providers.iter().map(|p| p.as_ref())
    }
}

impl Default for AgentRegistry {
    fn default() -> Self {
        Self::new()
    }
}
