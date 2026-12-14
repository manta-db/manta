//! GPUI-free agent launch & non-blocking binary cache: scopes a bridge session token to one
//! worktree, prepares the per-session context bundle outside the user's repo, and builds the
//! process spec. The window only spawns the PTY and shows it.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use manta_bridge::{BridgeHandle, SessionScope};
use manta_core::agent::{
    AgentId, AgentLaunchContext, AgentLaunchSpec, AgentPermissionMode, AgentRegistry, BuiltInAgent,
    BuiltInAgentOverride, CustomAgentProfile, SessionBundle, build_custom_profile_launch,
};
use manta_core::agent_account::{resolve_account_env, system_provider_dir};
use manta_core::agent_detect::AgentSearchEnv;
use manta_core::agent_resume::{
    AgentSessionRecord, ProviderSession, SessionStart, antigravity_conversation_exists,
    antigravity_conversations_dir, claude_conversation_exists, fresh_session,
};
use manta_core::connection::{ConnectionConfig, WorktreeKey};
use manta_core::{MantaError, Result};

use crate::plus_menu::PlusAgentItem;
use crate::state::TabId;
use crate::ui::prefs::AiAgentPrefs;

/// Cached agent binary detection results + enriched search environment, refreshed on background
/// threads so UI menus never block on disk I/O or login-shell probing.
#[derive(Debug, Clone)]
pub struct AgentBinaryCache {
    pub search_env: AgentSearchEnv,
    pub detected: HashMap<BuiltInAgent, Option<PathBuf>>,
}

impl AgentBinaryCache {
    /// Fast initial snapshot from the current process `PATH` (no subshell).
    pub fn from_process_env(prefs: &AiAgentPrefs) -> Self {
        let search_env = AgentSearchEnv::from_process_env();
        Self::scan_with_env(search_env, prefs)
    }

    /// Full background scan including Unix login-shell `PATH` enrichment.
    pub fn probe_full(prefs: &AiAgentPrefs) -> Self {
        let search_env = AgentSearchEnv::probe_full();
        Self::scan_with_env(search_env, prefs)
    }

    pub fn scan_with_env(search_env: AgentSearchEnv, prefs: &AiAgentPrefs) -> Self {
        let reg = AgentRegistry::new();
        let mut detected = HashMap::with_capacity(BuiltInAgent::ALL.len());
        for agent in BuiltInAgent::ALL {
            let ov = prefs.builtin_overrides.get(&agent);
            let path = reg.detect_builtin(
                agent,
                ov.and_then(|o| o.binary_path.as_deref()),
                &search_env,
            );
            detected.insert(agent, path);
        }
        Self {
            search_env,
            detected,
        }
    }

    pub fn path_for(&self, agent: BuiltInAgent) -> Option<&PathBuf> {
        self.detected.get(&agent).and_then(Option::as_ref)
    }

    /// Builds the ordered list of `+` menu agent entries respecting `prefs` (enabled state,
    /// default agent first, custom profiles).
    pub fn plus_agent_items(&self, prefs: &AiAgentPrefs) -> Vec<PlusAgentItem> {
        let mut items = Vec::new();
        for agent in BuiltInAgent::ALL {
            if !prefs.is_builtin_enabled(agent) {
                continue;
            }
            let installed = self.path_for(agent).is_some();
            items.push(PlusAgentItem {
                id: AgentId::BuiltIn(agent),
                label: agent.display_name().into(),
                installed,
                is_default: prefs.default_agent.as_ref() == Some(&AgentId::BuiltIn(agent)),
            });
        }
        for profile in &prefs.custom_profiles {
            if !profile.enabled || profile.name.trim().is_empty() || profile.command.trim().is_empty()
            {
                continue;
            }
            let id = AgentId::CustomProfile(profile.id.clone());
            items.push(PlusAgentItem {
                is_default: prefs.default_agent.as_ref() == Some(&id),
                id,
                label: profile.name.clone().into(),
                installed: true,
            });
        }
        // Promote the default agent (if installed) to the top while preserving relative order.
        if let Some(pos) = items.iter().position(|i| i.is_default && i.installed) {
            let def = items.remove(pos);
            items.insert(0, def);
        }
        items
    }
}

