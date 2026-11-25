//! Per-agent session tokens.

use std::collections::HashMap;
use std::sync::RwLock;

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
}
