//! GPUI-free agent launch: scopes a bridge session token to one worktree and builds the
//! process spec through the agent provider. The window only spawns the PTY and shows it.

use std::path::{Path, PathBuf};

use manta_bridge::{BridgeHandle, SessionScope};
use manta_core::agent::{AgentKind, AgentLaunchContext, AgentLaunchSpec, AgentRegistry};
use manta_core::connection::{ConnectionConfig, WorktreeKey};
use manta_core::{MantaError, Result};

/// What the user asked to launch, for one database of one connection.
#[derive(Debug, Clone)]
pub struct AgentLaunchRequest {
    pub kind: AgentKind,
    pub connection: ConnectionConfig,
    pub database: String,
    /// Fresh for every agent tab, so closing one tab never revokes another tab's session.
    pub agent_session_id: String,
    /// Manta's data directory; the scratch working directory lives under it.
    pub data_dir: PathBuf,
    /// Directory holding the `manta` CLI, prepended to the agent's `PATH`.
    pub cli_bin_dir: PathBuf,
    /// Program and arguments for [`AgentKind::Custom`].
    pub custom_command: Option<Vec<String>>,
}

impl AgentLaunchRequest {
    /// A request with a fresh `agent_session_id` (UUID v4) and no custom command.
    pub fn new(
        kind: AgentKind,
        connection: ConnectionConfig,
        database: impl Into<String>,
        data_dir: impl Into<PathBuf>,
        cli_bin_dir: impl Into<PathBuf>,
    ) -> Self {
        Self {
            kind,
            connection,
            database: database.into(),
            agent_session_id: uuid::Uuid::new_v4().to_string(),
            data_dir: data_dir.into(),
            cli_bin_dir: cli_bin_dir.into(),
            custom_command: None,
        }
    }

    /// True when the agent runs in the connection's bound repository, false for scratch.
    pub fn uses_repo(&self) -> bool {
        self.connection.project_repo_path.is_some()
    }
}

/// Issues a session token scoped to the request's worktree and builds the launch spec. The
/// token is revoked again if the spec cannot be built. Returns the spec and the token; the
/// caller revokes the token (with [`BridgeHandle::revoke_token`]) when the agent tab closes.
pub async fn launch_agent(
    bridge: &BridgeHandle,
    registry: &AgentRegistry,
    request: &AgentLaunchRequest,
) -> Result<(AgentLaunchSpec, String)> {
    let provider = registry
        .get(request.kind)
        .ok_or_else(|| MantaError::Unsupported(format!("no provider for {:?}", request.kind)))?;
    let conn = &request.connection;
    let token = bridge.issue_token(SessionScope {
        connection_id: conn.id.clone(),
        connection_name: conn.name.clone(),
        engine: conn.engine,
        env_tag: conn.env_tag,
        database: request.database.clone(),
        access_mode: conn.access_mode,
        agent_session_id: request.agent_session_id.clone(),
        agent_name: provider.display_name().to_string(),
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
    };
    match provider.build_launch(&ctx) {
        Ok(spec) => Ok((spec, token)),
        Err(err) => {
            bridge.revoke_token(&token).await;
            Err(err)
        }
    }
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
