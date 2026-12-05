//! Per-agent session tokens and workspace MCP token catalog.

use std::collections::{HashMap, HashSet};
use std::sync::RwLock;

use manta_core::connection::{AccessMode, EnvTag};
use manta_core::ipc::WorkspaceConnectionInfo;
use manta_core::{MantaError, Result};
use rand::TryRngCore;
use rand::rngs::OsRng;

use crate::SessionScope;

/// Generates a fresh 256-bit cryptographically random hex token (64 lowercase hex chars).
pub fn generate_token() -> String {
    let mut bytes = [0u8; 32];
    OsRng
        .try_fill_bytes(&mut bytes)
        .expect("operating system RNG unavailable");
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Constant-time equality comparison for ASCII/UTF-8 tokens.
pub(crate) fn constant_time_eq(a: &str, b: &str) -> bool {
    let (ab, bb) = (a.as_bytes(), b.as_bytes());
    if ab.len() != bb.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in ab.iter().zip(bb.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// In-memory map of issued per-worktree agent session tokens to their session scope.
#[derive(Default)]
pub struct SessionTokenStore {
    tokens: RwLock<HashMap<String, SessionScope>>,
}

impl SessionTokenStore {
    /// Issues a fresh 256-bit token (hex) bound to `scope`.
    pub fn issue(&self, scope: SessionScope) -> String {
        let token = generate_token();
        self.tokens
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .insert(token.clone(), scope);
        token
    }

    pub fn lookup(&self, token: &str) -> Option<SessionScope> {
        self.tokens
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(token)
            .cloned()
    }

    pub fn revoke(&self, token: &str) -> Option<SessionScope> {
        self.tokens
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .remove(token)
    }

    /// Rewrites name, env tag, access mode and agent query timeout of every scope bound to `connection_id`.
    /// Returns the number of scopes changed.
    pub fn update_connection(
        &self,
        connection_id: &str,
        name: &str,
        env_tag: EnvTag,
        access_mode: AccessMode,
        agent_query_timeout_secs: u32,
    ) -> usize {
        let mut tokens = self.tokens.write().unwrap_or_else(|e| e.into_inner());
        let mut changed = 0;
        for scope in tokens
            .values_mut()
            .filter(|s| s.connection_id == connection_id)
        {
            scope.connection_name = name.to_string();
            scope.env_tag = env_tag;
            scope.access_mode = access_mode;
            scope.agent_query_timeout_secs = agent_query_timeout_secs;
            changed += 1;
        }
        changed
    }
}

#[derive(Default)]
struct WorkspaceCatalog {
    enabled: bool,
    token: Option<String>,
    connections: Vec<WorkspaceConnectionInfo>,
    disabled_ids: HashSet<String>,
}

/// Live workspace MCP configuration and connection catalog shared with the bridge router.
#[derive(Default)]
pub(crate) struct WorkspaceCatalogStore {
    inner: RwLock<WorkspaceCatalog>,
}

impl WorkspaceCatalogStore {
    pub fn set_config(
        &self,
        enabled: bool,
        token: Option<String>,
        disabled_ids: HashSet<String>,
    ) {
        let mut guard = self.inner.write().unwrap_or_else(|e| e.into_inner());
        guard.enabled = enabled;
        guard.token = token;
        guard.disabled_ids = disabled_ids;
    }

    pub fn set_connections(&self, connections: Vec<WorkspaceConnectionInfo>) {
        let mut guard = self.inner.write().unwrap_or_else(|e| e.into_inner());
        guard.connections = connections;
    }

    pub fn remove_connection(&self, connection_id: &str) {
        let mut guard = self.inner.write().unwrap_or_else(|e| e.into_inner());
        guard.connections.retain(|c| c.id != connection_id);
    }

    pub fn update_connection(
        &self,
        connection_id: &str,
        name: &str,
        env_tag: EnvTag,
        access_mode: AccessMode,
        agent_query_timeout_secs: u32,
    ) {
        let mut guard = self.inner.write().unwrap_or_else(|e| e.into_inner());
        for conn in guard
            .connections
            .iter_mut()
            .filter(|c| c.id == connection_id)
        {
            conn.name = name.to_string();
            conn.env_tag = env_tag;
            conn.access_mode = access_mode;
            conn.agent_query_timeout_secs = agent_query_timeout_secs;
        }
    }

    /// Returns true iff workspace MCP is enabled and `token` matches the configured token.
    pub fn authenticate(&self, token: &str) -> bool {
        let guard = self.inner.read().unwrap_or_else(|e| e.into_inner());
        guard.enabled
            && guard
                .token
                .as_deref()
                .is_some_and(|expected| !expected.is_empty() && constant_time_eq(token, expected))
    }

    /// Enabled connections (filtering out `disabled_ids` so disabled connections are never exposed).
    pub fn enabled_connections(&self) -> Vec<WorkspaceConnectionInfo> {
        let guard = self.inner.read().unwrap_or_else(|e| e.into_inner());
        guard
            .connections
            .iter()
            .filter(|c| !guard.disabled_ids.contains(&c.id))
            .cloned()
            .collect()
    }

    /// Resolves `selector` (exact `id`, else unique exact `name`, else unique case-insensitive `name`)
    /// strictly against currently enabled connections.
    pub fn resolve_connection(&self, token: &str, selector: &str) -> Result<WorkspaceConnectionInfo> {
        let guard = self.inner.read().unwrap_or_else(|e| e.into_inner());
        let authed = guard.enabled
            && guard
                .token
                .as_deref()
                .is_some_and(|expected| !expected.is_empty() && constant_time_eq(token, expected));
        if !authed {
            return Err(MantaError::Auth(
                "MCP server is disabled or token was revoked".into(),
            ));
        }
        let needle = selector.trim();
        if needle.is_empty() {
            return Err(MantaError::Unsupported(
                "connection name or id is required".into(),
            ));
        }
        // Filter disabled connections BEFORE matching so disabled connections never leak existence
        // or cause duplicate-name ambiguity errors.
        let enabled: Vec<&WorkspaceConnectionInfo> = guard
            .connections
            .iter()
            .filter(|c| !guard.disabled_ids.contains(&c.id))
            .collect();

        if let Some(by_id) = enabled.iter().find(|c| c.id == needle) {
            return Ok((*by_id).clone());
        }

        let exact_name: Vec<&WorkspaceConnectionInfo> =
            enabled.iter().copied().filter(|c| c.name == needle).collect();
        if exact_name.len() == 1 {
            return Ok(exact_name[0].clone());
        }
        if exact_name.len() > 1 {
            return Err(MantaError::Unsupported(format!(
                "multiple enabled connections are named {needle:?}; specify the connection id instead"
            )));
        }

        let ci_name: Vec<&WorkspaceConnectionInfo> = enabled
            .iter()
            .copied()
            .filter(|c| c.name.eq_ignore_ascii_case(needle))
            .collect();
        if ci_name.len() == 1 {
            return Ok(ci_name[0].clone());
        }
        if ci_name.len() > 1 {
            return Err(MantaError::Unsupported(format!(
                "multiple enabled connections match {needle:?}; specify the connection id instead"
            )));
        }

        Err(MantaError::Unsupported(format!(
            "connection {needle:?} not found or disabled for MCP"
        )))
    }

    /// Re-verifies workspace auth and fetches live metadata for `connection_id` (used to close
    /// TOCTOU windows after awaiting drivers, previews, or human approval).
    pub fn resolve_live_connection(
        &self,
        token: &str,
        connection_id: &str,
    ) -> Result<WorkspaceConnectionInfo> {
        let guard = self.inner.read().unwrap_or_else(|e| e.into_inner());
        let authed = guard.enabled
            && guard
                .token
                .as_deref()
                .is_some_and(|expected| !expected.is_empty() && constant_time_eq(token, expected));
        if !authed {
            return Err(MantaError::Auth(
                "MCP server was disabled or token was revoked".into(),
            ));
        }
        if guard.disabled_ids.contains(connection_id) {
            return Err(MantaError::Unsupported(
                "connection was disabled for MCP".into(),
            ));
        }
        guard
            .connections
            .iter()
            .find(|c| c.id == connection_id)
            .cloned()
            .ok_or_else(|| MantaError::Unsupported("connection is no longer available".into()))
    }
}
