//! Per-agent session tokens.

use std::collections::HashMap;
use std::sync::RwLock;

use manta_core::connection::{AccessMode, EnvTag};
use rand::TryRngCore;
use rand::rngs::OsRng;

use crate::SessionScope;

/// In-memory map of issued tokens to their session scope.
#[derive(Default)]
pub struct SessionTokenStore {
    tokens: RwLock<HashMap<String, SessionScope>>,
}

impl SessionTokenStore {
    /// Issues a fresh 256-bit token (hex) bound to `scope`.
    pub fn issue(&self, scope: SessionScope) -> String {
        let mut bytes = [0u8; 32];
        OsRng
            .try_fill_bytes(&mut bytes)
            .expect("operating system RNG unavailable");
        let token: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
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

    /// Rewrites name, env tag and access mode of every scope bound to `connection_id`.
    /// Returns the number of scopes changed.
    pub fn update_connection(
        &self,
        connection_id: &str,
        name: &str,
        env_tag: EnvTag,
        access_mode: AccessMode,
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
            changed += 1;
        }
        changed
    }
}
