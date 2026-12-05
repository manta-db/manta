//! Unix-socket bridge between the `manta` CLI / MCP server and the app: token auth, policy,
//! and live approvals.
#![cfg_attr(not(unix), allow(dead_code))]

mod auth;
#[cfg(unix)]
mod router;
#[cfg(unix)]
mod transport;

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

#[cfg(not(unix))]
use manta_core::MantaError;
use manta_core::Result;
use manta_core::approval::ApprovalManager;
use manta_core::connection::{AccessMode, EngineKind, EnvTag};
use manta_core::driver::DriverProvider;
use manta_core::ipc::{UiEvent, WorkspaceConnectionInfo};
use tokio::sync::{mpsc, watch};

pub use auth::generate_token;
use auth::{SessionTokenStore, WorkspaceCatalogStore};

/// Shared `agent_session_id` assigned to external workspace MCP sessions.
pub const MCP_WORKSPACE_SESSION_ID: &str = "mcp-workspace";

/// What a session token grants access to.
#[derive(Debug, Clone)]
pub struct SessionScope {
    pub connection_id: String,
    pub connection_name: String,
    pub engine: EngineKind,
    pub env_tag: EnvTag,
    pub database: String,
    pub access_mode: AccessMode,
    pub agent_session_id: String,
    pub agent_name: String,
    /// Seconds an agent read may run before it is cancelled; 0 means no limit.
    pub agent_query_timeout_secs: u32,
}

/// Bridge settings.
#[derive(Debug, Clone)]
pub struct BridgeConfig {
    pub socket_path: PathBuf,
    /// Wait used when a request gives no `wait_secs`.
    pub default_wait: Duration,
    /// Upper bound for `wait_secs`.
    pub max_wait: Duration,
}

impl BridgeConfig {
    pub fn new(socket_path: impl Into<PathBuf>) -> Self {
        Self {
            socket_path: socket_path.into(),
            default_wait: Duration::from_secs(90),
            max_wait: Duration::from_secs(600),
        }
    }
}

pub(crate) struct Shared {
    pub config: BridgeConfig,
    pub tokens: SessionTokenStore,
    pub workspace: WorkspaceCatalogStore,
    pub drivers: Arc<dyn DriverProvider>,
    pub approvals: ApprovalManager,
    pub events: mpsc::UnboundedSender<UiEvent>,
}

/// Entry point for starting the bridge.
pub struct BridgeServer;

impl BridgeServer {
    /// Binds the socket and starts serving. Returns the control handle and the UI event stream.
    pub async fn start(
        config: BridgeConfig,
        drivers: Arc<dyn DriverProvider>,
        approvals: ApprovalManager,
    ) -> Result<(BridgeHandle, mpsc::UnboundedReceiver<UiEvent>)> {
        #[cfg(unix)]
        {
            let (events, rx) = mpsc::unbounded_channel();
            let socket_path = config.socket_path.clone();
            let shared = Arc::new(Shared {
                config,
                tokens: SessionTokenStore::default(),
                workspace: WorkspaceCatalogStore::default(),
                drivers,
                approvals,
                events,
            });
            let (shutdown_tx, shutdown_rx) = watch::channel(false);
            let task = transport::serve(shared.clone(), shutdown_rx).await?;
            Ok((
                BridgeHandle {
                    shared,
                    socket_path,
                    shutdown: shutdown_tx,
                    task,
                },
                rx,
            ))
        }
        #[cfg(not(unix))]
        {
            let _ = (config, drivers, approvals);
            Err(MantaError::Unsupported(
                "the manta bridge requires Unix domain sockets".into(),
            ))
        }
    }
}

/// Control handle for a running bridge.
pub struct BridgeHandle {
    shared: Arc<Shared>,
    socket_path: PathBuf,
    shutdown: watch::Sender<bool>,
    task: tokio::task::JoinHandle<()>,
}

impl BridgeHandle {
    /// Issues a session token bound to `scope`.
    pub fn issue_token(&self, scope: SessionScope) -> String {
        self.shared.tokens.issue(scope)
    }

    /// Revokes a token and cancels/forgets its session's approvals.
    pub async fn revoke_token(&self, token: &str) {
        if let Some(scope) = self.shared.tokens.revoke(token) {
            self.shared
                .approvals
                .close_session(&scope.agent_session_id)
                .await;
        }
    }

    /// Applies an edited connection's name, env tag, access mode and agent query timeout to every live worktree
    /// session AND the workspace MCP catalog; the next bridge request (and any write not yet
    /// executed) is checked against them. Returns the number of worktree sessions updated.
    pub fn update_connection(
        &self,
        connection_id: &str,
        name: &str,
        env_tag: EnvTag,
        access_mode: AccessMode,
        agent_query_timeout_secs: u32,
    ) -> usize {
        self.shared.workspace.update_connection(
            connection_id,
            name,
            env_tag,
            access_mode,
            agent_query_timeout_secs,
        );
        self.shared.tokens.update_connection(
            connection_id,
            name,
            env_tag,
            access_mode,
            agent_query_timeout_secs,
        )
    }

    /// Updates workspace MCP enablement, active token, and disabled connection IDs.
    pub fn set_mcp_config(
        &self,
        enabled: bool,
        token: Option<String>,
        disabled_ids: HashSet<String>,
    ) {
        self.shared
            .workspace
            .set_config(enabled, token, disabled_ids);
    }

    /// Replaces the live snapshot of workspace connections exposed to MCP (filtered by
    /// `disabled_ids` at request time).
    pub fn set_workspace_connections(&self, connections: Vec<WorkspaceConnectionInfo>) {
        self.shared.workspace.set_connections(connections);
    }

    /// Removes `connection_id` synchronously from the workspace MCP catalog (call before
    /// asynchronous connection deletion so no mid-delete MCP mutate can sneak in).
    pub fn remove_workspace_connection(&self, connection_id: &str) {
        self.shared.workspace.remove_connection(connection_id);
    }

    /// Cancels and clears all approvals belonging to the external workspace MCP session (called
    /// when disabling MCP or regenerating the workspace token).
    pub async fn revoke_mcp_session(&self) -> usize {
        self.shared
            .approvals
            .close_session(MCP_WORKSPACE_SESSION_ID)
            .await
    }

    /// Rejects pending external workspace MCP approvals for `connection_id` without touching
    /// in-app agent approvals.
    pub async fn reject_mcp_connection(&self, connection_id: &str, note: &str) -> usize {
        self.shared
            .approvals
            .reject_pending_for_connection_session(connection_id, MCP_WORKSPACE_SESSION_ID, note)
            .await
    }

    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    /// Stops accepting, drops open connections and removes the socket file.
    pub async fn shutdown(self) {
        let _ = self.shutdown.send(true);
        let _ = self.task.await;
        let _ = std::fs::remove_file(&self.socket_path);
    }
}
