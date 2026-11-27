//! Unix-socket bridge between the `manta` CLI and the app: token auth, policy, approvals.
#![cfg_attr(not(unix), allow(dead_code))]

mod auth;
#[cfg(unix)]
mod router;
#[cfg(unix)]
mod transport;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

#[cfg(not(unix))]
use manta_core::MantaError;
use manta_core::Result;
use manta_core::approval::ApprovalManager;
use manta_core::connection::{AccessMode, EngineKind, EnvTag};
use manta_core::driver::DriverProvider;
use manta_core::ipc::UiEvent;
use tokio::sync::{mpsc, watch};

use auth::SessionTokenStore;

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

    /// Applies an edited connection's name, env tag and access mode to every live session on
    /// it; the next bridge request (and any write not yet executed) is checked against them.
    /// Returns the number of sessions updated.
    pub fn update_connection(
        &self,
        connection_id: &str,
        name: &str,
        env_tag: EnvTag,
        access_mode: AccessMode,
    ) -> usize {
        self.shared
            .tokens
            .update_connection(connection_id, name, env_tag, access_mode)
    }

    /// Rejects every pending approval on `connection_id` with `note`; executing ones finish.
    /// Returns the number rejected.
    pub async fn reject_pending_for_connection(&self, connection_id: &str, note: &str) -> usize {
        self.shared
            .approvals
            .reject_pending_for_connection(connection_id, note)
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
