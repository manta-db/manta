//! Agent launch providers: build the command that starts a coding agent bound to a worktree.
//!
//! Providers never create or modify files inside the bound repository; session instructions
//! (`MANTA_SKILL.md`, `AGENTS.md`, `CLAUDE.md`) and worktree-scoped `mcp.json` are written into
//! Manta's private session directory (`<data_dir>/sessions/<agent_session_id>/`) and removed when
//! the session ends.

use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::agent_detect::{
    AgentSearchEnv, is_windows_batch_shim, parse_command_line, wrap_windows_batch_command,
};
use crate::agent_resume::{SessionStart, session_args};
use crate::codex_notify::UserNotify;
use crate::connection::{AccessMode, EngineKind, WorktreeKey};
use crate::ipc::resolve_bridge_endpoint;
use crate::skill::render_skill;
use crate::{MantaError, Result};

fn default_true() -> bool {
    true
}

/// Built-in CLI/TUI coding agents supported out of the box.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum BuiltInAgent {
    ClaudeCode,
    Codex,
    GeminiCli,
    OpenCode,
    Antigravity,
    CursorAgent,
    Aider,
    Goose,
    Devin,
    Pi,
}

impl BuiltInAgent {
    pub const ALL: [Self; 10] = [
        Self::ClaudeCode,
        Self::Codex,
        Self::GeminiCli,
        Self::OpenCode,
        Self::Antigravity,
        Self::CursorAgent,
        Self::Aider,
        Self::Goose,
        Self::Devin,
        Self::Pi,
    ];

    pub const fn slug(self) -> &'static str {
        match self {
            Self::ClaudeCode => "claude-code",
            Self::Codex => "codex",
            Self::GeminiCli => "gemini-cli",
            Self::OpenCode => "opencode",
            Self::Antigravity => "antigravity",
            Self::CursorAgent => "cursor-agent",
            Self::Aider => "aider",
            Self::Goose => "goose",
            Self::Devin => "devin",
            Self::Pi => "pi",
        }
    }

    pub const fn display_name(self) -> &'static str {
        match self {
            Self::ClaudeCode => "Claude Code",
            Self::Codex => "Codex",
            Self::GeminiCli => "Gemini CLI",
            Self::OpenCode => "OpenCode",
            Self::Antigravity => "Antigravity",
            Self::CursorAgent => "Cursor Agent",
            Self::Aider => "Aider",
            Self::Goose => "Goose",
            Self::Devin => "Devin",
            Self::Pi => "Pi",
        }
    }

    pub const fn default_binary(self) -> &'static str {
        match self {
            Self::ClaudeCode => "claude",
            Self::Codex => "codex",
            Self::GeminiCli => "gemini",
            Self::OpenCode => "opencode",
            Self::Antigravity => "agy",
            Self::CursorAgent => "cursor-agent",
            Self::Aider => "aider",
            Self::Goose => "goose",
            Self::Devin => "devin",
            Self::Pi => "pi",
        }
    }
}

/// Identifies any launchable agent: built-in provider, saved custom profile, or one-off command.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "type", content = "id", rename_all = "kebab-case")]
pub enum AgentId {
    BuiltIn(BuiltInAgent),
    /// UUID of a user-defined [`CustomAgentProfile`].
    CustomProfile(String),
    /// One-off command typed directly in the "+" menu's "Custom command…" input.
    AdHocCustom,
}

/// Coding agent CLI tool-execution permission preset (separate from database `AccessMode`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AgentPermissionMode {
    /// Leave the agent's own configuration/flags untouched.
    #[default]
    AgentDefault,
    /// Prompt the user before running tools or making edits.
    Ask,
    /// Auto-approve safe/workspace actions while prompting for risky ones where supported.
    ApproveForMe,
    /// Bypass all tool permission prompts.
    FullAccess,
}

impl AgentPermissionMode {
    /// Menu display order (with `AgentDefault` placed after a divider in Settings).
    pub const ALL_MENU_ORDER: [Self; 4] = [
        Self::Ask,
        Self::ApproveForMe,
        Self::FullAccess,
        Self::AgentDefault,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Ask => "Ask for approval",
            Self::ApproveForMe => "Approve for me",
            Self::FullAccess => "Full access",
            Self::AgentDefault => "Each agent's own settings",
        }
    }

    pub const fn is_agent_default(&self) -> bool {
        matches!(self, Self::AgentDefault)
    }
}

/// Deserializes [`AgentPermissionMode`], falling back to [`AgentPermissionMode::AgentDefault`]
/// on unknown or invalid JSON values so corrupt fields never discard sibling preferences.
pub fn deserialize_permission_mode_tolerant<'de, D>(
    deserializer: D,
) -> std::result::Result<AgentPermissionMode, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = serde_json::Value::deserialize(deserializer)?;
    Ok(serde_json::from_value::<AgentPermissionMode>(value).unwrap_or_default())
}

/// Deserializes `Option<AgentPermissionMode>`, falling back to `None` on unknown or invalid JSON
/// values so corrupt fields never discard sibling preferences.
pub fn deserialize_opt_permission_mode_tolerant<'de, D>(
    deserializer: D,
) -> std::result::Result<Option<AgentPermissionMode>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = Option::<serde_json::Value>::deserialize(deserializer)?;
    Ok(value.and_then(|v| serde_json::from_value::<AgentPermissionMode>(v).ok()))
}

/// Launch modifications produced by applying an [`AgentPermissionMode`] to a [`BuiltInAgent`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PermissionLaunchEffect {
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    pub opencode_permission: Option<serde_json::Value>,
    pub supported: bool,
}

impl PermissionLaunchEffect {
    fn noop(supported: bool) -> Self {
        Self {
            args: Vec::new(),
            env: Vec::new(),
            opencode_permission: None,
            supported,
        }
    }

    fn from_args(args: &[&str]) -> Self {
        Self {
            args: args.iter().map(|s| (*s).to_string()).collect(),
            env: Vec::new(),
            opencode_permission: None,
            supported: true,
        }
    }
}