/// What the user asked to launch, for one database of one connection.
#[derive(Debug, Clone)]
pub struct AgentLaunchRequest {
    pub id: AgentId,
    pub connection: ConnectionConfig,
    pub database: String,
    /// Fresh for every agent tab, so closing one tab never revokes another tab's session.
    pub agent_session_id: String,
    /// Manta's data directory; scratch working directories and session bundles live under it.
    pub data_dir: PathBuf,
    /// Directory holding the `manta` CLI, prepended to the agent's `PATH`.
    pub cli_bin_dir: PathBuf,
    /// Program and arguments for [`AgentId::AdHocCustom`].
    pub custom_command: Option<Vec<String>>,
    /// Saved profile payload when `id` is [`AgentId::CustomProfile`].
    pub custom_profile: Option<CustomAgentProfile>,
    /// Per-builtin overrides when `id` is [`AgentId::BuiltIn`].
    pub builtin_override: Option<BuiltInAgentOverride>,
    /// Effective CLI permission preset for built-in agents.
    pub permission_mode: AgentPermissionMode,
    /// Enriched search environment from [`AgentBinaryCache`].
    pub search_env: Option<AgentSearchEnv>,
    pub account_env: Vec<(String, String)>,
    pub account_id: Option<String>,
    /// Provider session flags for a built-in agent; `None` launches as before.
    pub session: Option<SessionStart>,
    /// Working directory to reuse; `None` picks the repository or scratch directory.
    pub cwd: Option<PathBuf>,
    /// Restored tab the agent starts in; `None` opens a new tab.
    pub into: Option<TabId>,
}

impl AgentLaunchRequest {
    /// A request with a fresh `agent_session_id` (UUID v4) and no overrides.
    pub fn new(
        id: AgentId,
        connection: ConnectionConfig,
        database: impl Into<String>,
        data_dir: impl Into<PathBuf>,
        cli_bin_dir: impl Into<PathBuf>,
    ) -> Self {
        Self {
            id,
            connection,
            database: database.into(),
            agent_session_id: uuid::Uuid::new_v4().to_string(),
            data_dir: data_dir.into(),
            cli_bin_dir: cli_bin_dir.into(),
            custom_command: None,
            custom_profile: None,
            builtin_override: None,
            permission_mode: AgentPermissionMode::AgentDefault,
            search_env: None,
            account_env: Vec::new(),
            account_id: None,
            session: None,
            cwd: None,
            into: None,
        }
    }

    /// True when the agent runs in the connection's bound repository, false for scratch.
    pub fn uses_repo(&self) -> bool {
        self.connection.project_repo_path.is_some()
    }

    pub fn display_name(&self) -> String {
        match &self.id {
            AgentId::BuiltIn(b) => b.display_name().to_string(),
            AgentId::CustomProfile(_) => self
                .custom_profile
                .as_ref()
                .map(|p| p.name.clone())
                .unwrap_or_else(|| "Custom".into()),
            AgentId::AdHocCustom => "Custom".into(),
        }
    }

    /// What a restart needs to launch this agent again, in `cwd` (the launch's working
    /// directory).
    pub fn session_record(&self, cwd: PathBuf) -> AgentSessionRecord {
        AgentSessionRecord {
            agent: self.id.clone(),
            custom_command: self
                .custom_command
                .clone()
                .filter(|_| self.id == AgentId::AdHocCustom),
            account: self.account_id.clone(),
            provider_session: self.session.as_ref().map(|start| match start {
                SessionStart::Fresh(s) | SessionStart::Resume(s) => s.clone(),
            }),
            cwd,
        }
    }