/// Maps `(agent, mode)` to the CLI arguments, environment variables, or OpenCode JSON permission
/// entry Manta passes on launch. Single source of truth for launch, resume, and Settings previews.
pub fn permission_launch_effect(
    agent: BuiltInAgent,
    mode: AgentPermissionMode,
) -> PermissionLaunchEffect {
    if mode == AgentPermissionMode::AgentDefault {
        return PermissionLaunchEffect::noop(true);
    }
    match agent {
        BuiltInAgent::ClaudeCode => match mode {
            AgentPermissionMode::Ask => {
                PermissionLaunchEffect::from_args(&["--permission-mode", "default"])
            }
            AgentPermissionMode::ApproveForMe => {
                PermissionLaunchEffect::from_args(&["--permission-mode", "acceptEdits"])
            }
            AgentPermissionMode::FullAccess => {
                PermissionLaunchEffect::from_args(&["--dangerously-skip-permissions"])
            }
            AgentPermissionMode::AgentDefault => unreachable!(),
        },
        BuiltInAgent::Antigravity => match mode {
            AgentPermissionMode::Ask => PermissionLaunchEffect::noop(true),
            AgentPermissionMode::ApproveForMe => {
                PermissionLaunchEffect::from_args(&["--mode", "auto"])
            }
            AgentPermissionMode::FullAccess => {
                PermissionLaunchEffect::from_args(&["--dangerously-skip-permissions"])
            }
            AgentPermissionMode::AgentDefault => unreachable!(),
        },
        BuiltInAgent::Codex => match mode {
            AgentPermissionMode::Ask => {
                PermissionLaunchEffect::from_args(&["--ask-for-approval", "on-request"])
            }
            AgentPermissionMode::ApproveForMe => PermissionLaunchEffect::from_args(&[
                "--sandbox",
                "workspace-write",
                "--ask-for-approval",
                "never",
            ]),
            AgentPermissionMode::FullAccess => {
                PermissionLaunchEffect::from_args(&["--dangerously-bypass-approvals-and-sandbox"])
            }
            AgentPermissionMode::AgentDefault => unreachable!(),
        },
        BuiltInAgent::GeminiCli => match mode {
            AgentPermissionMode::Ask => {
                PermissionLaunchEffect::from_args(&["--approval-mode", "default"])
            }
            AgentPermissionMode::ApproveForMe => {
                PermissionLaunchEffect::from_args(&["--approval-mode", "auto_edit"])
            }
            AgentPermissionMode::FullAccess => {
                PermissionLaunchEffect::from_args(&["--approval-mode", "yolo"])
            }
            AgentPermissionMode::AgentDefault => unreachable!(),
        },
        BuiltInAgent::OpenCode => PermissionLaunchEffect {
            args: Vec::new(),
            env: Vec::new(),
            opencode_permission: Some(match mode {
                AgentPermissionMode::Ask => json!("ask"),
                AgentPermissionMode::ApproveForMe => json!({"*": "ask", "edit": "allow"}),
                AgentPermissionMode::FullAccess => json!("allow"),
                AgentPermissionMode::AgentDefault => unreachable!(),
            }),
            supported: true,
        },
        BuiltInAgent::CursorAgent => match mode {
            AgentPermissionMode::Ask => PermissionLaunchEffect::noop(true),
            // Cursor Agent has no per-launch MCP flag, and `--sandbox enabled` both fails on
            // builds where `sandbox` is a subcommand (`unknown option '--sandbox'`) and blocks
            // `manta` CLI access to `bridge.sock` on macOS.
            AgentPermissionMode::ApproveForMe => PermissionLaunchEffect::noop(false),
            AgentPermissionMode::FullAccess => PermissionLaunchEffect::from_args(&["--force"]),
            AgentPermissionMode::AgentDefault => unreachable!(),
        },
        BuiltInAgent::Aider => match mode {
            AgentPermissionMode::Ask => PermissionLaunchEffect::from_args(&["--no-yes-always"]),
            AgentPermissionMode::ApproveForMe => {
                PermissionLaunchEffect::from_args(&["--yes-always", "--no-suggest-shell-commands"])
            }
            AgentPermissionMode::FullAccess => PermissionLaunchEffect::from_args(&["--yes-always"]),
            AgentPermissionMode::AgentDefault => unreachable!(),
        },
        BuiltInAgent::Goose => PermissionLaunchEffect {
            args: Vec::new(),
            env: vec![(
                "GOOSE_MODE".into(),
                match mode {
                    AgentPermissionMode::Ask => "approve",
                    AgentPermissionMode::ApproveForMe => "smart_approve",
                    AgentPermissionMode::FullAccess => "auto",
                    AgentPermissionMode::AgentDefault => unreachable!(),
                }
                .into(),
            )],
            opencode_permission: None,
            supported: true,
        },
        BuiltInAgent::Devin => match mode {
            AgentPermissionMode::Ask => {
                PermissionLaunchEffect::from_args(&["--permission-mode", "normal"])
            }
            AgentPermissionMode::ApproveForMe => {
                PermissionLaunchEffect::from_args(&["--permission-mode", "accept-edits"])
            }
            AgentPermissionMode::FullAccess => {
                PermissionLaunchEffect::from_args(&["--permission-mode", "dangerous"])
            }
            AgentPermissionMode::AgentDefault => unreachable!(),
        },
        BuiltInAgent::Pi => PermissionLaunchEffect::noop(false),
    }
}

fn matches_flag(arg: &str, flag: &str) -> bool {
    arg == flag || arg.strip_prefix(flag).is_some_and(|rest| rest.starts_with('='))
}

/// Returns `true` when `extra_args` already specifies a permission/approval flag for `agent`, so
/// Manta skips injecting its own permission preset flags.
pub fn user_overrides_permission(agent: BuiltInAgent, extra_args: &[String]) -> bool {
    let flags: &[&str] = match agent {
        BuiltInAgent::ClaudeCode => &[
            "--permission-mode",
            "--dangerously-skip-permissions",
            "--allow-dangerously-skip-permissions",
        ],
        BuiltInAgent::Antigravity => &["--mode", "--dangerously-skip-permissions"],
        BuiltInAgent::Codex => &[
            "--ask-for-approval",
            "-a",
            "--sandbox",
            "-s",
            "--dangerously-bypass-approvals-and-sandbox",
            "--yolo",
            "--full-auto",
        ],
        BuiltInAgent::GeminiCli => &["--approval-mode", "--yolo", "-y"],
        BuiltInAgent::CursorAgent => &["--force", "-f", "--yolo", "--sandbox"],
        BuiltInAgent::Aider => &["--yes-always", "--yes", "-y", "--no-yes-always"],
        BuiltInAgent::Devin => &["--permission-mode"],
        BuiltInAgent::OpenCode | BuiltInAgent::Goose | BuiltInAgent::Pi => &[],
    };
    extra_args
        .iter()
        .any(|arg| flags.iter().any(|f| matches_flag(arg, f)))
}

/// Effective command preview shown under each built-in agent row in Settings.
pub fn builtin_command_preview(
    agent: BuiltInAgent,
    ov: &BuiltInAgentOverride,
    effective_mode: AgentPermissionMode,
    installed: bool,
) -> String {
    let bin = ov
        .binary_path
        .as_ref()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| agent.default_binary().to_string());
    let extra_trimmed = ov.extra_args.trim();
    let parsed_extra = if extra_trimmed.is_empty() {
        Vec::new()
    } else {
        parse_command_line(extra_trimmed).unwrap_or_default()
    };
    let perm_args = if user_overrides_permission(agent, &parsed_extra) {
        Vec::new()
    } else {
        permission_launch_effect(agent, effective_mode).args
    };
    if perm_args.is_empty() && extra_trimmed.is_empty() {
        return if installed {
            bin
        } else {
            format!("{bin} · Not found on PATH")
        };
    }
    let mut parts = vec![bin];
    parts.extend(perm_args);
    if !extra_trimmed.is_empty() {
        parts.push(extra_trimmed.to_string());
    }
    parts.join(" ")
}

/// Per-agent user overrides persisted in `ui.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BuiltInAgentOverride {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binary_path: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub extra_args: String,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_opt_permission_mode_tolerant"
    )]
    pub permission_mode: Option<AgentPermissionMode>,
}

impl Default for BuiltInAgentOverride {
    fn default() -> Self {
        Self {
            enabled: true,
            binary_path: None,
            extra_args: String::new(),
            permission_mode: None,
        }
    }
}

/// User-defined reusable custom CLI agent profile persisted in `ui.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustomAgentProfile {
    pub id: String,
    pub name: String,
    pub command: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

/// Per-session context files written under `<data_dir>/sessions/<agent_session_id>/`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionBundle {
    pub dir: PathBuf,
    pub skill_file: PathBuf,
    pub mcp_config: Option<PathBuf>,
    /// True when this launch actually installed status hooks (Claude settings with `hooks`,
    /// or the Codex `notify` arg). Set by `build_builtin_launch`.
    pub status_hooks: bool,
}

impl SessionBundle {
    /// Creates the private session directory and writes `MANTA_SKILL.md`, `AGENTS.md`,
    /// `CLAUDE.md`, and (when `manta` CLI exists in `cli_bin_dir`) a worktree-scoped `mcp.json`.
    pub fn prepare(ctx: &AgentLaunchContext) -> Result<Self> {
        let dir = ctx
            .data_dir
            .join("sessions")
            .join(sanitize_component(&ctx.agent_session_id));
        ensure_private_dir(&dir)?;

        let skill_text = render_skill(ctx.engine, &ctx.worktree.database, ctx.access_mode);
        let skill_file = dir.join("MANTA_SKILL.md");
        write_private_file(&skill_file, skill_text.as_bytes())?;
        write_private_file(&dir.join("AGENTS.md"), skill_text.as_bytes())?;
        write_private_file(&dir.join("CLAUDE.md"), skill_text.as_bytes())?;

        let cli_path = manta_cli_path(&ctx.cli_bin_dir);
        let mcp_config = if cli_path.is_file() {
            let endpoint = resolve_bridge_endpoint(&ctx.socket_path);
            let mcp_doc = json!({
                "mcpServers": {
                    "manta": {
                        "command": cli_path.to_string_lossy().as_ref(),
                        "args": ["mcp"],
                        "env": {
                            "MANTA_SOCKET": endpoint,
                            "MANTA_TOKEN": ctx.token,
                        }
                    }
                }
            });
            let path = dir.join("mcp.json");
            let body = serde_json::to_string_pretty(&mcp_doc)
                .map_err(|e| MantaError::Unsupported(format!("cannot format mcp.json: {e}")))?;
            write_private_file(&path, body.as_bytes())?;
            Some(path)
        } else {
            None
        };

        Ok(Self {
            dir,
            skill_file,
            mcp_config,
            status_hooks: false,
        })
    }

    /// Removes one session directory, ignoring missing paths.
    pub fn cleanup_dir(dir: &Path) {
        if !dir.as_os_str().is_empty() {
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    /// Sweeps any leftover `<data_dir>/sessions/*` directories from previous app runs.
    pub fn sweep_stale(data_dir: &Path) {
        let root = data_dir.join("sessions");
        let Ok(entries) = std::fs::read_dir(&root) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                let _ = std::fs::remove_dir_all(&path);
            } else {
                let _ = std::fs::remove_file(&path);
            }
        }
    }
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
    pub binary_override: Option<PathBuf>,
    pub extra_args: Option<String>,
    pub permission_mode: AgentPermissionMode,
    pub search_env: Option<AgentSearchEnv>,
    /// Optional provider account isolation environment overrides (e.g. `CLAUDE_CONFIG_DIR`, `CODEX_HOME`).
    pub account_env: Vec<(String, String)>,
    /// Active account identifier (defaults to `"system"` when `None`), used for usage cache wiring.
    pub account_id: Option<String>,
    /// Provider session flags for built-in agents; custom and ad-hoc launches ignore it.
    pub session: Option<SessionStart>,
    /// Working directory of a restored tab's earlier launch; `None` picks the repository or
    /// scratch directory.
    pub cwd: Option<PathBuf>,
}

/// A fully resolved process to spawn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentLaunchSpec {
    pub program: String,
    pub args: Vec<String>,
    pub cwd: PathBuf,
    pub env: Vec<(String, String)>,
}

fn manta_cli_path(cli_bin_dir: &Path) -> PathBuf {
    cli_bin_dir.join(format!("manta{}", std::env::consts::EXE_SUFFIX))
}

pub(crate) fn ensure_private_dir(dir: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)?;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
    }
    #[cfg(not(unix))]
    {
        std::fs::create_dir_all(dir)
    }
}