    /// Sets up the launch that continues restored tab `rec`: its agent, account, provider
    /// session and working directory. Returns a note for the user when the earlier
    /// conversation cannot continue. `home` holds Claude's default config dir (`.claude`);
    /// `claude_config_dir` is the app's own `CLAUDE_CONFIG_DIR`, which Claude inherits.
    pub fn resume(
        &mut self,
        rec: &AgentSessionRecord,
        prefs: &AiAgentPrefs,
        home: Option<&Path>,
        claude_config_dir: Option<&Path>,
    ) -> Option<String> {
        self.cwd = Some(rec.cwd.clone()).filter(|d| d.is_dir());
        match &rec.agent {
            AgentId::BuiltIn(b) => {
                let b = *b;
                self.builtin_override = Some(prefs.builtin_override(b));
                self.permission_mode = prefs.effective_permission_mode(b);
                let kept = rec.account.as_deref().filter(|id| prefs.has_account(b, id));
                let account = kept
                    .unwrap_or_else(|| prefs.active_account_id(b))
                    .to_string();
                self.account_env = resolve_account_env(&self.data_dir, b, &account);
                self.account_id = Some(account);
                let not_resumed = Some(format!(
                    "Previous {} conversation could not be resumed; started a new one.",
                    b.display_name()
                ));
                if kept.is_none() {
                    self.session = fresh_session(b, &self.data_dir).map(SessionStart::Fresh);
                    return not_resumed;
                }
                match rec.provider_session.clone() {
                    Some(s) if b == BuiltInAgent::ClaudeCode => {
                        let config = self
                            .account_env
                            .iter()
                            .find(|(k, _)| k == "CLAUDE_CONFIG_DIR")
                            .map(|(_, v)| PathBuf::from(v))
                            .or_else(|| claude_config_dir.map(Path::to_path_buf))
                            .or_else(|| system_provider_dir(b, home));
                        let exists = config.is_some_and(|c| claude_conversation_exists(&c, &s.id));
                        self.session = Some(if exists {
                            SessionStart::Resume(s)
                        } else {
                            SessionStart::Fresh(s)
                        });
                    }
                    Some(s) if b == BuiltInAgent::Antigravity => {
                        let missing_on_disk = home.is_some_and(|h| {
                            antigravity_conversations_dir(h).is_dir()
                                && !antigravity_conversation_exists(h, &s.id)
                        });
                        if missing_on_disk {
                            self.session = None;
                            return not_resumed;
                        }
                        self.session = Some(SessionStart::Resume(s));
                    }
                    Some(s) => self.session = Some(SessionStart::Resume(s)),
                    None => {
                        self.session = fresh_session(b, &self.data_dir).map(SessionStart::Fresh);
                        if !matches!(b, BuiltInAgent::ClaudeCode | BuiltInAgent::Pi) {
                            return not_resumed;
                        }
                    }
                }
            }
            AgentId::CustomProfile(id) => self.custom_profile = prefs.custom_profile(id).cloned(),
            AgentId::AdHocCustom => self.custom_command = rec.custom_command.clone(),
        }
        (!matches!(rec.agent, AgentId::BuiltIn(_))).then(|| {
            format!(
                "{} started a new session (custom agents can't resume).",
                self.display_name()
            )
        })
    }
}

/// Records the session id a Codex or Antigravity status hook reports (both providers pick their
/// own UUID). Only a UUID is kept: the id reaches `codex resume` / `agy --resume`, and any token
/// holder can report one.
pub fn note_reported_session(record: &mut AgentSessionRecord, id: Option<String>) {
    let id = id.filter(|id| uuid::Uuid::parse_str(id).is_ok());
    if let (
        AgentId::BuiltIn(BuiltInAgent::Codex | BuiltInAgent::Antigravity),
        Some(id),
    ) = (&record.agent, id)
    {
        record.provider_session = Some(ProviderSession {
            id,
            transcript_path: None,
        });
    }
}

/// Output of [`launch_agent`]: the process spec, bridge token, session bundle directory (to be
/// cleaned up when the agent exits/closes), and display name.
#[derive(Debug, Clone)]
pub struct LaunchedAgent {
    pub spec: AgentLaunchSpec,
    pub token: String,
    pub session_dir: PathBuf,
    pub display_name: String,
    /// Whether the launch installed status hooks (else the tab is title-only).
    pub status_hooks: bool,
}

/// Issues a session token scoped to the request's worktree, prepares the per-session context
/// bundle, and builds the launch spec. On error, revokes the token and removes any partial
/// session directory.
pub async fn launch_agent(
    bridge: &BridgeHandle,
    registry: &AgentRegistry,
    request: &AgentLaunchRequest,
) -> Result<LaunchedAgent> {
    let display_name = request.display_name();
    let conn = &request.connection;
    let token = bridge.issue_token(SessionScope {
        connection_id: conn.id.clone(),
        connection_name: conn.name.clone(),
        engine: conn.engine,
        env_tag: conn.env_tag,
        database: request.database.clone(),
        access_mode: conn.access_mode,
        agent_session_id: request.agent_session_id.clone(),
        agent_name: display_name.clone(),
        agent_query_timeout_secs: conn.agent_query_timeout_secs,
    });
    let ctx = AgentLaunchContext {
        worktree: WorktreeKey::new(conn.id.clone(), request.database.clone()),
        engine: conn.engine,
        access_mode: conn.access_mode,
        socket_path: bridge.socket_path().to_path_buf(),
        token: token.clone(),
        agent_session_id: request.agent_session_id.clone(),
        project_repo_path: conn.project_repo_path.clone(),
        data_dir: request.data_dir.clone(),
        cli_bin_dir: request.cli_bin_dir.clone(),
        custom_command: request.custom_command.clone(),
        binary_override: request
            .builtin_override
            .as_ref()
            .and_then(|o| o.binary_path.clone()),
        extra_args: request
            .builtin_override
            .as_ref()
            .map(|o| o.extra_args.clone())
            .filter(|s| !s.trim().is_empty()),
        permission_mode: request.permission_mode,
        search_env: request.search_env.clone(),
        account_env: request.account_env.clone(),
        account_id: request.account_id.clone(),
        session: request.session.clone(),
        cwd: request.cwd.clone(),
    };
    let built = match &request.id {
        AgentId::BuiltIn(agent) => registry.build_builtin_launch(*agent, &ctx),
        AgentId::CustomProfile(_) => match &request.custom_profile {
            Some(profile) => build_custom_profile_launch(profile, &ctx),
            None => Err(MantaError::Unsupported(
                "custom agent profile not found".into(),
            )),
        },
        AgentId::AdHocCustom => registry.build_ad_hoc_launch(&ctx),
    };
    match built {
        Ok((spec, bundle)) => Ok(LaunchedAgent {
            spec,
            token,
            session_dir: bundle.dir,
            display_name,
            status_hooks: bundle.status_hooks,
        }),
        Err(err) => {
            bridge.revoke_token(&token).await;
            let partial_dir = request
                .data_dir
                .join("sessions")
                .join(&request.agent_session_id);
            SessionBundle::cleanup_dir(&partial_dir);
            Err(err)
        }
    }
}

/// Tab/row text: the program's trimmed OSC title, or `fallback` when it is absent or blank.
pub fn display_title(osc: Option<&str>, fallback: &str) -> String {
    osc.map(str::trim)
        .filter(|t| !t.is_empty())
        .unwrap_or(fallback)
        .to_string()
}

/// Labels for a worktree's agents given their names in launch order: the first agent of a
/// kind keeps its name, later ones are numbered (`Claude Code`, `Claude Code 2`, …).
pub fn numbered_agent_labels(names: &[&str]) -> Vec<String> {
    names
        .iter()
        .enumerate()
        .map(
            |(i, name)| match names[..i].iter().filter(|earlier| *earlier == name).count() {
                0 => name.to_string(),
                n => format!("{name} {}", n + 1),
            },
        )
        .collect()
}

/// Whether the `manta` CLI binary sits in `dir`.
pub fn manta_cli_present(dir: &Path) -> bool {
    dir.join(format!("manta{}", std::env::consts::EXE_SUFFIX))
        .is_file()
}