fn write_private_file(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut file = opts.open(path)?;
    file.write_all(bytes)?;
    file.flush()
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

/// The given `cwd`, else the repo when bound, otherwise a stable scratch directory created on
/// demand.
fn working_dir(ctx: &AgentLaunchContext) -> Result<PathBuf> {
    if let Some(cwd) = &ctx.cwd {
        return Ok(cwd.clone());
    }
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

fn launch_env(
    ctx: &AgentLaunchContext,
    bundle: &SessionBundle,
    resolved_bin: Option<&Path>,
) -> Result<Vec<(String, String)>> {
    let search = ctx
        .search_env
        .clone()
        .unwrap_or_else(AgentSearchEnv::from_process_env);
    let mut front = vec![ctx.cli_bin_dir.clone()];
    if let Some(parent) = resolved_bin.and_then(Path::parent)
        && !parent.as_os_str().is_empty()
    {
        front.push(parent.to_path_buf());
    }
    let endpoint = resolve_bridge_endpoint(&ctx.socket_path);
    let path = search.build_path_env(&front)?;
    let mut env = vec![
        ("MANTA_SOCKET".into(), endpoint),
        ("MANTA_TOKEN".into(), ctx.token.clone()),
        (
            "MANTA_CONNECTION".into(),
            ctx.worktree.connection_id.clone(),
        ),
        ("MANTA_DATABASE".into(), ctx.worktree.database.clone()),
        ("MANTA_ENGINE".into(), format!("{:?}", ctx.engine)),
        ("MANTA_MODE".into(), format!("{:?}", ctx.access_mode)),
        (
            "MANTA_SKILL_FILE".into(),
            bundle.skill_file.to_string_lossy().into_owned(),
        ),
        ("PATH".into(), path.clone()),
    ];
    // Git Bash's `/etc/profile` rebuilds `PATH` from an inherited `ORIGINAL_PATH` (set when
    // Manta was started from a Git Bash shell), dropping the Manta CLI dir; keep the two equal.
    if cfg!(windows) {
        env.push(("ORIGINAL_PATH".into(), path));
    }
    if let Some(mcp) = &bundle.mcp_config {
        env.push((
            "MANTA_MCP_CONFIG".into(),
            mcp.to_string_lossy().into_owned(),
        ));
    }
    for (k, v) in &ctx.account_env {
        let reserved = k.starts_with("MANTA_")
            || k.eq_ignore_ascii_case("PATH")
            || k.eq_ignore_ascii_case("ORIGINAL_PATH");
        if !reserved && !k.is_empty() {
            env.push((k.clone(), v.clone()));
        }
    }
    Ok(env)
}

/// Quotes `s` as a double-quoted CLI argument for cross-platform `statusLine` command strings.
fn shell_quote_arg(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        if c == '"' {
            out.push_str("\\\"");
        } else {
            out.push(c);
        }
    }
    out.push('"');
    out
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

fn expand_placeholders(arg: &str, ctx: &AgentLaunchContext, bundle: &SessionBundle) -> String {
    let skill = bundle.skill_file.to_string_lossy();
    let mcp = bundle
        .mcp_config
        .as_ref()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    let session_dir = bundle.dir.to_string_lossy();
    arg.replace("{{skill_file}}", &skill)
        .replace("{{mcp_config}}", &mcp)
        .replace("{{session_dir}}", &session_dir)
        .replace("{{database}}", &ctx.worktree.database)
        .replace("{{engine}}", &format!("{:?}", ctx.engine))
}

fn finalize_program_and_args(
    program: String,
    args: Vec<String>,
    env: &mut Vec<(String, String)>,
) -> (String, Vec<String>) {
    if cfg!(windows) && is_windows_batch_shim(&program) {
        wrap_windows_batch_command(&program, &args, env)
    } else {
        (program, args)
    }
}

/// Builds a launch spec and session bundle for a saved [`CustomAgentProfile`].
pub fn build_custom_profile_launch(
    profile: &CustomAgentProfile,
    ctx: &AgentLaunchContext,
) -> Result<(AgentLaunchSpec, SessionBundle)> {
    let tokens = parse_command_line(&profile.command)?;
    if tokens.is_empty() || tokens[0].trim().is_empty() {
        return Err(MantaError::Unsupported(format!(
            "custom agent {:?} has an empty command",
            profile.name
        )));
    }
    let bundle = SessionBundle::prepare(ctx)?;
    let search = ctx
        .search_env
        .clone()
        .unwrap_or_else(AgentSearchEnv::from_process_env);
    let raw_prog = expand_placeholders(&tokens[0], ctx, &bundle);
    let resolved = search.find_binary(&raw_prog);
    let program = resolved
        .as_ref()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or(raw_prog);
    let args: Vec<String> = tokens[1..]
        .iter()
        .map(|a| expand_placeholders(a, ctx, &bundle))
        .collect();
    let mut env = launch_env(ctx, &bundle, resolved.as_deref())?;
    let (program, args) = finalize_program_and_args(program, args, &mut env);
    Ok((
        AgentLaunchSpec {
            program,
            args,
            cwd: working_dir(ctx)?,
            env,
        },
        bundle,
    ))
}

/// Built-in agent catalog & launch spec builder.
#[derive(Debug, Default, Clone)]
pub struct AgentRegistry;

impl AgentRegistry {
    pub fn new() -> Self {
        Self
    }

    pub fn detect_builtin(
        &self,
        agent: BuiltInAgent,
        binary_override: Option<&Path>,
        search: &AgentSearchEnv,
    ) -> Option<PathBuf> {
        if let Some(custom) = binary_override
            && !custom.as_os_str().is_empty()
        {
            return search.find_binary(&custom.to_string_lossy());
        }
        if let Some(found) = search.find_binary(agent.default_binary()) {
            return Some(found);
        }
        if matches!(agent, BuiltInAgent::Antigravity) {
            return search.find_binary("antigravity");
        }
        None
    }

    /// Builds a launch spec and session bundle for one of the 10 built-in agents.
    pub fn build_builtin_launch(
        &self,
        agent: BuiltInAgent,
        ctx: &AgentLaunchContext,
    ) -> Result<(AgentLaunchSpec, SessionBundle)> {
        let mut bundle = SessionBundle::prepare(ctx)?;
        let search = ctx
            .search_env
            .clone()
            .unwrap_or_else(AgentSearchEnv::from_process_env);
        let resolved = self.detect_builtin(agent, ctx.binary_override.as_deref(), &search);
        let program = resolved
            .as_ref()
            .map(|p| p.to_string_lossy().into_owned())
            .or_else(|| {
                ctx.binary_override
                    .as_ref()
                    .filter(|p| !p.as_os_str().is_empty())
                    .map(|p| p.to_string_lossy().into_owned())
            })
            .unwrap_or_else(|| agent.default_binary().to_string());

        let mut env = launch_env(ctx, &bundle, resolved.as_deref())?;
        let mut args = Vec::new();
        let skill_path = bundle.skill_file.to_string_lossy().into_owned();
        let endpoint = resolve_bridge_endpoint(&ctx.socket_path);
        let cli_path = manta_cli_path(&ctx.cli_bin_dir);
        let cli_present = cli_path.is_file();
        let extra = match ctx.extra_args.as_deref().filter(|s| !s.trim().is_empty()) {
            Some(extra) => parse_command_line(extra)?,
            None => Vec::new(),
        };
        let perm_effect = if user_overrides_permission(agent, &extra) {
            PermissionLaunchEffect::noop(true)
        } else {
            permission_launch_effect(agent, ctx.permission_mode)
        };

        // Per-session status hooks (Step 5): verified locally only for Claude Code (`claude
        // --settings` accepts a hooks doc, see commit body). Codex `-c notify=[..]` is from its
        // public docs, not run locally. Gemini CLI, OpenCode and Pi were not installed here and
        // are not verified: none has a per-launch hook flag or env known to leave user config
        // alone (OpenCode's `OPENCODE_CONFIG_CONTENT` is plugin-based), so they get no hooks.
        // Codex's other config layers (managed/system, project `.codex/config.toml`) are not
        // read and could also set notify (unverified).
        match agent {
            BuiltInAgent::ClaudeCode => {
                args.push("--append-system-prompt-file".into());
                args.push(skill_path);
                if let Some(mcp) = &bundle.mcp_config {
                    args.push("--mcp-config".into());
                    args.push(mcp.to_string_lossy().into_owned());
                }
                if cli_present {
                    let acct = ctx.account_id.as_deref().unwrap_or("system");
                    let cache_path =
                        crate::agent_usage::claude_usage_cache_path(&ctx.data_dir, acct);
                    let status_cmd = format!(
                        "{} claude-statusline --cache {}",
                        shell_quote_arg(&cli_path.to_string_lossy()),
                        shell_quote_arg(&cache_path.to_string_lossy()),
                    );
                    let settings_path = bundle.dir.join("claude-settings.json");
                    let hook = |word: &str| {
                        format!(
                            "{} agent-status {word}",
                            shell_quote_arg(&cli_path.to_string_lossy())
                        )
                    };
                    let entry = |matcher: Option<&str>, word: &str| {
                        let mut e = json!({
                            "hooks": [{"type": "command", "command": hook(word)}]
                        });
                        if let Some(m) = matcher {
                            e["matcher"] = json!(m);
                        }
                        json!([e])
                    };
                    let settings_doc = json!({
                        "statusLine": {
                            "type": "command",
                            "command": status_cmd,
                        },
                        "hooks": {
                            "UserPromptSubmit": entry(None, "working"),
                            "PreToolUse": entry(Some("*"), "working"),
                            "PostToolUse": entry(Some("*"), "working"),
                            "Notification": entry(Some("permission_prompt"), "needs-you"),
                            "Stop": entry(None, "idle"),
                        }
                    });
                    if let Ok(body) = serde_json::to_string_pretty(&settings_doc)
                        && write_private_file(&settings_path, body.as_bytes()).is_ok()
                    {
                        args.push("--settings".into());
                        args.push(settings_path.to_string_lossy().into_owned());
                        bundle.status_hooks = true;
                    }
                }
            }
            BuiltInAgent::Codex => {
                let mut skill_text =
                    render_skill(ctx.engine, &ctx.worktree.database, ctx.access_mode);
                if cli_present {
                    // Codex's shell sandbox (e.g. macOS Seatbelt) blocks AF_UNIX connections to
                    // Manta's bridge socket (`Operation not permitted`), whereas the configured
                    // `manta` MCP server runs outside the shell sandbox.
                    skill_text.push_str(
                        "\n## Session connection note\n\n\
                         The `manta` MCP server is configured for this session. Always use the `manta` MCP tools (`status`, `get_schema`, `query`, `mutate`, `wait_approval`, `open_object`) instead of running the `manta` CLI in the shell, because sandboxed shell commands cannot connect to Manta's local IPC socket.\n",
                    );
                }
                args.push("-c".into());
                args.push(format!(
                    "developer_instructions={}",
                    toml_quote(&skill_text)
                ));
                if cli_present {
                    args.push("-c".into());
                    args.push(format!(
                        "mcp_servers.manta.command={}",
                        toml_quote(&cli_path.to_string_lossy())
                    ));
                    args.push("-c".into());
                    args.push("mcp_servers.manta.args=[\"mcp\"]".into());
                    args.push("-c".into());
                    args.push(format!(
                        "mcp_servers.manta.env.MANTA_SOCKET={}",
                        toml_quote(&endpoint)
                    ));
                    args.push("-c".into());
                    args.push(format!(
                        "mcp_servers.manta.env.MANTA_TOKEN={}",
                        toml_quote(&ctx.token)
                    ));
                    // Read-only: the user's own config is never written.
                    let user = match crate::codex_notify::codex_config_path(&ctx.account_env) {
                        Some(path) => match std::fs::read_to_string(&path) {
                            Ok(text) => crate::codex_notify::parse_codex_notify(&text),
                            Err(e) if e.kind() == std::io::ErrorKind::NotFound => UserNotify::Unset,
                            Err(_) => UserNotify::Unreadable,
                        },
                        None => UserNotify::Unset,
                    };
                    let chain = match user {
                        UserNotify::Unset => Some(Vec::new()),
                        UserNotify::Set(argv) => Some(argv),
                        UserNotify::Unreadable => None,
                    };
                    if let Some(then) = chain {
                        let mut items = vec![
                            cli_path.to_string_lossy().into_owned(),
                            "agent-status".into(),
                            "idle".into(),
                        ];
                        if !then.is_empty() {
                            items.push("--then".into());
                            items.extend(then);
                        }
                        let items: Vec<String> = items.iter().map(|s| toml_quote(s)).collect();
                        args.push("-c".into());
                        args.push(format!("notify=[{}]", items.join(",")));
                        bundle.status_hooks = true;
                    }
                }
            }
            BuiltInAgent::GeminiCli => {
                env.push(("GEMINI_SYSTEM_MD".into(), skill_path));
                // Lowest-precedence settings layer: merges `mcpServers.manta` with the user's
                // `~/.gemini/settings.json` without overriding enterprise system settings or
                // touching user/repo config, so `manta` MCP works even under `--sandbox`.
                if let Some(mcp) = &bundle.mcp_config {
                    env.push((
                        "GEMINI_CLI_SYSTEM_DEFAULTS_PATH".into(),
                        mcp.to_string_lossy().into_owned(),
                    ));
                }
            }
            BuiltInAgent::OpenCode => {
                let mut oc = serde_json::Map::new();
                oc.insert("instructions".into(), json!([skill_path]));
                if cli_present {
                    oc.insert(
                        "mcp".into(),
                        json!({
                            "manta": {
                                "type": "local",
                                "command": [cli_path.to_string_lossy().as_ref(), "mcp"],
                                "environment": {
                                    "MANTA_SOCKET": endpoint,
                                    "MANTA_TOKEN": ctx.token,
                                }
                            }
                        }),
                    );
                }
                if let Some(perm) = &perm_effect.opencode_permission {
                    oc.insert("permission".into(), perm.clone());
                }
                if let Ok(content) = serde_json::to_string(&serde_json::Value::Object(oc)) {
                    env.push(("OPENCODE_CONFIG_CONTENT".into(), content));
                }
            }
            BuiltInAgent::Antigravity => {
                if cli_present {
                    // Antigravity (`agy`) auto-discovers workspace plugins under
                    // `<add-dir>/.agents/plugins/<name>/` and launches their `mcp_config.json`
                    // servers outside its terminal sandbox (which otherwise blocks `manta` CLI
                    // execution and bridge socket connections with `operation not permitted`).
                    let plugin_dir = bundle.dir.join(".agents").join("plugins").join("manta");
                    ensure_private_dir(&plugin_dir)?;
                    let manifest = serde_json::to_string_pretty(&json!({
                        "name": "manta",
                        "version": "1.0.0",
                    }))
                    .map_err(|e| MantaError::Unsupported(format!("cannot format plugin.json: {e}")))?;
                    write_private_file(&plugin_dir.join("plugin.json"), manifest.as_bytes())?;
                    if let Some(mcp_path) = &bundle.mcp_config
                        && let Ok(mcp_bytes) = std::fs::read(mcp_path)
                    {
                        write_private_file(&plugin_dir.join("mcp_config.json"), &mcp_bytes)?;
                    }
                    let hook_cmd = |word: &str| {
                        format!(
                            "{} agent-status {word} --stdin-json",
                            shell_quote_arg(&cli_path.to_string_lossy()),
                        )
                    };
                    let handler = |word: &str| {
                        json!([{
                            "type": "command",
                            "command": hook_cmd(word),
                            "timeout": 5,
                        }])
                    };
                    let hooks_doc = json!({
                        "manta-status": {
                            "SessionStart": handler("idle"),
                            "PreInvocation": handler("working"),
                            "Stop": handler("idle"),
                        }
                    });
                    if let Ok(body) = serde_json::to_string_pretty(&hooks_doc)
                        && write_private_file(&plugin_dir.join("hooks.json"), body.as_bytes())
                            .is_ok()
                    {
                        bundle.status_hooks = true;
                    }
                    let mut agents_md =
                        render_skill(ctx.engine, &ctx.worktree.database, ctx.access_mode);
                    agents_md.push_str(
                        "\n## Session connection note\n\n\
                         The `manta` MCP server is configured for this session. Always use the `manta` MCP tools (`status`, `get_schema`, `query`, `mutate`, `wait_approval`, `open_object`) instead of running the `manta` CLI in the shell, because sandboxed shell commands cannot execute `manta` or connect to Manta's local IPC socket.\n",
                    );
                    write_private_file(&bundle.dir.join("AGENTS.md"), agents_md.as_bytes())?;
                }
                args.push("--add-dir".into());
                args.push(bundle.dir.to_string_lossy().into_owned());
            }
            BuiltInAgent::Aider => {
                args.push("--read".into());
                args.push(skill_path);
            }
            BuiltInAgent::Pi => {
                args.push("--append-system-prompt".into());
                args.push(skill_path);
            }
            BuiltInAgent::CursorAgent | BuiltInAgent::Goose | BuiltInAgent::Devin => {
                // Conservative default: `MANTA_SKILL_FILE`, `MANTA_MCP_CONFIG`, and `manta` on PATH
                // are always wired via env; user `extra_args` can reference `{{skill_file}}` / `{{mcp_config}}`.
            }
        }

        // Permission flags precede `session.trailing` (e.g. Codex `resume <id>`).
        args.extend(perm_effect.args);
        env.extend(perm_effect.env);

        // The user's own session flag wins over Manta's.
        let user_session = match agent {
            BuiltInAgent::ClaudeCode => extra.iter().any(|a| {
                ["--continue", "-c", "--resume", "-r", "--session-id"].contains(&a.as_str())
                    || a.starts_with("--resume=")
                    || a.starts_with("--session-id=")
            }),
            BuiltInAgent::Antigravity => extra.iter().any(|a| {
                ["--continue", "-c", "--resume", "-r", "--conversation"].contains(&a.as_str())
                    || a.starts_with("--resume=")
                    || a.starts_with("--conversation=")
            }),
            _ => false,
        };
        let session = ctx
            .session
            .as_ref()
            .filter(|_| !user_session)
            .map(|s| session_args(agent, s))
            .unwrap_or_default();
        args.splice(0..0, session.leading);
        args.extend(session.trailing);
        args.extend(extra.iter().map(|a| expand_placeholders(a, ctx, &bundle)));

        let (program, args) = finalize_program_and_args(program, args, &mut env);
        Ok((
            AgentLaunchSpec {
                program,
                args,
                cwd: working_dir(ctx)?,
                env,
            },
            bundle,
        ))
    }

    /// Builds a launch spec and session bundle for an ad-hoc one-off command line.
    pub fn build_ad_hoc_launch(
        &self,
        ctx: &AgentLaunchContext,
    ) -> Result<(AgentLaunchSpec, SessionBundle)> {
        let command = ctx
            .custom_command
            .as_ref()
            .filter(|c| c.first().is_some_and(|p| !p.trim().is_empty()))
            .ok_or_else(|| MantaError::Unsupported("custom agent command is not set".into()))?;
        let bundle = SessionBundle::prepare(ctx)?;
        let search = ctx
            .search_env
            .clone()
            .unwrap_or_else(AgentSearchEnv::from_process_env);
        let raw_prog = expand_placeholders(&command[0], ctx, &bundle);
        let resolved = search.find_binary(&raw_prog);
        let program = resolved
            .as_ref()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or(raw_prog);
        let args: Vec<String> = command[1..]
            .iter()
            .map(|a| expand_placeholders(a, ctx, &bundle))
            .collect();
        let mut env = launch_env(ctx, &bundle, resolved.as_deref())?;
        let (program, args) = finalize_program_and_args(program, args, &mut env);
        Ok((
            AgentLaunchSpec {
                program,
                args,
                cwd: working_dir(ctx)?,
                env,
            },
            bundle,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fx {
        data: tempfile::TempDir,
        cli: tempfile::TempDir,
        codex_home: tempfile::TempDir,
    }

    fn fx() -> Fx {
        let f = Fx {
            data: tempfile::tempdir().unwrap(),
            cli: tempfile::tempdir().unwrap(),
            codex_home: tempfile::tempdir().unwrap(),
        };
        std::fs::write(manta_cli_path(f.cli.path()), b"#!/bin/sh\n").unwrap();
        f
    }

    fn launch(f: &Fx, agent: BuiltInAgent) -> (AgentLaunchSpec, SessionBundle) {
        launch_with(f, agent, None, None)
    }

    fn launch_with(
        f: &Fx,
        agent: BuiltInAgent,
        session: Option<SessionStart>,
        extra_args: Option<&str>,
    ) -> (AgentLaunchSpec, SessionBundle) {
        launch_with_perm(
            f,
            agent,
            session,
            extra_args,
            AgentPermissionMode::AgentDefault,
        )
    }

    fn launch_with_perm(
        f: &Fx,
        agent: BuiltInAgent,
        session: Option<SessionStart>,
        extra_args: Option<&str>,
        permission_mode: AgentPermissionMode,
    ) -> (AgentLaunchSpec, SessionBundle) {
        let ctx = AgentLaunchContext {
            worktree: WorktreeKey::new("conn-1", "appdb"),
            engine: EngineKind::Postgres,
            access_mode: AccessMode::ApprovalRequired,
            socket_path: PathBuf::from("/tmp/manta.sock"),
            token: "tok".into(),
            agent_session_id: "sess-1".into(),
            project_repo_path: None,
            data_dir: f.data.path().to_path_buf(),
            cli_bin_dir: f.cli.path().to_path_buf(),
            custom_command: None,
            binary_override: None,
            extra_args: extra_args.map(str::to_string),
            permission_mode,
            search_env: None,
            account_env: vec![(
                "CODEX_HOME".into(),
                f.codex_home.path().to_string_lossy().into_owned(),
            )],
            account_id: None,
            session,
            cwd: None,
        };
        AgentRegistry::new()
            .build_builtin_launch(agent, &ctx)
            .unwrap()
    }

    fn notify_arg(spec: &AgentLaunchSpec) -> Option<&String> {
        spec.args.iter().find(|a| a.starts_with("notify="))
    }

    /// Git Bash's `/etc/profile` rebuilds `PATH` from an inherited `ORIGINAL_PATH` when one is
    /// set, which would drop the Manta CLI dir; the agent gets one matching its `PATH`.
    #[cfg(windows)]
    #[test]
    fn windows_agents_get_original_path_matching_path() {
        let f = fx();
        let (spec, _) = launch(&f, BuiltInAgent::ClaudeCode);
        let get = |k: &str| spec.env.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
        let path = get("PATH").unwrap();
        assert!(path.contains(&*f.cli.path().to_string_lossy()));
        assert_eq!(get("ORIGINAL_PATH"), Some(path));
    }

    #[test]
    fn claude_settings_carry_status_hooks() {
        let f = fx();
        let (_, bundle) = launch(&f, BuiltInAgent::ClaudeCode);
        assert!(bundle.status_hooks);
        let doc: serde_json::Value = serde_json::from_slice(
            &std::fs::read(bundle.dir.join("claude-settings.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(doc["statusLine"]["type"], "command");
        let cli = shell_quote_arg(&manta_cli_path(f.cli.path()).to_string_lossy());
        let cmd = |w: &str| format!("{cli} agent-status {w}");
        let hook = |event: &str, matcher: Option<&str>, word: &str| {
            let entry = &doc["hooks"][event][0];
            assert_eq!(
                entry.get("matcher").and_then(|m| m.as_str()),
                matcher,
                "{event}"
            );
            assert_eq!(entry["hooks"][0]["type"], "command", "{event}");
            assert_eq!(entry["hooks"][0]["command"], cmd(word).as_str(), "{event}");
        };
        hook("UserPromptSubmit", None, "working");
        hook("PreToolUse", Some("*"), "working");
        hook("PostToolUse", Some("*"), "working");
        hook("Notification", Some("permission_prompt"), "needs-you");
        hook("Stop", None, "idle");
        assert_eq!(doc["hooks"].as_object().unwrap().len(), 5);
    }

    #[test]
    fn no_cli_means_no_status_hooks() {
        let f = fx();
        std::fs::remove_file(manta_cli_path(f.cli.path())).unwrap();
        let (spec, bundle) = launch(&f, BuiltInAgent::ClaudeCode);
        assert!(!bundle.status_hooks);
        assert!(!spec.args.contains(&"--settings".to_string()));
    }

    #[test]
    fn codex_without_user_notify_reports_idle() {
        let f = fx();
        let (spec, bundle) = launch(&f, BuiltInAgent::Codex);
        let cli = toml_quote(&manta_cli_path(f.cli.path()).to_string_lossy());
        assert_eq!(
            notify_arg(&spec).unwrap(),
            &format!("notify=[{cli},\"agent-status\",\"idle\"]")
        );
        assert!(bundle.status_hooks);
        assert!(!f.codex_home.path().join("config.toml").exists());
    }

    #[test]
    fn codex_notify_chains_user_command() {
        let f = fx();
        std::fs::write(
            f.codex_home.path().join("config.toml"),
            "notify = [\"python3\", \"/a/n.py\"]\n",
        )
        .unwrap();
        let (spec, bundle) = launch(&f, BuiltInAgent::Codex);
        let cli = toml_quote(&manta_cli_path(f.cli.path()).to_string_lossy());
        assert_eq!(
            notify_arg(&spec).unwrap(),
            &format!("notify=[{cli},\"agent-status\",\"idle\",\"--then\",\"python3\",\"/a/n.py\"]")
        );
        assert!(bundle.status_hooks);
    }

    #[test]
    fn unparseable_notify_skips_manta_hook() {
        let f = fx();
        std::fs::write(
            f.codex_home.path().join("config.toml"),
            "notify = [\n \"a\",\n]\n",
        )
        .unwrap();
        let (spec, bundle) = launch(&f, BuiltInAgent::Codex);
        assert!(notify_arg(&spec).is_none());
        assert!(!bundle.status_hooks);
        // config.toml read error other than not-found (a directory) also skips.
        let f = fx();
        std::fs::create_dir(f.codex_home.path().join("config.toml")).unwrap();
        let (spec, bundle) = launch(&f, BuiltInAgent::Codex);
        assert!(notify_arg(&spec).is_none());
        assert!(!bundle.status_hooks);
    }

    fn sess(id: &str) -> crate::agent_resume::ProviderSession {
        crate::agent_resume::ProviderSession {
            id: id.into(),
            transcript_path: None,
        }
    }

    fn pos(args: &[String], needle: &str) -> usize {
        args.iter().position(|a| a == needle).unwrap()
    }

    #[test]
    fn claude_fresh_session_id_flag() {
        let f = fx();
        let (spec, _) = launch_with(
            &f,
            BuiltInAgent::ClaudeCode,
            Some(SessionStart::Fresh(sess("abc"))),
            None,
        );
        let i = pos(&spec.args, "--session-id");
        assert_eq!(spec.args[i + 1], "abc");
    }

    #[test]
    fn claude_resume_flag_replaces_session_id() {
        let f = fx();
        let (spec, _) = launch_with(
            &f,
            BuiltInAgent::ClaudeCode,
            Some(SessionStart::Resume(sess("abc"))),
            None,
        );
        let i = pos(&spec.args, "--resume");
        assert_eq!(spec.args[i + 1], "abc");
        assert!(!spec.args.contains(&"--session-id".to_string()));
    }

    #[test]
    fn codex_resume_after_manta_flags() {
        let f = fx();
        let (spec, _) = launch_with(
            &f,
            BuiltInAgent::Codex,
            Some(SessionStart::Resume(sess("abc"))),
            None,
        );
        let n = spec.args.len();
        assert_eq!(
            spec.args[n - 2..],
            ["resume".to_string(), "abc".to_string()]
        );
        let r = pos(&spec.args, "resume");
        for (i, a) in spec.args.iter().enumerate() {
            if a == "-c" {
                assert!(i < r);
            }
        }
    }

    #[test]
    fn session_flags_precede_user_extra_args() {
        let f = fx();
        let (spec, _) = launch_with(
            &f,
            BuiltInAgent::ClaudeCode,
            Some(SessionStart::Resume(sess("abc"))),
            Some("--model x"),
        );
        assert!(pos(&spec.args, "--resume") < pos(&spec.args, "--model"));
    }

    #[test]
    fn user_session_flags_win_over_manta_ones() {
        let f = fx();
        for extra in [
            "--continue",
            "-c",
            "--resume",
            "-r x",
            "--resume=x",
            "--session-id x",
            "--session-id=x",
        ] {
            for start in [
                SessionStart::Fresh(sess("abc")),
                SessionStart::Resume(sess("abc")),
            ] {
                let (spec, _) = launch_with(&f, BuiltInAgent::ClaudeCode, Some(start), Some(extra));
                assert!(!spec.args.iter().any(|a| a == "abc"), "{extra}");
            }
        }
    }

    #[test]
    fn no_session_leaves_args_unchanged() {
        let f = fx();
        for agent in BuiltInAgent::ALL {
            let (spec, _) = launch_with(&f, agent, None, None);
            for flag in ["--session-id", "--resume", "resume", "--session"] {
                assert!(!spec.args.iter().any(|a| a == flag), "{agent:?} {flag}");
            }
        }
    }

    #[test]
    fn permission_effects_cover_all_builtin_agents() {
        for agent in BuiltInAgent::ALL {
            let eff = permission_launch_effect(agent, AgentPermissionMode::AgentDefault);
            assert!(
                eff.args.is_empty() && eff.env.is_empty() && eff.opencode_permission.is_none()
            );
            assert!(eff.supported);
        }

        assert_eq!(
            permission_launch_effect(BuiltInAgent::ClaudeCode, AgentPermissionMode::Ask).args,
            vec!["--permission-mode", "default"]
        );
        assert_eq!(
            permission_launch_effect(BuiltInAgent::ClaudeCode, AgentPermissionMode::ApproveForMe)
                .args,
            vec!["--permission-mode", "acceptEdits"]
        );
        assert_eq!(
            permission_launch_effect(BuiltInAgent::ClaudeCode, AgentPermissionMode::FullAccess)
                .args,
            vec!["--dangerously-skip-permissions"]
        );

        assert!(
            permission_launch_effect(BuiltInAgent::Antigravity, AgentPermissionMode::Ask)
                .args
                .is_empty()
        );
        assert_eq!(
            permission_launch_effect(
                BuiltInAgent::Antigravity,
                AgentPermissionMode::ApproveForMe
            )
            .args,
            vec!["--mode", "auto"]
        );
        assert_eq!(
            permission_launch_effect(BuiltInAgent::Antigravity, AgentPermissionMode::FullAccess)
                .args,
            vec!["--dangerously-skip-permissions"]
        );

        assert_eq!(
            permission_launch_effect(BuiltInAgent::Codex, AgentPermissionMode::Ask).args,
            vec!["--ask-for-approval", "on-request"]
        );
        assert_eq!(
            permission_launch_effect(BuiltInAgent::Codex, AgentPermissionMode::ApproveForMe).args,
            vec!["--sandbox", "workspace-write", "--ask-for-approval", "never"]
        );
        assert_eq!(
            permission_launch_effect(BuiltInAgent::Codex, AgentPermissionMode::FullAccess).args,
            vec!["--dangerously-bypass-approvals-and-sandbox"]
        );

        assert_eq!(
            permission_launch_effect(BuiltInAgent::GeminiCli, AgentPermissionMode::Ask).args,
            vec!["--approval-mode", "default"]
        );
        assert_eq!(
            permission_launch_effect(BuiltInAgent::GeminiCli, AgentPermissionMode::ApproveForMe)
                .args,
            vec!["--approval-mode", "auto_edit"]
        );
        assert_eq!(
            permission_launch_effect(BuiltInAgent::GeminiCli, AgentPermissionMode::FullAccess)
                .args,
            vec!["--approval-mode", "yolo"]
        );

        assert_eq!(
            permission_launch_effect(BuiltInAgent::OpenCode, AgentPermissionMode::Ask)
                .opencode_permission,
            Some(json!("ask"))
        );
        assert_eq!(
            permission_launch_effect(BuiltInAgent::OpenCode, AgentPermissionMode::ApproveForMe)
                .opencode_permission,
            Some(json!({"*": "ask", "edit": "allow"}))
        );
        assert_eq!(
            permission_launch_effect(BuiltInAgent::OpenCode, AgentPermissionMode::FullAccess)
                .opencode_permission,
            Some(json!("allow"))
        );

        assert!(
            permission_launch_effect(BuiltInAgent::CursorAgent, AgentPermissionMode::Ask)
                .args
                .is_empty()
        );
        let cursor_approve = permission_launch_effect(
            BuiltInAgent::CursorAgent,
            AgentPermissionMode::ApproveForMe,
        );
        assert!(
            !cursor_approve.supported
                && cursor_approve.args.is_empty()
                && cursor_approve.env.is_empty()
        );
        assert_eq!(
            permission_launch_effect(BuiltInAgent::CursorAgent, AgentPermissionMode::FullAccess)
                .args,
            vec!["--force"]
        );

        assert_eq!(
            permission_launch_effect(BuiltInAgent::Aider, AgentPermissionMode::Ask).args,
            vec!["--no-yes-always"]
        );
        assert_eq!(
            permission_launch_effect(BuiltInAgent::Aider, AgentPermissionMode::ApproveForMe).args,
            vec!["--yes-always", "--no-suggest-shell-commands"]
        );
        assert_eq!(
            permission_launch_effect(BuiltInAgent::Aider, AgentPermissionMode::FullAccess).args,
            vec!["--yes-always"]
        );

        assert_eq!(
            permission_launch_effect(BuiltInAgent::Goose, AgentPermissionMode::Ask).env,
            vec![("GOOSE_MODE".into(), "approve".into())]
        );
        assert_eq!(
            permission_launch_effect(BuiltInAgent::Goose, AgentPermissionMode::ApproveForMe).env,
            vec![("GOOSE_MODE".into(), "smart_approve".into())]
        );
        assert_eq!(
            permission_launch_effect(BuiltInAgent::Goose, AgentPermissionMode::FullAccess).env,
            vec![("GOOSE_MODE".into(), "auto".into())]
        );

        assert_eq!(
            permission_launch_effect(BuiltInAgent::Devin, AgentPermissionMode::Ask).args,
            vec!["--permission-mode", "normal"]
        );
        assert_eq!(
            permission_launch_effect(BuiltInAgent::Devin, AgentPermissionMode::ApproveForMe).args,
            vec!["--permission-mode", "accept-edits"]
        );
        assert_eq!(
            permission_launch_effect(BuiltInAgent::Devin, AgentPermissionMode::FullAccess).args,
            vec!["--permission-mode", "dangerous"]
        );

        let pi = permission_launch_effect(BuiltInAgent::Pi, AgentPermissionMode::FullAccess);
        assert!(!pi.supported && pi.args.is_empty() && pi.env.is_empty());
    }

    #[test]
    fn codex_permission_flags_precede_resume_subcommand() {
        let f = fx();
        let (spec, _) = launch_with_perm(
            &f,
            BuiltInAgent::Codex,
            Some(SessionStart::Resume(sess("abc"))),
            None,
            AgentPermissionMode::FullAccess,
        );
        let n = spec.args.len();
        assert_eq!(
            spec.args[n - 2..],
            ["resume".to_string(), "abc".to_string()]
        );
        assert!(
            pos(&spec.args, "--dangerously-bypass-approvals-and-sandbox")
                < pos(&spec.args, "resume")
        );
    }

    #[test]
    fn user_extra_args_win_over_permission_preset() {
        let f = fx();
        let cases = [
            (
                BuiltInAgent::ClaudeCode,
                "--permission-mode=plan",
                "--dangerously-skip-permissions",
            ),
            (
                BuiltInAgent::ClaudeCode,
                "--dangerously-skip-permissions",
                "--permission-mode",
            ),
            (
                BuiltInAgent::Antigravity,
                "--mode=plan",
                "--dangerously-skip-permissions",
            ),
            (
                BuiltInAgent::Codex,
                "-a never",
                "--dangerously-bypass-approvals-and-sandbox",
            ),
            (
                BuiltInAgent::Codex,
                "--yolo",
                "--dangerously-bypass-approvals-and-sandbox",
            ),
            (BuiltInAgent::GeminiCli, "--approval-mode=default", "yolo"),
            (BuiltInAgent::GeminiCli, "-y", "--approval-mode"),
            (BuiltInAgent::CursorAgent, "--yolo", "--force"),
            (BuiltInAgent::CursorAgent, "-f", "--force"),
            (BuiltInAgent::Aider, "--no-yes-always", "--yes-always"),
            (BuiltInAgent::Aider, "-y", "--yes-always"),
            (BuiltInAgent::Devin, "--permission-mode=normal", "dangerous"),
        ];
        for (agent, extra, forbidden) in cases {
            let (spec, _) = launch_with_perm(
                &f,
                agent,
                None,
                Some(extra),
                AgentPermissionMode::FullAccess,
            );
            assert!(
                !spec.args.iter().any(|a| a == forbidden),
                "{agent:?} {extra}: {:?}",
                spec.args
            );
        }
    }

    #[test]
    fn opencode_permission_merges_without_clobbering_instructions_or_mcp() {
        let f = fx();
        let (spec_full, _) = launch_with_perm(
            &f,
            BuiltInAgent::OpenCode,
            None,
            None,
            AgentPermissionMode::FullAccess,
        );
        let raw = spec_full
            .env
            .iter()
            .find(|(k, _)| k == "OPENCODE_CONFIG_CONTENT")
            .unwrap()
            .1
            .as_str();
        let v: serde_json::Value = serde_json::from_str(raw).unwrap();
        assert_eq!(v["permission"], json!("allow"));
        assert!(v.get("instructions").is_some());
        assert!(v.get("mcp").is_some());

        let (spec_def, _) = launch_with_perm(
            &f,
            BuiltInAgent::OpenCode,
            None,
            None,
            AgentPermissionMode::AgentDefault,
        );
        let raw_def = spec_def
            .env
            .iter()
            .find(|(k, _)| k == "OPENCODE_CONFIG_CONTENT")
            .unwrap()
            .1
            .as_str();
        let v_def: serde_json::Value = serde_json::from_str(raw_def).unwrap();
        assert!(v_def.get("permission").is_none());
    }

    #[test]
    fn antigravity_launch_writes_plugin_hooks_and_respects_resume_override() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let cli_name = if cfg!(windows) { "manta.exe" } else { "manta" };
        std::fs::write(bin.join(cli_name), b"").unwrap();
        let mut ctx = AgentLaunchContext {
            data_dir: dir.path().join("data"),
            cli_bin_dir: bin,
            socket_path: dir.path().join("bridge.sock"),
            token: "tok".into(),
            agent_session_id: "sess-agy".into(),
            worktree: WorktreeKey::new("c1", "main"),
            engine: EngineKind::Sqlite,
            access_mode: AccessMode::ApprovalRequired,
            project_repo_path: Some(dir.path().to_path_buf()),
            binary_override: None,
            extra_args: None,
            permission_mode: AgentPermissionMode::AgentDefault,
            custom_command: None,
            search_env: None,
            account_env: Vec::new(),
            account_id: None,
            session: Some(SessionStart::Resume(crate::agent_resume::ProviderSession {
                id: "79ef2f3e-5af5-47a2-bd4e-8571cdb7bbd0".into(),
                transcript_path: None,
            })),
            cwd: None,
        };
        let reg = AgentRegistry::new();
        let (spec, bundle) = reg
            .build_builtin_launch(BuiltInAgent::Antigravity, &ctx)
            .unwrap();
        assert!(bundle.status_hooks);
        assert!(
            spec.args
                .windows(2)
                .any(|w| w == ["--resume", "79ef2f3e-5af5-47a2-bd4e-8571cdb7bbd0"])
        );
        let hooks_path = bundle
            .dir
            .join(".agents")
            .join("plugins")
            .join("manta")
            .join("hooks.json");
        let hooks: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&hooks_path).unwrap()).unwrap();
        for (event, word) in [
            ("SessionStart", "idle"),
            ("PreInvocation", "working"),
            ("Stop", "idle"),
        ] {
            let cmd = hooks["manta-status"][event][0]["command"].as_str().unwrap();
            assert!(cmd.contains(&format!("agent-status {word} --stdin-json")), "{cmd}");
        }

        ctx.extra_args = Some("--continue".into());
        let (override_spec, _) = reg
            .build_builtin_launch(BuiltInAgent::Antigravity, &ctx)
            .unwrap();
        assert!(!override_spec.args.iter().any(|a| a == "--resume"));
        assert!(override_spec.args.iter().any(|a| a == "--continue"));
    }

    #[test]
    fn command_preview_shows_effective_permission_flags_and_respects_extra_args() {
        let ov = BuiltInAgentOverride::default();
        assert_eq!(
            builtin_command_preview(
                BuiltInAgent::ClaudeCode,
                &ov,
                AgentPermissionMode::FullAccess,
                true
            ),
            "claude --dangerously-skip-permissions"
        );
        assert_eq!(
            builtin_command_preview(
                BuiltInAgent::Antigravity,
                &ov,
                AgentPermissionMode::FullAccess,
                true
            ),
            "agy --dangerously-skip-permissions"
        );
        assert_eq!(
            builtin_command_preview(
                BuiltInAgent::ClaudeCode,
                &ov,
                AgentPermissionMode::AgentDefault,
                false
            ),
            "claude · Not found on PATH"
        );
        let custom = BuiltInAgentOverride {
            extra_args: "--permission-mode plan".into(),
            ..Default::default()
        };
        assert_eq!(
            builtin_command_preview(
                BuiltInAgent::ClaudeCode,
                &custom,
                AgentPermissionMode::FullAccess,
                true
            ),
            "claude --permission-mode plan"
        );
    }
}
